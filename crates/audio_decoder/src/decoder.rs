use audio_common::{
    AudioBatch, AudioError, AudioSamples, AudioSource, ChannelCount, I24, Metadata, ReplayGain,
    StreamParams,
};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;
use symphonia::core::audio::{Audio, GenericAudioBufferRef};
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_AAC, CODEC_ID_ALAC, CODEC_ID_FLAC, CODEC_ID_MP3, CODEC_ID_OPUS, CODEC_ID_PCM_F32LE,
    CODEC_ID_PCM_S16BE, CODEC_ID_PCM_S16LE, CODEC_ID_PCM_S24BE, CODEC_ID_PCM_S24LE,
    CODEC_ID_PCM_S32LE, CODEC_ID_VORBIS,
};
use symphonia::core::codecs::audio::{AudioCodecId, AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardTag, Tag};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Time, Timestamp};
use symphonia_common::apple::audio::alac::MagicCookie;

mod splice;
mod wavpack;

use splice::{Handle, Origin, Splicer};
use wavpack::WavPackSource;

const SPLICE_MARGIN: f64 = 1.25;

// ============================================================================
// APE source — uses ape-decoder crate for Monkey's Audio (.ape) files
// ============================================================================

const APE_CHUNK_SAMPLES: usize = 4096;

struct ApeSource {
    ape_decoder: ape_decoder::ApeDecoder<File>,
    sample_rate: u32,
    channels: ChannelCount,
    bit_depth: u8,
    total_samples: u64,
    total_duration: Duration,
    block_align: u16,
    current_frame: u32,
    total_frames: u32,
    pcm_buffer: Vec<u8>,
    pcm_offset: usize,
    skip_after_seek: usize,
}

impl ApeSource {
    fn open(path: &Path) -> Result<Self, AudioError> {
        let file = File::open(path).map_err(AudioError::Io)?;
        let decoder = ape_decoder::ApeDecoder::new(file)
            .map_err(|e| AudioError::Decoder(format!("APE: {}", e)))?;

        let info = decoder.info();
        let sample_rate = info.sample_rate;
        let channels = ChannelCount::from_u8(info.channels as u8);
        let bit_depth = info.bits_per_sample as u8;
        let total_samples = info.total_samples;
        let total_duration = Duration::from_millis(info.duration_ms);
        let block_align = info.block_align;
        let total_frames = info.total_frames;

        Ok(Self {
            ape_decoder: decoder,
            sample_rate,
            channels,
            bit_depth,
            total_samples,
            total_duration,
            block_align,
            current_frame: 0,
            total_frames,
            pcm_buffer: Vec::new(),
            pcm_offset: 0,
            skip_after_seek: 0,
        })
    }
}

fn pcm_to_samples(pcm: &[u8], bit_depth: u8) -> AudioSamples {
    match bit_depth {
        16 => {
            let mut samples = Vec::with_capacity(pcm.len() / 2);
            for chunk in pcm.as_chunks::<2>().0 {
                samples.push(i16::from_le_bytes(*chunk));
            }
            AudioSamples::S16(samples)
        }
        24 => {
            let mut samples = Vec::with_capacity(pcm.len() / 3);
            for chunk in pcm.as_chunks::<3>().0 {
                let sign = if chunk[2] & 0x80 != 0 { 0xFFu8 } else { 0x00u8 };
                let raw = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], sign]);
                samples.push(I24::new(raw));
            }
            AudioSamples::S24(samples)
        }
        32 => {
            let mut samples = Vec::with_capacity(pcm.len() / 4);
            for chunk in pcm.as_chunks::<4>().0 {
                samples.push(i32::from_le_bytes(*chunk));
            }
            AudioSamples::S32(samples)
        }
        _ => {
            let mut samples = Vec::with_capacity(pcm.len() / 2);
            for chunk in pcm.as_chunks::<2>().0 {
                samples.push(i16::from_le_bytes(*chunk));
            }
            AudioSamples::S16(samples)
        }
    }
}

impl AudioSource for ApeSource {
    fn params(&self) -> StreamParams {
        StreamParams::new(self.sample_rate, self.channels, self.bit_depth)
    }

    fn next_buffer(&mut self) -> Result<Option<AudioBatch>, AudioError> {
        let channels = self.channels.to_u8() as usize;
        let bytes_per_sample = (self.bit_depth / 8) as usize;
        let sample_size = bytes_per_sample * channels;
        let chunk_bytes = APE_CHUNK_SAMPLES * sample_size;

        loop {
            let available = self.pcm_buffer.len().saturating_sub(self.pcm_offset);
            if available > 0 {
                let end = (self.pcm_offset + chunk_bytes).min(self.pcm_buffer.len());
                let chunk = &self.pcm_buffer[self.pcm_offset..end];
                self.pcm_offset = end;

                return Ok(Some(AudioBatch {
                    data: pcm_to_samples(chunk, self.bit_depth),
                    metadata: Metadata {
                        sample_rate: self.sample_rate,
                        channels: self.channels,
                        bit_depth: self.bit_depth,
                    },
                }));
            }

            if self.current_frame >= self.total_frames {
                return Ok(None);
            }

            let frame_pcm = self
                .ape_decoder
                .decode_frame(self.current_frame)
                .map_err(|e| AudioError::Decoder(format!("APE: {}", e)))?;
            self.current_frame += 1;

            self.pcm_buffer = frame_pcm;
            self.pcm_offset = 0;

            if self.skip_after_seek > 0 {
                self.pcm_offset = self.skip_after_seek.min(self.pcm_buffer.len());
                self.skip_after_seek = 0;
            }
        }
    }

    fn seek(&mut self, position: f32) -> Result<Duration, AudioError> {
        let position = position.clamp(0.0, 1.0);
        let target_sample = (self.total_samples as f64 * position as f64) as u64;

        let result = self
            .ape_decoder
            .seek(target_sample)
            .map_err(|e| AudioError::Decoder(format!("APE seek: {}", e)))?;

        self.current_frame = result.frame_index;
        self.pcm_buffer.clear();
        self.pcm_offset = 0;
        self.skip_after_seek = result.skip_samples as usize * self.block_align as usize;

        let position_secs = target_sample as f64 / self.sample_rate as f64;
        Ok(Duration::from_secs_f64(position_secs))
    }

    fn duration(&self) -> Option<Duration> {
        Some(self.total_duration)
    }
}

// ============================================================================
// DSD source — uses the dsd crate for DSF/DFF (DSD -> PCM decimation)
// ============================================================================

struct DsdAdapter {
    inner: dsd::DsdSource,
}

impl DsdAdapter {
    fn open(path: &Path) -> Result<Self, AudioError> {
        let inner = dsd::DsdSource::open(path).map_err(|e| AudioError::Decoder(e.to_string()))?;
        Ok(Self { inner })
    }
}

impl AudioSource for DsdAdapter {
    fn params(&self) -> StreamParams {
        let p = self.inner.params();
        StreamParams::new(
            p.pcm_sample_rate,
            ChannelCount::from_u8(p.channels),
            p.pcm_bit_depth,
        )
        .with_dsd_rate(p.dsd_rate)
    }

    fn next_buffer(&mut self) -> Result<Option<AudioBatch>, AudioError> {
        let p = self.inner.params();
        let interleaved = self
            .inner
            .next_buffer()
            .map_err(|e| AudioError::Decoder(e.to_string()))?;

        Ok(interleaved.map(|data| AudioBatch {
            data: AudioSamples::F32(data),
            metadata: Metadata {
                sample_rate: p.pcm_sample_rate,
                channels: ChannelCount::from_u8(p.channels),
                bit_depth: p.pcm_bit_depth,
            },
        }))
    }

    fn seek(&mut self, position: f32) -> Result<Duration, AudioError> {
        self.inner
            .seek(position)
            .map_err(|e| AudioError::Decoder(e.to_string()))
    }

    fn duration(&self) -> Option<Duration> {
        self.inner.duration()
    }
}

// ============================================================================
// Symphonia decoder — handles all other formats via Symphonia
// ============================================================================

static CODECS: LazyLock<CodecRegistry> = LazyLock::new(|| {
    let mut registry = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    registry.register_audio_decoder::<symphonia_adapter_libopus::OpusDecoder>();
    registry
});

const OPUS_PREROLL_MS: i64 = 320;

fn opus_output_gain(params: &AudioCodecParameters) -> Option<f32> {
    let head = params.extra_data.as_deref()?;
    if !head.starts_with(b"OpusHead") {
        return None;
    }
    let raw = i16::from_le_bytes([*head.get(16)?, *head.get(17)?]);
    (raw != 0).then(|| 10f32.powf(f32::from(raw) / (20.0 * 256.0)))
}

