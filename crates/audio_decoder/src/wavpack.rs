use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use audio_common::{
    AudioBatch, AudioError, AudioSamples, AudioSource, ChannelCount, I24, Metadata, StreamParams,
};
use dsd::DsdConverter;
use wavpack::{HEADER_LEN, Header};

use crate::MediaStream;

const RESYNC_LIMIT: u64 = 1 << 20;
const SCAN_CHUNK: usize = 16 * 1024;
const CHUNK_FRAMES: usize = 4096;
const SEEK_PROBES: usize = 24;
const WALK_BLOCKS: u64 = 4;
const LAND_BEFORE: f64 = 1.5;
const STEP_BACK: u64 = 256 * 1024;
const MAX_BAD_SETS: u32 = 16;
const DSD_PCM_BITS: u8 = 24;
const LOST: u64 = u64::MAX;

trait Input: Read + Seek + Send + Sync {}

impl<T: Read + Seek + Send + Sync> Input for T {}

fn block_len(header: &Header) -> u64 {
    header.block_len as u64
}

fn read_up_to(input: &mut dyn Input, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

struct Blocks {
    input: Box<dyn Input>,
    pos: u64,
    len: Option<u64>,
    window: Vec<u8>,
    header: [u8; HEADER_LEN],
}

impl Blocks {
    fn seek_to(&mut self, pos: u64) -> io::Result<()> {
        if pos != self.pos {
            self.pos = LOST;
            self.input.seek(SeekFrom::Start(pos))?;
            self.pos = pos;
        }
        Ok(())
    }

    fn byte_len(&mut self) -> io::Result<u64> {
        if let Some(len) = self.len {
            return Ok(len);
        }
        self.pos = LOST;
        let len = self.input.seek(SeekFrom::End(0))?;
        self.len = Some(len);
        Ok(len)
    }

    fn read_into(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match read_up_to(self.input.as_mut(), buf) {
            Ok(read) => {
                self.pos += read as u64;
                Ok(read)
            }
            Err(e) => {
                self.pos = LOST;
                Err(e)
            }
        }
    }

    fn next_header(&mut self, max_skip: u64) -> io::Result<Option<(u64, Header)>> {
        if self.pos == LOST {
            return Err(io::Error::other("the WavPack stream position is unknown"));
        }
        let start = self.pos;
        let mut base = start;
        let mut window = std::mem::take(&mut self.window);
        window.clear();
        let found = loop {
            let old = window.len();
            let more = if self.pos == start {
                HEADER_LEN
            } else {
                SCAN_CHUNK
            };
            window.resize(old + more, 0);
            let read = match self.read_into(&mut window[old..]) {
                Ok(read) => read,
                Err(e) => {
                    self.window = window;
                    return Err(e);
                }
            };
            window.truncate(old + read);

            let hit = window
                .windows(HEADER_LEN)
                .enumerate()
                .filter(|(_, candidate)| candidate[0] == b'w')
                .find_map(|(at, candidate)| Some((at, Header::parse(candidate)?)));
            if let Some((at, header)) = hit {
                self.header.copy_from_slice(&window[at..at + HEADER_LEN]);
                break Some((base + at as u64, header));
            }
            if read == 0 {
                break None;
            }
            let keep_from = window.len().saturating_sub(HEADER_LEN - 1);
            base += keep_from as u64;
            window.drain(..keep_from);
            if base - start > max_skip {
                break None;
            }
        };
        self.window = window;
        if let Some((offset, _)) = found {
            self.seek_to(offset + HEADER_LEN as u64)?;
        }
        Ok(found)
    }

    fn next_set_start(&mut self, max_skip: u64) -> io::Result<Option<(u64, Header)>> {
        let mut junk = 0;
        loop {
            let from = self.pos;
            let Some((offset, header)) = self.next_header(max_skip.saturating_sub(junk))? else {
                return Ok(None);
            };
            junk += offset.saturating_sub(from);
            if header.has_audio() && header.is_first() {
                return Ok(Some((offset, header)));
            }
            self.seek_to(offset + block_len(&header))?;
        }
    }

    fn read_body(&mut self, header: &Header, block: &mut Vec<u8>) -> io::Result<bool> {
        let len = header.block_len;
        block.clear();
        block.resize(len, 0);
        block[..HEADER_LEN].copy_from_slice(&self.header);
        let read = self.read_into(&mut block[HEADER_LEN..])?;
        Ok(read == len - HEADER_LEN)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Format {
    sample_rate: u32,
    channels: u8,
    bytes_per_sample: u8,
    float: bool,
    unity_exp: u8,
    dsd_rate: Option<u32>,
}

struct Set {
    offset: u64,
    index: u64,
    frames: usize,
    total: Option<u64>,
    format: Format,
    samples: Vec<i32>,
}

enum Next {
    Set(Set),
    Bad(String),
    End,
}

pub(crate) struct WavPackSource {
    blocks: Blocks,
    block: Vec<u8>,
    members: Vec<Vec<i32>>,
    first_set: u64,
    format: Format,
    total: Option<u64>,
    frame: u64,
    skip: u64,
    bad_sets: u32,
    ready: AudioSamples,
    ready_at: usize,
    converter: Option<DsdConverter>,
}

impl WavPackSource {
    pub(crate) fn open(path: &Path) -> Result<Self, AudioError> {
        let file = File::open(path).map_err(AudioError::Io)?;
        let len = file.metadata().map_err(AudioError::Io)?.len();
        Self::new(Box::new(BufReader::new(file)), Some(len))
    }

    pub(crate) fn open_stream(stream: Box<dyn MediaStream>) -> Result<Self, AudioError> {
        let len = stream.byte_len();
        Self::new(Box::new(stream), len)
    }

    fn new(input: Box<dyn Input>, len: Option<u64>) -> Result<Self, AudioError> {
        let mut blocks = Blocks {
            input,
            pos: 0,
            len,
            window: Vec::new(),
            header: [0; HEADER_LEN],
        };
        let mut block = Vec::new();
        let mut members = Vec::new();
        let first = match next_set(&mut blocks, &mut block, &mut members)? {
            Next::Set(set) => set,
            Next::Bad(reason) => return Err(AudioError::Decoder(format!("WavPack: {reason}"))),
            Next::End => {
                return Err(AudioError::Decoder(
                    "WavPack: no audio block found".to_string(),
                ));
            }
        };
        let format = first.format;
        let converter = format
            .dsd_rate
            .map(|rate| DsdConverter::new(format.channels, rate, false));
        let mut source = Self {
            blocks,
            block,
            members,
            first_set: first.offset,
            format,
            total: first.total.filter(|_| first.index == 0),
            frame: first.index,
            skip: 0,
            bad_sets: 0,
            ready: AudioSamples::S16(Vec::new()),
            ready_at: 0,
            converter,
        };
        source.accept(first);
        Ok(source)
    }

    pub(crate) fn is_dsd(&self) -> bool {
        self.format.dsd_rate.is_some()
    }

    fn output_rate(&self) -> u32 {
        self.converter
            .as_ref()
            .map_or(self.format.sample_rate, DsdConverter::pcm_sample_rate)
    }

    fn bit_depth(&self) -> u8 {
        if self.is_dsd() {
            DSD_PCM_BITS
        } else if self.format.float {
            32
        } else {
            self.format.bytes_per_sample.max(2) * 8
        }
    }

    fn seconds(&self, frames: u64) -> f64 {
        match self.format.dsd_rate {
            Some(rate) => frames as f64 * 8.0 / f64::from(rate),
            None => frames as f64 / f64::from(self.format.sample_rate),
        }
    }

    fn accept(&mut self, set: Set) {
        self.frame = set.index + set.frames as u64;
        let channels = usize::from(self.format.channels);
        let drop = (self.skip.min(set.frames as u64)) as usize;
        self.skip -= drop as u64;
        let samples = &set.samples[drop * channels..];
        self.ready_at = 0;
        self.ready = match self.converter.as_mut() {
            Some(converter) => {
                let frames = samples.len() / channels;
                let mut planes = vec![Vec::with_capacity(frames); channels];
                for frame in samples.chunks_exact(channels) {
                    for (plane, &byte) in planes.iter_mut().zip(frame) {
                        plane.push(byte as u8);
                    }
                }
                AudioSamples::F32(converter.convert(&planes))
            }
            None if self.format.float => {
                let scale = 2f32
                    .powi(i32::from(wavpack::FLOAT_UNITY_EXP) - i32::from(self.format.unity_exp));
                AudioSamples::F32(
                    samples
                        .iter()
                        .map(|&s| f32::from_bits(s as u32) * scale)
                        .collect(),
                )
            }
            None => match self.format.bytes_per_sample {
                1 => AudioSamples::S16(samples.iter().map(|&s| (s << 8) as i16).collect()),
                2 => AudioSamples::S16(samples.iter().map(|&s| s as i16).collect()),
                3 => AudioSamples::S24(samples.iter().map(|&s| I24::new(s)).collect()),
                _ => AudioSamples::S32(samples.to_vec()),
            },
        };
    }

    fn take_chunk(&mut self) -> Option<AudioBatch> {
        let len = self.ready.len();
        if self.ready_at >= len {
            return None;
        }
        let end = len.min(self.ready_at + CHUNK_FRAMES * usize::from(self.format.channels));
        let range = self.ready_at..end;
        self.ready_at = end;
        let data = match &self.ready {
            AudioSamples::S16(data) => AudioSamples::S16(data[range].to_vec()),
            AudioSamples::S24(data) => AudioSamples::S24(data[range].to_vec()),
            AudioSamples::S32(data) => AudioSamples::S32(data[range].to_vec()),
            AudioSamples::F32(data) => AudioSamples::F32(data[range].to_vec()),
        };
        Some(AudioBatch {
            data,
            metadata: Metadata {
                sample_rate: self.output_rate(),
                channels: ChannelCount::from_u8(self.format.channels),
                bit_depth: self.bit_depth(),
            },
        })
    }

    fn locate(&mut self, target: u64, total: u64) -> io::Result<(u64, u64)> {
        let mut low = (self.first_set, 0u64);
        let mut high = (self.blocks.byte_len()?, total);
        let one_block_sets = self.format.channels <= 2;
        let part = target as f64 / total.max(1) as f64;
        let mut guess = low.0 + (part * high.0.saturating_sub(low.0) as f64) as u64;
        let mut step_back = STEP_BACK;
        let mut last: Option<(u64, u64)> = None;
        for _ in 0..SEEK_PROBES {
            if high.0 <= low.0 {
                break;
            }
            let at = guess.clamp(low.0, high.0 - 1);
            self.blocks.seek_to(at)?;
            let reach = (high.0 - at).min(RESYNC_LIMIT);
            let found = self.blocks.next_set_start(reach)?;
            let Some((offset, header)) = found.filter(|(offset, _)| *offset < high.0) else {
                if at - low.0 <= RESYNC_LIMIT {
                    break;
                }
                high.0 = at;
                guess = at.saturating_sub(step_back);
                step_back = step_back.saturating_mul(4);
                continue;
            };
            let index = header.index;
            let frames = u64::from(header.frames);
            if index <= target && target < index + frames {
                return Ok((offset, index));
            }
            if index > target {
                high = (offset, index);
            } else {
                low = (offset + block_len(&header), index + frames);
                if target - low.1 <= frames * WALK_BLOCKS {
                    break;
                }
            }
            let per_frame = match last.replace((offset, index)) {
                _ if one_block_sets => block_len(&header) as f64 / frames as f64,
                Some((before, at_frame)) if at_frame != index => {
                    offset.abs_diff(before) as f64 / index.abs_diff(at_frame) as f64
                }
                _ => {
                    high.0.saturating_sub(low.0) as f64 / high.1.saturating_sub(low.1).max(1) as f64
                }
            };
            let set_len = per_frame * frames as f64;
            guess = if index > target {
                let sets = (index - target).div_ceil(frames) as f64 + LAND_BEFORE;
                offset.saturating_sub((sets * set_len) as u64)
            } else {
                let sets = ((target - low.1) / frames) as f64 - LAND_BEFORE;
                low.0.saturating_add((sets.max(0.0) * set_len) as u64)
            };
        }
        self.blocks.seek_to(low.0)?;
        let mut found = None;
        while let Some((offset, header)) = self.blocks.next_set_start(RESYNC_LIMIT)? {
            let index = header.index;
            found = Some((offset, index));
            if index + u64::from(header.frames) > target {
                break;
            }
            self.blocks.seek_to(offset + block_len(&header))?;
        }
        found.ok_or_else(|| io::Error::other("no WavPack block at the seek target"))
    }
}

fn next_set(
    blocks: &mut Blocks,
    block: &mut Vec<u8>,
    members: &mut Vec<Vec<i32>>,
) -> Result<Next, AudioError> {
    members.clear();
    let mut start: Option<(u64, Header, Format)> = None;
    loop {
        let Some((offset, header)) = blocks.next_header(RESYNC_LIMIT).map_err(AudioError::Io)?
        else {
            return Ok(Next::End);
        };
        if !header.has_audio() {
            blocks
                .seek_to(offset + block_len(&header))
                .map_err(AudioError::Io)?;
            continue;
        }
        if header.is_first() {
            start = None;
            members.clear();
        } else if start.is_none() {
            blocks
                .seek_to(offset + block_len(&header))
                .map_err(AudioError::Io)?;
            continue;
        }
        if !blocks.read_body(&header, block).map_err(AudioError::Io)? {
            return Ok(Next::End);
        }
        let decoded = match wavpack::decode(&header, block) {
            Ok(decoded) => decoded,
            Err(e) => return Ok(Next::Bad(e.to_string())),
        };
        let frames = header.frames as usize;
        let (first_offset, first, mut format) = start.take().unwrap_or_else(|| {
            let format = match decoded.format {
                wavpack::Format::Dsd => Format {
                    sample_rate: decoded.sample_rate / 8,
                    channels: 0,
                    bytes_per_sample: 1,
                    float: false,
                    unity_exp: wavpack::FLOAT_UNITY_EXP,
                    dsd_rate: Some(decoded.sample_rate),
                },
                wavpack::Format::Float { unity_exp } => Format {
                    sample_rate: decoded.sample_rate,
                    channels: 0,
                    bytes_per_sample: 4,
                    float: true,
                    unity_exp,
                    dsd_rate: None,
                },
                wavpack::Format::Int { bytes } => Format {
                    sample_rate: decoded.sample_rate,
                    channels: 0,
                    bytes_per_sample: bytes,
                    float: false,
                    unity_exp: wavpack::FLOAT_UNITY_EXP,
                    dsd_rate: None,
                },
            };
            (offset, header, format)
        });
        if header.frames != first.frames || header.index != first.index {
            return Ok(Next::Bad("a channel set that does not line up".to_string()));
        }
        format.channels = match format.channels.checked_add(decoded.channels) {
            Some(total) => total,
            None => return Ok(Next::Bad("too many channels".to_string())),
        };
        members.push(decoded.samples);
        if !header.is_final() {
            start = Some((first_offset, first, format));
            continue;
        }
        let samples = if members.len() == 1 {
            members.pop().unwrap_or_default()
        } else {
            let mut interleaved = Vec::with_capacity(frames * usize::from(format.channels));
            for frame in 0..frames {
                for member in members.iter() {
                    let width = member.len() / frames;
                    interleaved.extend_from_slice(&member[frame * width..(frame + 1) * width]);
                }
            }
            interleaved
        };
        return Ok(Next::Set(Set {
            offset: first_offset,
            index: first.index,
            frames,
            total: first.total,
            format,
            samples,
        }));
    }
}

impl AudioSource for WavPackSource {
    fn params(&self) -> StreamParams {
        let params = StreamParams::new(
            self.output_rate(),
            ChannelCount::from_u8(self.format.channels),
            self.bit_depth(),
        );
        match self.format.dsd_rate {
            Some(rate) => params.with_dsd_rate(rate),
            None => params,
        }
    }

    fn next_buffer(&mut self) -> Result<Option<AudioBatch>, AudioError> {
        loop {
            if let Some(batch) = self.take_chunk() {
                return Ok(Some(batch));
            }
            if self.total.is_some_and(|total| self.frame >= total) {
                return Ok(None);
            }
            let reason = match next_set(&mut self.blocks, &mut self.block, &mut self.members)? {
                Next::Set(set) if set.format == self.format => {
                    self.bad_sets = 0;
                    self.accept(set);
                    continue;
                }
                Next::Set(_) => "the stream changes its format".to_string(),
                Next::Bad(reason) => reason,
                Next::End => return Ok(None),
            };
            self.bad_sets += 1;
            if self.bad_sets >= MAX_BAD_SETS {
                return Err(AudioError::Decoder(format!("WavPack: {reason}")));
            }
        }
    }

    fn seek(&mut self, position: f32) -> Result<Duration, AudioError> {
        let position = f64::from(position.clamp(0.0, 1.0));
        let total = self.total.unwrap_or(0);
        let target = ((total as f64 * position) as u64).min(total.saturating_sub(1));
        if target == 0 && self.total.is_none() && position > 0.0 {
            return Err(AudioError::Decoder(
                "WavPack: cannot seek in a stream of unknown length".to_string(),
            ));
        }
        let resume = self.blocks.pos;
        let located = if target == 0 {
            Ok((self.first_set, 0))
        } else {
            self.locate(target, total)
        };
        let index = match located.and_then(|(offset, index)| {
            self.blocks.seek_to(offset)?;
            Ok(index)
        }) {
            Ok(index) => index,
            Err(e) => {
                if resume == LOST || self.blocks.seek_to(resume).is_err() {
                    self.blocks.pos = LOST;
                }
                return Err(AudioError::Io(e));
            }
        };
        self.frame = index;
        self.bad_sets = 0;
        self.ready_at = self.ready.len();
        let landed = match self.converter.as_mut() {
            Some(converter) => {
                converter.reset();
                self.skip = 0;
                index
            }
            None => {
                self.skip = target.saturating_sub(index);
                target.max(index)
            }
        };
        Ok(Duration::from_secs_f64(self.seconds(landed)))
    }

    fn duration(&self) -> Option<Duration> {
        self.total
            .map(|total| Duration::from_secs_f64(self.seconds(total)))
    }
}