#[derive(Default)]
struct TagGain {
    gain_db: Option<f32>,
    peak: Option<f32>,
    r128_db: Option<f32>,
}

impl TagGain {
    fn collect(&mut self, tags: &[Tag]) {
        for tag in tags {
            match &tag.std {
                Some(StandardTag::ReplayGainTrackGain(value)) => {
                    self.gain_db = parse_gain_db(value).or(self.gain_db);
                }
                Some(StandardTag::ReplayGainTrackPeak(value)) => {
                    self.peak = parse_peak(value).or(self.peak);
                }
                Some(_) => {}
                None => {
                    let key = tag.raw.key.trim_start_matches("TXXX:");
                    let value = tag.raw.value.to_string();
                    if key.eq_ignore_ascii_case("REPLAYGAIN_TRACK_GAIN") {
                        self.gain_db = parse_gain_db(&value).or(self.gain_db);
                    } else if key.eq_ignore_ascii_case("REPLAYGAIN_TRACK_PEAK") {
                        self.peak = parse_peak(&value).or(self.peak);
                    } else if key.eq_ignore_ascii_case("R128_TRACK_GAIN") {
                        self.r128_db = parse_r128_db(&value).or(self.r128_db);
                    }
                }
            }
        }
    }

    fn gain(self) -> Option<ReplayGain> {
        match (self.gain_db, self.r128_db) {
            (Some(gain_db), _) => Some(ReplayGain {
                gain_db,
                peak: self.peak,
            }),
            (None, Some(r128_db)) => Some(ReplayGain {
                gain_db: r128_db + R128_TO_REPLAY_GAIN_DB,
                peak: None,
            }),
            (None, None) => None,
        }
    }
}

const R128_TO_REPLAY_GAIN_DB: f32 = 5.0;

fn parse_gain_db(value: &str) -> Option<f32> {
    let value = value.trim();
    let number = match value.len().checked_sub(2) {
        Some(cut) if value.is_char_boundary(cut) && value[cut..].eq_ignore_ascii_case("db") => {
            value[..cut].trim_end()
        }
        _ => value,
    };
    number.parse::<f32>().ok().filter(|db| db.is_finite())
}

fn parse_peak(value: &str) -> Option<f32> {
    value
        .trim()
        .parse::<f32>()
        .ok()
        .filter(|peak| peak.is_finite() && *peak > 0.0)
}

fn parse_r128_db(value: &str) -> Option<f32> {
    let q78 = value.trim().parse::<i16>().ok()?;
    Some(f32::from(q78) / 256.0)
}

fn read_replay_gain(
    format: &mut dyn symphonia::core::formats::FormatReader,
    track_id: u32,
) -> Option<ReplayGain> {
    let mut found = TagGain::default();
    let mut metadata = format.metadata();
    loop {
        if let Some(revision) = metadata.current() {
            found.collect(&revision.media.tags);
            for per_track in &revision.per_track {
                if per_track.track_id == u64::from(track_id) {
                    found.collect(&per_track.metadata.tags);
                }
            }
        }
        if metadata.pop().is_none() {
            break;
        }
    }
    found.gain()
}

fn alac_bit_depth(params: &AudioCodecParameters) -> Option<u32> {
    let cookie = MagicCookie::read(params.extra_data.as_deref()?).ok()?;
    Some(u32::from(cookie.bit_depth))
}

struct SymphoniaDecoder {
    format: Box<dyn symphonia::core::formats::FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::audio::AudioDecoder>,
    track_id: u32,
    codec_params: AudioCodecParameters,
    duration: Option<Duration>,
    exact_frames: Option<u64>,
    start_time: Option<Time>,
    opus: bool,
    gain: Option<f32>,
    replay_gain: Option<ReplayGain>,
    pending: Option<Packet>,
    splicer: Option<Splicer>,
    spliced_at: Option<u64>,
}

impl SymphoniaDecoder {
    fn open(path: &Path) -> Result<Self, AudioError> {
        let file = File::open(path).map_err(AudioError::Io)?;
        Self::from_source(
            Box::new(file),
            path.extension().and_then(|ext| ext.to_str()),
            Origin::File(path.to_path_buf()),
        )
    }

    fn from_source(
        source: Box<dyn symphonia::core::io::MediaSource>,
        extension: Option<&str>,
        origin: Origin,
    ) -> Result<Self, AudioError> {
        let mss = MediaSourceStream::new(source, Default::default());

        let mut hint = Hint::new();
        if let Some(ext) = extension {
            hint.with_extension(ext);
        }

        let mut format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| AudioError::Decoder(e.to_string()))?;

        let track = format
            .default_track(TrackType::Audio)
            .or_else(|| format.first_track(TrackType::Audio))
            .ok_or(AudioError::Decoder("No audio track found".to_string()))?;

        let track_id = track.id;
        let num_frames = track.num_frames;
        let start_time = track
            .time_base
            .and_then(|time_base| time_base.calc_time(track.start_ts));
        let mut codec_params = track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .cloned()
            .ok_or(AudioError::Decoder("No audio codec parameters".to_string()))?;
        if codec_params.codec == CODEC_ID_ALAC
            && let Some(bits) = alac_bit_depth(&codec_params)
        {
            codec_params.bits_per_sample = Some(bits);
        }

        let sample_rate = codec_params
            .sample_rate
            .ok_or(AudioError::Decoder("No sample rate".to_string()))?;

        let duration = num_frames.map(|frames| {
            let secs = frames as f64 / sample_rate as f64;
            Duration::from_secs_f64(secs)
        });
        let sample_exact = matches!(
            codec_kind(codec_params.codec),
            Codec::Flac | Codec::Alac | Codec::Pcm
        ) && track.start_ts.get() == 0
            && track
                .time_base
                .is_some_and(|tb| tb.numer.get() == 1 && tb.denom.get() == sample_rate);
        let mut pending = None;
        let exact_frames = if sample_exact && num_frames.is_some() {
            match format.next_packet() {
                Ok(Some(packet)) => {
                    let starts_at_zero = packet.track_id == track_id && packet.pts.get() == 0;
                    pending = Some(packet);
                    num_frames.filter(|_| starts_at_zero)
                }
                Ok(None) | Err(_) => None,
            }
        } else {
            None
        };

        let decoder_opts = AudioDecoderOptions::default();
        let decoder = CODECS
            .make_audio_decoder(&codec_params, &decoder_opts)
            .map_err(|e| AudioError::Decoder(e.to_string()))?;

        let splicer = exact_frames
            .filter(|_| codec_params.codec == CODEC_ID_FLAC)
            .and(codec_params.extra_data.as_deref())
            .and_then(|stream_info| Splicer::new(origin, stream_info));

        let opus = codec_params.codec == CODEC_ID_OPUS;
        let gain = if opus {
            opus_output_gain(&codec_params)
        } else {
            None
        };
        let replay_gain = read_replay_gain(format.as_mut(), track_id);

        Ok(Self {
            format,
            decoder,
            track_id,
            codec_params,
            duration,
            exact_frames,
            start_time,
            opus,
            gain,
            replay_gain,
            pending,
            splicer,
            spliced_at: None,
        })
    }

    fn splice(
        &self,
        start: u64,
    ) -> Result<Box<dyn symphonia::core::formats::FormatReader>, AudioError> {
        let Some(splicer) = &self.splicer else {
            return Err(AudioError::Decoder(
                "this track cannot be spliced".to_string(),
            ));
        };
        let source = splicer.open_at(start).map_err(AudioError::Io)?;
        let mut hint = Hint::new();
        hint.with_extension("flac");
        symphonia::default::get_probe()
            .probe(
                &hint,
                MediaSourceStream::new(Box::new(source), Default::default()),
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| AudioError::Decoder(e.to_string()))
    }

    fn unsplice(&mut self) -> Result<(), AudioError> {
        let Some(audio_start) = self.splicer.as_ref().map(|s| s.audio().0) else {
            return Ok(());
        };
        if self.spliced_at.is_none_or(|at| at == audio_start) {
            return Ok(());
        }
        self.format = self.splice(audio_start)?;
        self.spliced_at = Some(audio_start);
        self.pending = None;
        self.decoder.reset();
        Ok(())
    }

    fn seek_near(&mut self, fraction: f64, span: u64) -> Result<Option<u64>, AudioError> {
        let (Some(splicer), Some(total)) = (&self.splicer, self.exact_frames) else {
            return Ok(None);
        };
        let (audio_start, audio_len) = splicer.audio();
        if total == 0 {
            return Ok(None);
        }
        let slack = splicer.slack();
        let into = (fraction.clamp(0.0, 1.0) * audio_len as f64) as u64;
        let start = audio_start + into.min(audio_len.saturating_sub(slack));
        let bytes = (span as f64 * audio_len as f64 / total as f64 * SPLICE_MARGIN) as u64 + slack;
        splicer.will_need(start, bytes);
        let mut format = self.splice(start)?;
        let packet = loop {
            match format.next_packet() {
                Ok(Some(packet)) if packet.track_id == self.track_id => break packet,
                Ok(Some(_)) => continue,
                Ok(None) => {
                    return Err(AudioError::Decoder(
                        "no FLAC frame after the requested position".to_string(),
                    ));
                }
                Err(e) => return Err(AudioError::Decoder(e.to_string())),
            }
        };
        let landed = u64::try_from(packet.pts.get())
            .map_err(|_| AudioError::Decoder("a FLAC frame before the start".to_string()))?;
        self.format = format;
        self.spliced_at = Some(start);
        self.decoder.reset();
        self.pending = Some(packet);
        Ok(Some(landed))
    }

    fn discard_before(&mut self, target: Timestamp) -> Result<Option<Timestamp>, AudioError> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(None),
                Err(symphonia::core::errors::Error::IoError(ref e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(AudioError::Decoder(e.to_string())),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            if packet
                .pts
                .checked_add(packet.dur)
                .is_some_and(|end| end <= target)
            {
                let _ = self.decoder.decode(&packet);
                continue;
            }
            let first = packet.pts;
            self.pending = Some(packet);
            return Ok(Some(first));
        }
    }

    fn decode_next(&mut self) -> Result<Option<AudioBatch>, AudioError> {
        loop {
            let packet = match self.pending.take() {
                Some(packet) => packet,
                None => match self.format.next_packet() {
                    Ok(Some(p)) => p,
                    Ok(None) => return Ok(None),
                    Err(symphonia::core::errors::Error::IoError(ref e))
                        if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                    {
                        return Ok(None);
                    }
                    Err(e) => return Err(AudioError::Decoder(e.to_string())),
                },
            };

            if packet.track_id != self.track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded_buffer) => decoded_buffer,
                Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
                Err(e) => return Err(AudioError::Decoder(e.to_string())),
            };

            let symphonia_spec = decoded.spec();
            let sample_rate = symphonia_spec.rate();
            let channels = ChannelCount::from_u8(symphonia_spec.channels().count() as u8);

            let mut audio_sample = map_audio_buffer_ref(decoded);
            if let (Some(gain), AudioSamples::F32(samples)) = (self.gain, &mut audio_sample) {
                samples.iter_mut().for_each(|sample| *sample *= gain);
            }

            return Ok(Some(AudioBatch {
                data: audio_sample,
                metadata: Metadata {
                    sample_rate,
                    channels,
                    bit_depth: self.codec_params.bits_per_sample.unwrap_or(16) as u8,
                },
            }));
        }
    }
}

impl AudioSource for SymphoniaDecoder {
    fn params(&self) -> StreamParams {
        let sample_rate = self.codec_params.sample_rate.unwrap_or(44100);
        let channels = self
            .codec_params
            .channels
            .as_ref()
            .map(|c| ChannelCount::from_u8(c.count() as u8))
            .unwrap_or(ChannelCount::Stereo);

        let bit_depth = self.codec_params.bits_per_sample.unwrap_or(16);

        StreamParams::new(sample_rate, channels, bit_depth as u8)
    }

    fn next_buffer(&mut self) -> Result<Option<AudioBatch>, AudioError> {
        self.decode_next()
    }

    fn seek(&mut self, position: f32) -> Result<Duration, AudioError> {
        let duration = self
            .duration
            .ok_or_else(|| AudioError::Decoder("Seek needs a known duration".to_string()))?
            .mul_f32(position);

        let target = Time::try_new(duration.as_secs() as i64, duration.subsec_nanos())
            .ok_or_else(|| AudioError::Decoder("Seek position out of range".to_string()))?;
        let target = self.start_time.map_or(target, |start| target.max(start));
        let seek_time = if self.opus {
            let earlier = target.checked_sub_millis(OPUS_PREROLL_MS).unwrap_or(target);
            self.start_time.map_or(earlier, |start| earlier.max(start))
        } else {
            target
        };

        self.unsplice()?;
        let seeked = self
            .format
            .seek(
                symphonia::core::formats::SeekMode::Coarse,
                symphonia::core::formats::SeekTo::Time {
                    time: seek_time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| AudioError::Decoder(e.to_string()))?;
        self.pending = None;

        let sample_rate = self
            .codec_params
            .sample_rate
            .ok_or_else(|| AudioError::Decoder("Sample rate unknown after seek".to_string()))?;
        let mut landed = seeked.actual_ts;
        if self.opus {
            self.decoder = CODECS
                .make_audio_decoder(&self.codec_params, &AudioDecoderOptions::default())
                .map_err(|e| AudioError::Decoder(e.to_string()))?;
            let target_ts =
                Timestamp::new((target.as_secs_f64() * sample_rate as f64).round() as i64);
            if let Some(first) = self.discard_before(target_ts)? {
                landed = first;
            }
        } else {
            self.decoder.reset();
        }

        let seconds = (landed.get() as f64 / sample_rate as f64).max(0.0);
        Ok(Duration::from_secs_f64(seconds))
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }

    fn exact_frames(&self) -> Option<u64> {
        self.exact_frames
    }

    fn seek_frame(&mut self, frame: u64) -> Result<u64, AudioError> {
        if self.exact_frames.is_none() {
            return Err(AudioError::Decoder(
                "this track cannot seek to an exact frame".to_string(),
            ));
        }
        self.unsplice()?;
        let ts = i64::try_from(frame)
            .map(Timestamp::new)
            .map_err(|_| AudioError::Decoder("Seek position out of range".to_string()))?;
        let seeked = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Timestamp {
                    ts,
                    track_id: self.track_id,
                },
            )
            .map_err(|e| AudioError::Decoder(e.to_string()))?;
        self.pending = None;
        self.decoder.reset();
        u64::try_from(seeked.actual_ts.get())
            .map_err(|_| AudioError::Decoder("Seek landed before the start".to_string()))
    }
}

// ============================================================================
// Combined Decoder — selects APE or Symphonia based on file extension
// ============================================================================

pub type Superseded = Box<dyn Fn() -> bool + Send + Sync>;

pub trait MediaStream: Read + Seek + Send + Sync {
    fn byte_len(&self) -> Option<u64>;

    fn give_up_waiting_when(&mut self, _superseded: Superseded) {}

    fn will_need(&mut self, _start: u64, _len: u64) {}
}

pub fn can_stream(extension: &str) -> bool {
    !matches!(
        extension.to_ascii_lowercase().as_str(),
        "ape" | "dsf" | "dff"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Mp3,
    Aac,
    Alac,
    Flac,
    Vorbis,
    Opus,
    Pcm,
    Ape,
    WavPack,
    Dsd,
    Other,
}

#[allow(private_interfaces)]
pub enum Decoder {
    Symphonia(Box<SymphoniaDecoder>),
    Ape(Box<ApeSource>),
    Dsd(Box<DsdAdapter>),
    WavPack(Box<WavPackSource>),
}

impl Decoder {
    pub fn open(path: &Path) -> Result<Self, AudioError> {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase()
            .as_str()
        {
            "ape" => Ok(Decoder::Ape(Box::new(ApeSource::open(path)?))),
            "dsf" | "dff" => Ok(Decoder::Dsd(Box::new(DsdAdapter::open(path)?))),
            "wv" => Ok(Decoder::WavPack(Box::new(WavPackSource::open(path)?))),
            _ => Ok(Decoder::Symphonia(Box::new(SymphoniaDecoder::open(path)?))),
        }
    }

    pub fn open_stream(
        stream: Box<dyn MediaStream>,
        extension: Option<&str>,
    ) -> Result<Self, AudioError> {
        if extension.is_some_and(|ext| !can_stream(ext)) {
            return Err(AudioError::Decoder(format!(
                "{} files cannot be streamed",
                extension.unwrap_or_default()
            )));
        }
        if extension.is_some_and(|ext| ext.eq_ignore_ascii_case("wv")) {
            return Ok(Decoder::WavPack(Box::new(WavPackSource::open_stream(
                stream,
            )?)));
        }
        let shared = std::sync::Arc::new(std::sync::Mutex::new(stream));
        Ok(Decoder::Symphonia(Box::new(SymphoniaDecoder::from_source(
            Box::new(Handle::new(std::sync::Arc::clone(&shared))),
            extension,
            Origin::Shared(shared),
        )?)))
    }
}

impl Decoder {
    pub fn codec(&self) -> Codec {
        match self {
            Decoder::Symphonia(d) => codec_kind(d.codec_params.codec),
            Decoder::Ape(_) => Codec::Ape,
            Decoder::Dsd(_) => Codec::Dsd,
            Decoder::WavPack(d) if d.is_dsd() => Codec::Dsd,
            Decoder::WavPack(_) => Codec::WavPack,
        }
    }
}

fn codec_kind(codec: AudioCodecId) -> Codec {
    match codec {
        CODEC_ID_MP3 => Codec::Mp3,
        CODEC_ID_AAC => Codec::Aac,
        CODEC_ID_ALAC => Codec::Alac,
        CODEC_ID_FLAC => Codec::Flac,
        CODEC_ID_VORBIS => Codec::Vorbis,
        CODEC_ID_OPUS => Codec::Opus,
        CODEC_ID_PCM_S16LE | CODEC_ID_PCM_S24LE | CODEC_ID_PCM_S32LE | CODEC_ID_PCM_F32LE
        | CODEC_ID_PCM_S16BE | CODEC_ID_PCM_S24BE => Codec::Pcm,
        _ => Codec::Other,
    }
}

impl AudioSource for Decoder {
    fn params(&self) -> StreamParams {
        match self {
            Decoder::Symphonia(d) => d.params(),
            Decoder::Ape(d) => d.params(),
            Decoder::Dsd(d) => d.params(),
            Decoder::WavPack(d) => d.params(),
        }
    }

    fn next_buffer(&mut self) -> Result<Option<AudioBatch>, AudioError> {
        match self {
            Decoder::Symphonia(d) => d.next_buffer(),
            Decoder::Ape(d) => d.next_buffer(),
            Decoder::Dsd(d) => d.next_buffer(),
            Decoder::WavPack(d) => d.next_buffer(),
        }
    }

    fn seek(&mut self, position: f32) -> Result<Duration, AudioError> {
        match self {
            Decoder::Symphonia(d) => d.seek(position),
            Decoder::Ape(d) => d.seek(position),
            Decoder::Dsd(d) => d.seek(position),
            Decoder::WavPack(d) => d.seek(position),
        }
    }

    fn duration(&self) -> Option<Duration> {
        match self {
            Decoder::Symphonia(d) => d.duration(),
            Decoder::Ape(d) => d.duration(),
            Decoder::Dsd(d) => d.duration(),
            Decoder::WavPack(d) => d.duration(),
        }
    }

    fn exact_frames(&self) -> Option<u64> {
        match self {
            Decoder::Symphonia(d) => d.exact_frames(),
            Decoder::Ape(_) | Decoder::Dsd(_) | Decoder::WavPack(_) => None,
        }
    }

    fn seek_frame(&mut self, frame: u64) -> Result<u64, AudioError> {
        match self {
            Decoder::Symphonia(d) => d.seek_frame(frame),
            Decoder::Ape(d) => d.seek_frame(frame),
            Decoder::Dsd(d) => d.seek_frame(frame),
            Decoder::WavPack(d) => d.seek_frame(frame),
        }
    }

    fn seek_near(&mut self, fraction: f64, span: u64) -> Result<Option<u64>, AudioError> {
        match self {
            Decoder::Symphonia(d) => d.seek_near(fraction, span),
            Decoder::Ape(_) | Decoder::Dsd(_) | Decoder::WavPack(_) => Ok(None),
        }
    }

    fn replay_gain(&self) -> Option<ReplayGain> {
        match self {
            Decoder::Symphonia(d) => d.replay_gain,
            Decoder::Ape(_) | Decoder::Dsd(_) | Decoder::WavPack(_) => None,
        }
    }
}

// ============================================================================
// map_audio_buffer_ref — Symphonia planar → interleaved
// ============================================================================

fn map_audio_buffer_ref(decoded: GenericAudioBufferRef<'_>) -> AudioSamples {
    let frames = decoded.frames();
    let channels = decoded.spec().channels().count();
    let total_samples = frames * channels;

    match decoded {
        GenericAudioBufferRef::S16(buf) => {
            let mut interleaved = Vec::with_capacity(total_samples);
            interleaved.extend(buf.iter_interleaved());
            AudioSamples::S16(interleaved)
        }
        GenericAudioBufferRef::S24(buf) => {
            let mut interleaved: Vec<I24> = Vec::with_capacity(total_samples);
            interleaved.extend(buf.iter_interleaved().map(|s| I24::new(s.inner())));
            AudioSamples::S24(interleaved)
        }
        GenericAudioBufferRef::S32(buf) => {
            let mut interleaved = Vec::with_capacity(total_samples);
            interleaved.extend(buf.iter_interleaved());
            AudioSamples::S32(interleaved)
        }
        GenericAudioBufferRef::F32(buf) => {
            let mut interleaved = Vec::with_capacity(total_samples);
            interleaved.extend(buf.iter_interleaved());
            AudioSamples::F32(interleaved)
        }
        _ => {
            let mut interleaved: Vec<f32> = Vec::with_capacity(total_samples);
            decoded.copy_to_vec_interleaved(&mut interleaved);
            AudioSamples::F32(interleaved)
        }
    }
}

// ============================================================================
// Тесты
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use std::io::SeekFrom;
    use std::path::PathBuf;

    fn fixture_path(filename: &str) -> PathBuf {
        let mut path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("..");
        path.push("..");
        path.push("fixtures");
        for part in filename.split('/') {
            path.push(part);
        }
        path
    }

    #[test]
    fn test_vorbis_can_yield_an_empty_batch() {
        let mut decoder = Decoder::open(&fixture_path("tagged_ogg.ogg")).unwrap();
        let first = decoder.next_buffer().unwrap().unwrap();
        assert!(first.data.is_empty());
        let second = decoder.next_buffer().unwrap().unwrap();
        assert!(!second.data.is_empty());
    }

    #[rstest]
    #[case::sine_440_16_44_mono("sine_440_16_44_mono.wav", 44100, 16, ChannelCount::Mono)]
    #[case::sine_440_16_48_mono("sine_440_16_48_mono.wav", 48000, 16, ChannelCount::Mono)]
    #[case::sine_440_16_96_mono("sine_440_16_96_mono.wav", 96000, 16, ChannelCount::Mono)]
    #[case::sine_440_24_44_mono("sine_440_24_44_mono.wav", 44100, 24, ChannelCount::Mono)]
    #[case::sine_440_32_44_mono("sine_440_32_44_mono.wav", 44100, 32, ChannelCount::Mono)]
    #[case::sine_440_16_44_stereo("sine_440_16_44_stereo.wav", 44100, 16, ChannelCount::Stereo)]
    #[case::silence("silence_16_44_mono.wav", 44100, 16, ChannelCount::Mono)]
    #[case::original_1khz("1khz_16_44_1.wav", 44100, 16, ChannelCount::Mono)]
    #[case::aiff("tagged_aiff.aiff", 44100, 16, ChannelCount::Mono)]
    #[case::alac_24_m4a("sine_440_24_44_mono.m4a", 44100, 24, ChannelCount::Mono)]
    #[case::alac_24_caf("sine_440_24_44_mono.caf", 44100, 24, ChannelCount::Mono)]
    #[case::alac_16_m4a("long_44_stereo.m4a", 44100, 16, ChannelCount::Stereo)]
    fn test_decoder_params(
        #[case] filename: &str,
        #[case] sample_rate: u32,
        #[case] bit_depth: u8,
        #[case] channels: ChannelCount,
    ) {
        let path = fixture_path(filename);
        let decoder =
            Decoder::open(&path).unwrap_or_else(|_| panic!("Failed to open {}", filename));

        let params = decoder.params();
        assert_eq!(
            params.sample_rate, sample_rate,
            "Sample rate mismatch for {}",
            filename
        );
        assert_eq!(
            params.bit_depth, bit_depth,
            "Bit depth mismatch for {}",
            filename
        );
        assert_eq!(
            params.channels, channels,
            "Channels mismatch for {}",
            filename
        );
    }

    #[rstest]
    #[case::sine_440_16_44_mono("sine_440_16_44_mono.wav")]
    #[case::sine_440_16_48_mono("sine_440_16_48_mono.wav")]
    #[case::sine_440_16_96_mono("sine_440_16_96_mono.wav")]
    #[case::sine_440_24_44_mono("sine_440_24_44_mono.wav")]
    #[case::sine_440_32_44_mono("sine_440_32_44_mono.wav")]
    #[case::sine_440_16_44_stereo("sine_440_16_44_stereo.wav")]
    #[case::silence("silence_16_44_mono.wav")]
    #[case::original_1khz("1khz_16_44_1.wav")]
    #[case::aiff("tagged_aiff.aiff")]
    fn test_decode_buffer_not_empty(#[case] filename: &str) {
        let path = fixture_path(filename);
        let mut decoder =
            Decoder::open(&path).unwrap_or_else(|_| panic!("Failed to open {}", filename));

        let buffer = decoder
            .next_buffer()
            .unwrap_or_else(|_| panic!("Failed to decode {}", filename));
        assert!(
            buffer.is_some(),
            "Buffer should not be None for {}",
            filename
        );

        let audio_batch = buffer.unwrap();
        let samples = audio_batch.data;
        assert!(
            !samples.is_empty(),
            "Samples should not be empty for {}",
            filename
        );
    }

    #[rstest]
    #[case::vorbis_comment("replaygain.flac", Some(ReplayGain { gain_db: -6.5, peak: Some(0.5) }))]
    #[case::id3_txxx("replaygain.mp3", Some(ReplayGain { gain_db: 2.25, peak: Some(0.25) }))]
    #[case::untagged("tagged_basic.flac", None)]
    fn replay_gain_comes_from_the_file_tags(
        #[case] filename: &str,
        #[case] expected: Option<ReplayGain>,
    ) {
        let decoder = Decoder::open(&fixture_path(filename)).unwrap();
        assert_eq!(decoder.replay_gain(), expected);
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn opus_r128_is_relative_to_minus_23_lufs() {
        let decoder = Decoder::open(&fixture_path("r128.opus")).unwrap();
        assert_eq!(
            decoder.replay_gain(),
            Some(ReplayGain {
                gain_db: -5.0,
                peak: None
            })
        );
    }

    #[rstest]
    #[case::plain("-6.5", Some(-6.5))]
    #[case::unit("+2.25 dB", Some(2.25))]
    #[case::lowercase_unit_without_space("-1.0db", Some(-1.0))]
    #[case::garbage("loud", None)]
    #[case::non_ascii_tail("1 дБ", None)]
    fn gain_tags_parse_with_or_without_the_unit(
        #[case] value: &str,
        #[case] expected: Option<f32>,
    ) {
        assert_eq!(parse_gain_db(value), expected);
    }

    #[rstest]
    #[case::sine_440_16_44_mono("sine_440_16_44_mono.wav")]
    #[case::sine_440_16_48_mono("sine_440_16_48_mono.wav")]
    #[case::sine_440_16_96_mono("sine_440_16_96_mono.wav")]
    #[case::sine_440_24_44_mono("sine_440_24_44_mono.wav")]
    #[case::sine_440_32_44_mono("sine_440_32_44_mono.wav")]
    #[case::sine_440_16_44_stereo("sine_440_16_44_stereo.wav")]
    #[case::silence("silence_16_44_mono.wav")]
    #[case::original_1khz("1khz_16_44_1.wav")]
    fn test_samples_in_valid_range(#[case] filename: &str) {
        let path = fixture_path(filename);
        let mut decoder =
            Decoder::open(&path).unwrap_or_else(|_| panic!("Failed to open {}", filename));

        let buffer = decoder
            .next_buffer()
            .unwrap_or_else(|_| panic!("Failed to decode {}", filename));
        let audio_batch = buffer.unwrap();

        if let AudioSamples::F32(samples) = audio_batch.data {
            for (i, &sample) in samples.iter().enumerate() {
                assert!(
                    (-1.0..=1.0).contains(&sample),
                    "Sample {} out of range [-1.0, 1.0]: {} in {}",
                    i,
                    sample,
                    filename
                );
            }
        }
    }

    #[test]
    fn test_silence_samples_are_zero() {
        let path = fixture_path("silence_16_44_mono.wav");
        let mut decoder = Decoder::open(&path).expect("Failed to open silence file");

        let buffer = decoder.next_buffer().expect("Failed to decode silence");
        let audio_batch = buffer.unwrap();

        match audio_batch.data {
            AudioSamples::S16(samples) => {
                for sample in samples.iter() {
                    assert_eq!(*sample, 0, "Silence sample should be 0");
                }
            }
            _ => panic!("Expected S16 format for silence file"),
        }
    }

    #[rstest]
    #[case::sine_440_16_44_mono("sine_440_16_44_mono.wav")]
    #[case::sine_440_16_48_mono("sine_440_16_48_mono.wav")]
    #[case::sine_440_16_96_mono("sine_440_16_96_mono.wav")]
    #[case::sine_440_24_44_mono("sine_440_24_44_mono.wav")]
    #[case::sine_440_32_44_mono("sine_440_32_44_mono.wav")]
    #[case::sine_440_16_44_stereo("sine_440_16_44_stereo.wav")]
    #[case::silence("silence_16_44_mono.wav")]
    #[case::original_1khz("1khz_16_44_1.wav")]
    fn test_seek_to_beginning(#[case] filename: &str) {
        let path = fixture_path(filename);
        let mut decoder =
            Decoder::open(&path).unwrap_or_else(|_| panic!("Failed to open {}", filename));

        let result = decoder
            .seek(0.0)
            .unwrap_or_else(|_| panic!("Failed to seek in {}", filename));
        assert_eq!(result, Duration::ZERO, "Seek to zero should return zero");

        let buffer = decoder
            .next_buffer()
            .unwrap_or_else(|_| panic!("Failed to decode after seek in {}", filename));
        assert!(
            buffer.is_some(),
            "Buffer should exist after seek in {}",
            filename
        );
    }

    #[rstest]
    #[case::sine_440_16_44_mono("sine_440_16_44_mono.wav")]
    #[case::sine_440_16_48_mono("sine_440_16_48_mono.wav")]
    #[case::original_1khz("1khz_16_44_1.wav")]
    fn test_multiple_buffers(#[case] filename: &str) {
        let path = fixture_path(filename);
        let mut decoder =
            Decoder::open(&path).unwrap_or_else(|_| panic!("Failed to open {}", filename));

        let mut buffer_count = 0;
        while let Ok(Some(_buffer)) = decoder.next_buffer() {
            buffer_count += 1;
            if buffer_count >= 10 {
                break;
            }
        }

        assert!(
            buffer_count >= 1,
            "Should read at least 1 buffer, got {}",
            buffer_count
        );
    }

    #[rstest]
    #[case::original_1khz("1khz_16_44_1.wav", 2.0)]
    #[case::sine_440_16_44_mono("sine_440_16_44_mono.wav", 0.5)]
    #[case::sine_440_16_44_mono("sine_440_16_44_mono.wav", 0.5)]
    #[case::sine_440_16_48_mono("sine_440_16_48_mono.wav", 0.5)]
    #[case::sine_440_16_96_mono("sine_440_16_96_mono.wav", 0.5)]
    fn test_duration_exact(#[case] filename: &str, #[case] expected_secs: f64) {
        let path = fixture_path(filename);
        let decoder =
            Decoder::open(&path).unwrap_or_else(|_| panic!("Failed to open {}", filename));

        let duration = decoder
            .duration()
            .unwrap_or_else(|| panic!("Duration should exist for {}", filename));

        let actual_secs = duration.as_secs_f64();
        assert!(
            (actual_secs - expected_secs).abs() < 0.01,
            "Duration mismatch for {}: expected {}s, got {:?}",
            filename,
            expected_secs,
            duration
        );
    }

    fn drain_f32(decoder: &mut Decoder) -> Vec<f32> {
        let mut out = Vec::new();
        while let Some(batch) = decoder.next_buffer().unwrap() {
            match batch.data {
                AudioSamples::F32(samples) => out.extend(samples),
                _ => panic!("expected F32 from opus"),
            }
        }
        out
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn opus_decodes_to_48k_stereo_float() {
        let mut decoder = Decoder::open(&fixture_path("tagged_opus.opus")).unwrap();
        let params = decoder.params();
        assert_eq!(params.sample_rate, 48_000);
        assert_eq!(params.channels, ChannelCount::Stereo);

        let samples = drain_f32(&mut decoder);
        let frames = samples.len() / 2;
        assert!(
            (frames as i64 - 96_000).abs() < 2_000,
            "expected about two seconds, got {frames} frames"
        );
        let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.05 && peak < 0.2, "peak {peak}");
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn opus_reports_its_duration() {
        let decoder = Decoder::open(&fixture_path("tagged_opus.opus")).unwrap();
        let secs = decoder.duration().unwrap().as_secs_f64();
        assert!((secs - 2.0).abs() < 0.05, "duration {secs}");
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn opus_seeks_and_keeps_decoding() {
        let mut decoder = Decoder::open(&fixture_path("tagged_opus.opus")).unwrap();
        let position = decoder.seek(0.5).unwrap().as_secs_f64();
        assert!((position - 1.0).abs() < 0.1, "landed at {position}");

        let samples = drain_f32(&mut decoder);
        let remaining = samples.len() as f64 / 2.0 / 48_000.0;
        assert!(
            (remaining - (2.0 - position)).abs() < 0.1,
            "remaining {remaining} after landing at {position}"
        );
        let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.05, "silent after seek");
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn opus_replays_identically_when_its_timeline_starts_late() {
        let mut decoder = Decoder::open(&fixture_path("late_start_opus.opus")).unwrap();
        let first = drain_f32(&mut decoder);

        let position = decoder.seek(0.0).unwrap().as_secs_f64();
        assert!(position < 0.05, "landed at {position}");
        assert_eq!(drain_f32(&mut decoder), first);
    }

    fn frame_error(a: &[f32], b: &[f32]) -> f64 {
        let diff: f64 = a.iter().zip(b).map(|(x, y)| f64::from(x - y).powi(2)).sum();
        let power: f64 = b.iter().map(|y| f64::from(*y).powi(2)).sum();
        (diff / power.max(1e-12)).sqrt()
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn opus_seek_matches_a_straight_decode() {
        let name = "late_start_opus.opus";
        let mut straight = Decoder::open(&fixture_path(name)).unwrap();
        let reference = drain_f32(&mut straight);

        for fraction in [0.2f32, 0.5, 0.8] {
            let mut decoder = Decoder::open(&fixture_path(name)).unwrap();
            let landed = decoder.seek(fraction).unwrap().as_secs_f64();
            let samples = drain_f32(&mut decoder);

            let expected = (landed * 48_000.0) as i64 - 936;
            let window = 960 * 2;
            let best = (expected - 40..expected + 40)
                .filter(|start| *start >= 0)
                .map(|start| {
                    let start = start as usize * 2;
                    (
                        frame_error(&samples[..window], &reference[start..start + window]),
                        start,
                    )
                })
                .fold(
                    (f64::MAX, 0),
                    |best, cur| if cur.0 < best.0 { cur } else { best },
                );
            assert!(
                best.0 < 0.01,
                "seek to {fraction} deviates by {:.2}% from a straight decode",
                best.0 * 100.0
            );
        }
    }

    fn opus_with_header_gain(raw: i16) -> Vec<u8> {
        fn ogg_crc(data: &[u8]) -> u32 {
            let mut crc = 0u32;
            for byte in data {
                crc ^= u32::from(*byte) << 24;
                for _ in 0..8 {
                    crc = if crc & 0x8000_0000 != 0 {
                        (crc << 1) ^ 0x04C1_1DB7
                    } else {
                        crc << 1
                    };
                }
            }
            crc
        }

        let mut bytes = std::fs::read(fixture_path("tagged_opus.opus")).unwrap();
        assert_eq!(&bytes[..4], b"OggS");
        let segments = bytes[26] as usize;
        let page_len = 27
            + segments
            + bytes[27..27 + segments]
                .iter()
                .map(|s| *s as usize)
                .sum::<usize>();
        let head = bytes[..page_len]
            .windows(8)
            .position(|w| w == b"OpusHead")
            .unwrap();
        bytes[head + 16..head + 18].copy_from_slice(&raw.to_le_bytes());
        bytes[22..26].copy_from_slice(&[0; 4]);
        let crc = ogg_crc(&bytes[..page_len]);
        bytes[22..26].copy_from_slice(&crc.to_le_bytes());
        bytes
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn opus_applies_the_header_output_gain() {
        let mut plain = Decoder::open(&fixture_path("tagged_opus.opus")).unwrap();
        let plain_peak = drain_f32(&mut plain)
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));

        let quieter = opus_with_header_gain(-1541);
        let stream = Box::new(MemoryStream(std::io::Cursor::new(quieter)));
        let mut decoder = Decoder::open_stream(stream, Some("opus")).unwrap();
        let peak = drain_f32(&mut decoder)
            .iter()
            .fold(0.0f32, |m, s| m.max(s.abs()));

        let ratio = peak / plain_peak;
        assert!((ratio - 0.5).abs() < 0.01, "gain ratio {ratio}");
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn opus_decodes_from_a_stream() {
        let mut from_file = Decoder::open(&fixture_path("tagged_opus.opus")).unwrap();
        let mut from_stream =
            Decoder::open_stream(memory_stream("tagged_opus.opus"), Some("opus")).unwrap();
        assert_eq!(from_stream.params(), from_file.params());
        assert_eq!(drain_f32(&mut from_stream), drain_f32(&mut from_file));
    }

    struct MemoryStream(std::io::Cursor<Vec<u8>>);

    impl Read for MemoryStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl Seek for MemoryStream {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(pos)
        }
    }

    impl MediaStream for MemoryStream {
        fn byte_len(&self) -> Option<u64> {
            Some(self.0.get_ref().len() as u64)
        }
    }

    fn memory_stream(filename: &str) -> Box<dyn MediaStream> {
        Box::new(MemoryStream(std::io::Cursor::new(
            std::fs::read(fixture_path(filename)).unwrap(),
        )))
    }

    fn open_either(filename: &str, streamed: bool) -> Decoder {
        match streamed {
            true => Decoder::open_stream(memory_stream(filename), Some("flac")).unwrap(),
            false => Decoder::open(&fixture_path(filename)).unwrap(),
        }
    }

    fn next_samples(decoder: &mut Decoder, buffers: usize) -> Vec<String> {
        (0..buffers)
            .map_while(|_| decoder.next_buffer().unwrap())
            .map(|batch| format!("{:?}", batch.data))
            .collect()
    }

    #[rstest]
    #[case::from_a_file(false)]
    #[case::from_a_stream(true)]
    fn seek_near_lands_on_a_frame_and_decodes_like_an_exact_seek(#[case] streamed: bool) {
        for fraction in [0.0, 0.1, 0.5, 0.93, 1.0] {
            let mut near = open_either("long_44_stereo.flac", streamed);
            let total = near.exact_frames().unwrap();
            let landed = near.seek_near(fraction, 100_000).unwrap().unwrap();
            let aimed = fraction * total as f64;
            assert!(
                (landed as f64 - aimed).abs() < 0.05 * total as f64,
                "{fraction}: landed on {landed} of {total}"
            );
            let mut exact = open_either("long_44_stereo.flac", streamed);
            assert_eq!(exact.seek_frame(landed).unwrap(), landed);
            let got = next_samples(&mut near, 6);
            assert!(!got.is_empty());
            assert_eq!(got, next_samples(&mut exact, 6), "{fraction}");
        }
    }

    #[rstest]
    #[case::wav("long_22_mono.wav")]
    #[case::alac("long_44_stereo.m4a")]
    #[case::flac_cut_from_another("long_44_cut.flac")]
    fn seek_near_is_only_for_flac_that_starts_at_frame_zero(#[case] filename: &str) {
        let mut decoder = Decoder::open(&fixture_path(filename)).unwrap();
        assert_eq!(decoder.seek_near(0.5, 100_000).unwrap(), None);
    }

    #[test]
    fn seek_near_skips_an_id3_tag_in_front_of_the_flac() {
        let mut bytes = b"ID3\x04\x00\x00\x00\x00\x01\x05".to_vec();
        bytes.extend(std::iter::repeat_n(0u8, 133));
        bytes.extend(std::fs::read(fixture_path("long_44_stereo.flac")).unwrap());
        let tagged = || -> Box<dyn MediaStream> {
            Box::new(MemoryStream(std::io::Cursor::new(bytes.clone())))
        };
        let mut near = Decoder::open_stream(tagged(), Some("flac")).unwrap();
        let landed = near.seek_near(0.5, 100_000).unwrap().unwrap();
        let mut exact = Decoder::open_stream(tagged(), Some("flac")).unwrap();
        assert_eq!(exact.seek_frame(landed).unwrap(), landed);
        assert_eq!(next_samples(&mut near, 4), next_samples(&mut exact, 4));
    }

    struct Unsized(std::io::Cursor<Vec<u8>>);

    impl Read for Unsized {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf)
        }
    }

    impl Seek for Unsized {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(pos)
        }
    }

    impl MediaStream for Unsized {
        fn byte_len(&self) -> Option<u64> {
            None
        }
    }

    #[test]
    fn a_stream_of_unknown_length_still_seeks_from_its_end() {
        let bytes = std::fs::read(fixture_path("long_44_stereo.m4a")).unwrap();
        let stream = Box::new(Unsized(std::io::Cursor::new(bytes)));
        let mut decoder = Decoder::open_stream(stream, Some("m4a")).unwrap();
        assert!(decoder.next_buffer().unwrap().is_some());
    }

    #[test]
    fn an_exact_seek_after_seek_near_sees_the_whole_file_again() {
        let mut spliced = open_either("long_44_stereo.flac", true);
        spliced.seek_near(0.8, 100_000).unwrap().unwrap();
        assert_eq!(spliced.seek_frame(0).unwrap(), 0);
        let mut fresh = open_either("long_44_stereo.flac", true);
        assert_eq!(next_samples(&mut spliced, 4), next_samples(&mut fresh, 4));
    }

    #[test]
    fn a_stream_decodes_like_the_file_it_came_from() {
        let name = "sine_440_16_44_stereo.wav";
        let mut from_file = Decoder::open(&fixture_path(name)).unwrap();
        let mut from_stream = Decoder::open_stream(memory_stream(name), Some("wav")).unwrap();
        assert_eq!(from_stream.params(), from_file.params());
        assert_eq!(from_stream.duration(), from_file.duration());
        from_file.seek(0.5).unwrap();
        from_stream.seek(0.5).unwrap();
        let a = from_file.next_buffer().unwrap().unwrap();
        let b = from_stream.next_buffer().unwrap().unwrap();
        match (a.data, b.data) {
            (AudioSamples::S16(a), AudioSamples::S16(b)) => assert_eq!(a, b),
            _ => panic!("expected S16 from both"),
        }

        let unhinted = Decoder::open_stream(memory_stream(name), None).unwrap();
        assert_eq!(unhinted.params(), from_file.params());
    }

    fn drain_pcm(decoder: &mut Decoder, at_least: usize) -> Vec<f32> {
        let mut out = Vec::new();
        while out.len() < at_least {
            match decoder.next_buffer().unwrap() {
                Some(batch) => out.extend(batch.data.to_f32()),
                None => break,
            }
        }
        out
    }

    fn wavpack_from(bytes: Vec<u8>) -> Decoder {
        Decoder::open_stream(
            Box::new(MemoryStream(std::io::Cursor::new(bytes))),
            Some("wv"),
        )
        .unwrap()
    }

    #[rstest]
    #[cfg_attr(miri, ignore)]
    #[case::from_a_file(false)]
    #[case::from_a_stream(true)]
    fn wavpack_decodes_and_seeks_like_the_flac_of_the_same_signal(#[case] streamed: bool) {
        let mut flac = Decoder::open(&fixture_path("long_44_stereo.flac")).unwrap();
        let mut wavpack = match streamed {
            true => Decoder::open_stream(memory_stream("long_44_stereo.wv"), Some("wv")).unwrap(),
            false => Decoder::open(&fixture_path("long_44_stereo.wv")).unwrap(),
        };
        assert_eq!(wavpack.codec(), Codec::WavPack);
        assert_eq!(wavpack.params(), flac.params());
        assert_eq!(wavpack.duration(), flac.duration());

        let expected = drain_pcm(&mut flac, usize::MAX);
        assert!(drain_pcm(&mut wavpack, usize::MAX) == expected);
        assert!(wavpack.next_buffer().unwrap().is_none());

        let frames = expected.len() / 2;
        for position in [0.5f32, 0.013, 0.9999, 0.25, 0.0, 0.7501] {
            let landed = wavpack.seek(position).unwrap();
            let frame = (landed.as_secs_f64() * 44_100.0).round() as usize;
            assert_eq!(frame, (frames as f64 * f64::from(position)) as usize);
            let got = drain_pcm(&mut wavpack, 20_000);
            assert!(
                got == expected[frame * 2..frame * 2 + got.len()],
                "after a seek to {position}"
            );
        }
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn wavpack_skips_what_is_not_a_block() {
        let clean = std::fs::read(fixture_path("long_44_stereo.wv")).unwrap();
        let expected = drain_pcm(&mut wavpack_from(clean.clone()), 400_000);

        let mut padded = b"ID3 not a block, wvpk neither".to_vec();
        padded.extend_from_slice(&clean);
        let mut decoder = wavpack_from(padded);
        assert!(drain_pcm(&mut decoder, 400_000) == expected);
        decoder.seek(0.5).unwrap();
        assert!(decoder.next_buffer().unwrap().is_some());
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_damaged_wavpack_block_is_silence_and_the_rest_plays() {
        let clean = std::fs::read(fixture_path("long_44_stereo.wv")).unwrap();
        let expected = drain_pcm(&mut wavpack_from(clean.clone()), 400_000);
        let first_block = u32::from_le_bytes(clean[4..8].try_into().unwrap()) as usize + 8;
        let frames = u32::from_le_bytes(clean[20..24].try_into().unwrap()) as usize;

        let mut damaged = clean;
        damaged[first_block - 9] ^= 0x10;
        let got = drain_pcm(&mut wavpack_from(damaged), 400_000);
        assert_eq!(got.len(), expected.len());
        assert!(got[..frames * 2].iter().all(|&sample| sample == 0.0));
        assert!(got[frames * 2..] == expected[frames * 2..]);
    }

    const WAVPACK_FIRST: u32 = 0x800;
    const WAVPACK_FINAL: u32 = 0x1000;
    const WAVPACK_MONO: u32 = 0x4;

    fn wavpack_dsd_member(
        index: u32,
        total: u32,
        rate_shift: u8,
        marks: u32,
        frames: u32,
        bytes: &[u8],
    ) -> Vec<u8> {
        let mut payload = vec![rate_shift, 0];
        payload.extend_from_slice(bytes);
        assert!(payload.len().is_multiple_of(2) && payload.len() / 2 < 256);
        let crc = bytes.iter().fold(u32::MAX, |crc, &byte| {
            crc.wrapping_mul(3).wrapping_add(u32::from(byte))
        });
        let flags: u32 = 0x8000_0000 | 9 << 23 | marks;

        let mut block = b"wvpk".to_vec();
        block.extend_from_slice(&(24 + 2 + payload.len() as u32).to_le_bytes());
        block.extend_from_slice(&0x410u16.to_le_bytes());
        block.extend_from_slice(&[0, 0]);
        block.extend_from_slice(&total.to_le_bytes());
        block.extend_from_slice(&index.to_le_bytes());
        block.extend_from_slice(&frames.to_le_bytes());
        block.extend_from_slice(&flags.to_le_bytes());
        block.extend_from_slice(&crc.to_le_bytes());
        block.push(0x0E);
        block.push((payload.len() / 2) as u8);
        block.extend_from_slice(&payload);
        block
    }

    fn wavpack_dsd_block(index: u32, total: u32, rate_shift: u8, frames: &[[u8; 2]]) -> Vec<u8> {
        wavpack_dsd_member(
            index,
            total,
            rate_shift,
            WAVPACK_FIRST | WAVPACK_FINAL,
            frames.len() as u32,
            frames.as_flattened(),
        )
    }

    fn wavpack_dsd(rate_shift: u8, frames: &[[u8; 2]]) -> Vec<u8> {
        frames
            .chunks(96)
            .enumerate()
            .flat_map(|(n, chunk)| {
                wavpack_dsd_block(n as u32 * 96, frames.len() as u32, rate_shift, chunk)
            })
            .collect()
    }

    fn dsd_frames(count: usize) -> Vec<[u8; 2]> {
        let mut state = 0x2545_F491u32;
        (0..count)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                [(state >> 24) as u8, (state >> 16) as u8]
            })
            .collect()
    }

    #[rstest]
    #[case::dsd64(3, 2_822_400)]
    #[case::dsd256(5, 11_289_600)]
    fn wavpack_dsd_goes_through_the_dsd_converter(#[case] rate_shift: u8, #[case] dsd_rate: u32) {
        let frames = dsd_frames(96 * 40);
        let mut decoder = wavpack_from(wavpack_dsd(rate_shift, &frames));
        let params = decoder.params();
        assert_eq!(decoder.codec(), Codec::Dsd);
        assert_eq!(params.dsd_rate, Some(dsd_rate));
        assert_eq!(params.sample_rate, 352_800);
        assert_eq!(params.channels, ChannelCount::Stereo);
        assert_eq!(
            decoder.duration(),
            Some(Duration::from_secs_f64(
                frames.len() as f64 * 8.0 / f64::from(dsd_rate)
            ))
        );

        let planes: Vec<Vec<u8>> = (0..2)
            .map(|channel| frames.iter().map(|frame| frame[channel]).collect())
            .collect();
        let expected = dsd::DsdConverter::new(2, dsd_rate, false).convert(&planes);
        let mut got = Vec::new();
        while let Some(batch) = decoder.next_buffer().unwrap() {
            match batch.data {
                AudioSamples::F32(data) => got.extend(data),
                other => panic!("expected F32, got {other:?}"),
            }
        }
        assert_eq!(got, expected);

        let landed = decoder.seek(0.5).unwrap();
        assert_eq!(
            landed,
            Duration::from_secs_f64(frames.len() as f64 * 4.0 / f64::from(dsd_rate))
        );
        assert!(decoder.next_buffer().unwrap().is_some());
    }

    #[test]
    fn wavpack_channel_sets_are_interleaved_in_file_order() {
        const SET: usize = 96;
        const RATE: u32 = 2_822_400;
        let pairs = dsd_frames(SET * 40);
        let third: Vec<u8> = pairs.iter().map(|pair| pair[0] ^ pair[1]).collect();
        let total = pairs.len() as u32;
        let file: Vec<u8> = pairs
            .chunks(SET)
            .zip(third.chunks(SET))
            .enumerate()
            .flat_map(|(n, (pair, mono))| {
                let index = (n * SET) as u32;
                let frames = SET as u32;
                let mut set =
                    wavpack_dsd_member(index, total, 3, WAVPACK_FIRST, frames, pair.as_flattened());
                set.extend(wavpack_dsd_member(
                    index,
                    total,
                    3,
                    WAVPACK_FINAL | WAVPACK_MONO,
                    frames,
                    mono,
                ));
                set
            })
            .collect();

        let mut decoder = wavpack_from(file);
        assert_eq!(decoder.params().channels, ChannelCount::Multi(3));
        let planes = vec![
            pairs.iter().map(|pair| pair[0]).collect::<Vec<u8>>(),
            pairs.iter().map(|pair| pair[1]).collect(),
            third,
        ];
        let expected = dsd::DsdConverter::new(3, RATE, false).convert(&planes);
        assert_eq!(drain_pcm(&mut decoder, usize::MAX), expected);

        let landed = decoder.seek(0.4).unwrap();
        let frame = SET * 16;
        assert_eq!(
            landed,
            Duration::from_secs_f64(frame as f64 * 8.0 / f64::from(RATE))
        );
        let settled = 32;
        let got = drain_pcm(&mut decoder, usize::MAX);
        assert_eq!(got.len(), expected.len() - frame * 3);
        assert_eq!(got[settled * 3..], expected[(frame + settled) * 3..]);
    }

    struct FlakyStream {
        inner: std::io::Cursor<Vec<u8>>,
        broken: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl Read for FlakyStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.broken.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(std::io::Error::other("the connection dropped"));
            }
            self.inner.read(buf)
        }
    }

    impl Seek for FlakyStream {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    impl MediaStream for FlakyStream {
        fn byte_len(&self) -> Option<u64> {
            Some(self.inner.get_ref().len() as u64)
        }
    }

    #[test]
    #[cfg_attr(miri, ignore)]
    fn a_failed_wavpack_seek_keeps_playing_where_it_was() {
        let bytes = std::fs::read(fixture_path("long_44_stereo.wv")).unwrap();
        let broken = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stream = FlakyStream {
            inner: std::io::Cursor::new(bytes.clone()),
            broken: std::sync::Arc::clone(&broken),
        };
        let mut decoder = Decoder::open_stream(Box::new(stream), Some("wv")).unwrap();
        let mut played = drain_pcm(&mut decoder, 100_000);

        broken.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(decoder.seek(0.5).is_err());
        broken.store(false, std::sync::atomic::Ordering::Relaxed);
        played.extend(drain_pcm(&mut decoder, 200_000));

        let straight = drain_pcm(&mut wavpack_from(bytes.clone()), played.len());
        assert!(played == straight[..played.len()]);

        let landed = decoder.seek(0.5).unwrap();
        let frame = (landed.as_secs_f64() * 44_100.0).round() as usize;
        let all = drain_pcm(&mut wavpack_from(bytes), usize::MAX);
        let got = drain_pcm(&mut decoder, 20_000);
        assert!(got == all[frame * 2..frame * 2 + got.len()]);
    }

    #[test]
    fn formats_pinned_to_files_are_refused_as_streams() {
        assert!(!can_stream("APE"));
        assert!(!can_stream("dsf"));
        assert!(can_stream("flac"));
        assert!(
            Decoder::open_stream(memory_stream("sine_440_16_44_stereo.wav"), Some("dff")).is_err()
        );
    }

    #[test]
    fn test_pcm_to_samples_s16() {
        let pcm = vec![0x00, 0x00, 0xFF, 0x7F, 0x00, 0x80];
        let result = pcm_to_samples(&pcm, 16);
        match result {
            AudioSamples::S16(samples) => {
                assert_eq!(samples.len(), 3);
                assert_eq!(samples[0], 0);
                assert_eq!(samples[1], i16::MAX);
                assert_eq!(samples[2], i16::MIN);
            }
            _ => panic!("Expected S16"),
        }
    }

    #[test]
    fn test_pcm_to_samples_s24() {
        let pcm = vec![0x00, 0x00, 0x00, 0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x80];
        let result = pcm_to_samples(&pcm, 24);
        match result {
            AudioSamples::S24(samples) => {
                assert_eq!(samples.len(), 3);
                assert_eq!(samples[0].into_i32(), 0);
                assert_eq!(samples[1].into_i32(), (1 << 23) - 1);
                assert_eq!(samples[2].into_i32(), -(1 << 23));
            }
            _ => panic!("Expected S24"),
        }
    }

    #[test]
    fn test_pcm_to_samples_s32() {
        let pcm = vec![
            0x00, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x00, 0x80,
        ];
        let result = pcm_to_samples(&pcm, 32);
        match result {
            AudioSamples::S32(samples) => {
                assert_eq!(samples.len(), 3);
                assert_eq!(samples[0], 0);
                assert_eq!(samples[1], i32::MAX);
                assert_eq!(samples[2], i32::MIN);
            }
            _ => panic!("Expected S32"),
        }
    }

    fn write_minimal_dsf(path: &std::path::Path, channels: u32, dsd_rate: u32) {
        const BLOCK_SIZE: u32 = 64;
        let sample_count = (BLOCK_SIZE * 8) as u64;
        let data_size = BLOCK_SIZE as u64 * channels as u64;

        let mut buf = Vec::new();
        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&28u64.to_le_bytes());
        buf.extend_from_slice(&(28 + 52 + 12 + data_size).to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());

        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&52u64.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&dsd_rate.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&sample_count.to_le_bytes());
        buf.extend_from_slice(&BLOCK_SIZE.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());

        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&(12 + data_size).to_le_bytes());
        buf.extend(std::iter::repeat_n(0x69u8, data_size as usize));

        std::fs::write(path, buf).unwrap();
    }

    #[test]
    fn test_dsd_decoder_reports_source_rate_and_target_pcm_rate() {
        let path = std::env::temp_dir().join("pawse_audio_decoder_test.dsf");
        write_minimal_dsf(&path, 2, 2_822_400);

        let mut decoder = Decoder::open(&path).expect("open dsf");
        let params = decoder.params();
        assert_eq!(params.dsd_rate, Some(2_822_400));
        assert_eq!(params.sample_rate, 352_800);
        assert_eq!(params.channels, ChannelCount::Stereo);

        let batch = decoder
            .next_buffer()
            .expect("decode")
            .expect("at least one batch");
        assert!(matches!(batch.data, AudioSamples::F32(_)));

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn test_dsd256_still_targets_dsd64s_native_pcm_rate_through_decoder() {
        let path = std::env::temp_dir().join("pawse_audio_decoder_test_dsd256.dsf");
        write_minimal_dsf(&path, 2, 2_822_400 * 4);

        let decoder = Decoder::open(&path).expect("open dsf");
        let params = decoder.params();
        assert_eq!(params.dsd_rate, Some(11_289_600));
        assert_eq!(
            params.sample_rate, 352_800,
            "DSD256 must reach the Decoder layer at the same fixed rate as DSD64"
        );

        std::fs::remove_file(&path).ok();
    }
}
