mod bits;
mod decorr;
mod dsd;
mod fixup;
mod tables;
mod words;

use bits::Bits;
use decorr::Pass;
use fixup::{FloatFill, FloatInfo, Int32Info};
use words::Words;

pub const HEADER_LEN: usize = 32;

const BYTES_STORED: u32 = 0x3;
const MONO: u32 = 0x4;
const HYBRID: u32 = words::HYBRID;
const JOINT_STEREO: u32 = 0x10;
const FLOAT_DATA: u32 = 0x80;
const INT32_DATA: u32 = 0x100;
const FIRST_BLOCK: u32 = 0x800;
const FINAL_BLOCK: u32 = 0x1000;
const SHIFT_LSB: u32 = 13;
const RATE_LSB: u32 = 23;
const FALSE_STEREO: u32 = 0x4000_0000;
const DSD: u32 = 0x8000_0000;

const ID_ODD_SIZE: u8 = 0x40;
const ID_LARGE: u8 = 0x80;
const ID_OPTIONAL: u8 = 0x20;
const ID_DUMMY: u8 = 0x0;
const ID_DECORR_TERMS: u8 = 0x2;
const ID_DECORR_WEIGHTS: u8 = 0x3;
const ID_DECORR_SAMPLES: u8 = 0x4;
const ID_ENTROPY_VARS: u8 = 0x5;
const ID_HYBRID_PROFILE: u8 = 0x6;
const ID_SHAPING_WEIGHTS: u8 = 0x7;
const ID_FLOAT_INFO: u8 = 0x8;
const ID_INT32_INFO: u8 = 0x9;
const ID_WV_BITSTREAM: u8 = 0xa;
const ID_WVC_BITSTREAM: u8 = 0xb;
const ID_WVX_BITSTREAM: u8 = 0xc;
const ID_WVX_NEW_BITSTREAM: u8 = ID_OPTIONAL | 0xc;
const ID_CHANNEL_INFO: u8 = 0xd;
const ID_DSD_BLOCK: u8 = 0xe;
const ID_SAMPLE_RATE: u8 = ID_OPTIONAL | 0x7;

const DEFAULT_RATE: u32 = 44_100;
const SAMPLE_RATES: [u32; 15] = [
    6000, 8000, 9600, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000,
    192_000,
];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("not a WavPack block")]
    NotABlock,
    #[error("the WavPack block is cut short")]
    Truncated,
    #[error("the WavPack block has no audio")]
    NoAudio,
    #[error("malformed WavPack block: {0}")]
    Malformed(&'static str),
    #[error("unsupported WavPack stream: {0}")]
    Unsupported(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub block_len: usize,
    pub version: u16,
    pub index: u64,
    pub total: Option<u64>,
    pub frames: u32,
    pub flags: u32,
    pub crc: u32,
}

impl Header {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; HEADER_LEN] = bytes.first_chunk()?;
        let valid = &bytes[..4] == b"wvpk"
            && bytes[4] & 1 == 0
            && bytes[6] < 16
            && bytes[7] == 0
            && (bytes[6] != 0 || bytes[5] != 0 || bytes[4] >= 24)
            && bytes[9] == 4
            && (0x02..=0x10).contains(&bytes[8])
            && bytes[22] < 3
            && bytes[23] == 0;
        if !valid {
            return None;
        }
        let word = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let total = word(12);
        let total_upper = u64::from(bytes[11]);
        Some(Self {
            block_len: word(4) as usize + 8,
            version: u16::from_le_bytes([bytes[8], bytes[9]]),
            index: u64::from(word(16)) | (u64::from(bytes[10]) << 32),
            total: (total != u32::MAX)
                .then(|| u64::from(total) + (total_upper << 32) - total_upper),
            frames: word(20),
            flags: word(24),
            crc: word(28),
        })
    }

    pub fn has_audio(&self) -> bool {
        self.frames != 0
    }

    pub fn is_first(&self) -> bool {
        self.flags & FIRST_BLOCK != 0
    }

    pub fn is_final(&self) -> bool {
        self.flags & FINAL_BLOCK != 0
    }

    pub fn is_dsd(&self) -> bool {
        self.flags & DSD != 0
    }

    fn mono_data(&self) -> bool {
        self.flags & (MONO | FALSE_STEREO) != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Int { bytes: u8 },
    Float { unity_exp: u8 },
    Dsd,
}

pub const FLOAT_UNITY_EXP: u8 = 127;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub samples: Vec<i32>,
    pub channels: u8,
    pub sample_rate: u32,
    pub format: Format,
    pub intact: bool,
}

struct Chunks<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for Chunks<'a> {
    type Item = Result<(u8, &'a [u8]), Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let (&[id, words], rest) = self.rest.split_first_chunk::<2>()?;
        let mut len = usize::from(words) << 1;
        let mut rest = rest;
        if id & ID_LARGE != 0 {
            let Some((&[middle, upper], tail)) = rest.split_first_chunk::<2>() else {
                self.rest = &[];
                return Some(Err(Error::Malformed("a chunk size is cut short")));
            };
            len += (usize::from(middle) << 9) + (usize::from(upper) << 17);
            rest = tail;
        }
        let padded = len;
        if id & ID_ODD_SIZE != 0 {
            if len == 0 {
                self.rest = &[];
                return Some(Err(Error::Malformed("an odd chunk of no size")));
            }
            len -= 1;
        }
        if rest.len() < padded {
            self.rest = &[];
            return Some(Err(Error::Malformed("a chunk runs past the block")));
        }
        self.rest = &rest[padded..];
        Some(Ok((id & !(ID_LARGE | ID_ODD_SIZE), &rest[..len])))
    }
}

#[derive(Default)]
struct Parts<'a> {
    passes: Vec<Pass>,
    float: FloatInfo,
    int32: Int32Info,
    audio: Option<&'a [u8]>,
    extra: Option<(u32, &'a [u8], bool)>,
    dsd: Option<&'a [u8]>,
    custom_rate: Option<u32>,
}

pub fn decode(header: &Header, block: &[u8]) -> Result<Block, Error> {
    if !header.has_audio() {
        return Err(Error::NoAudio);
    }
    let body = block
        .get(HEADER_LEN..header.block_len)
        .ok_or(Error::Truncated)?;
    let flags = header.flags;
    if flags & MONO != 0 && flags & FALSE_STEREO != 0 {
        return Err(Error::Malformed("mono and false stereo at once"));
    }
    let mono = header.mono_data();
    let frames = header.frames as usize;
    let channels: u8 = if flags & MONO != 0 { 1 } else { 2 };

    let mut words = Words::new(flags, mono);
    let mut parts = Parts::default();
    for chunk in (Chunks { rest: body }) {
        let (id, data) = chunk?;
        let fine = match id {
            ID_DUMMY | ID_CHANNEL_INFO | ID_SHAPING_WEIGHTS | ID_WVC_BITSTREAM => true,
            ID_DECORR_TERMS => match decorr::read_terms(data, mono) {
                Some(passes) => {
                    parts.passes = passes;
                    true
                }
                None => false,
            },
            ID_DECORR_WEIGHTS => decorr::read_weights(&mut parts.passes, data, mono),
            ID_DECORR_SAMPLES => {
                let skip = match (header.version == 0x402 && flags & HYBRID != 0, mono) {
                    (false, _) => 0,
                    (true, true) => 2,
                    (true, false) => 4,
                };
                decorr::read_samples(&mut parts.passes, data, mono, skip)
            }
            ID_ENTROPY_VARS => words.read_medians(data),
            ID_HYBRID_PROFILE => words.read_hybrid_profile(data),
            ID_FLOAT_INFO => match *data {
                [flags, shift, max_exp, unity_exp] => {
                    parts.float = FloatInfo {
                        flags,
                        shift,
                        max_exp,
                        unity_exp,
                    };
                    true
                }
                _ => false,
            },
            ID_INT32_INFO => match *data {
                [sent_bits, zeros, ones, dups] => {
                    parts.int32 = Int32Info {
                        sent_bits,
                        zeros,
                        ones,
                        dups,
                    };
                    true
                }
                _ => false,
            },
            ID_WV_BITSTREAM => {
                parts.audio = Some(data);
                !data.is_empty() && data.len() % 2 == 0
            }
            ID_WVX_BITSTREAM | ID_WVX_NEW_BITSTREAM => match data.split_first_chunk::<4>() {
                Some((crc, rest)) if !rest.is_empty() && data.len() % 2 == 0 => {
                    parts.extra =
                        Some((u32::from_le_bytes(*crc), rest, id == ID_WVX_NEW_BITSTREAM));
                    true
                }
                _ => false,
            },
            ID_DSD_BLOCK => {
                parts.dsd = Some(data);
                true
            }
            ID_SAMPLE_RATE => {
                if let [low, middle, high, rest @ ..] = data
                    && rest.len() <= 1
                {
                    let (low, middle, high) = (*low, *middle, *high);
                    let top = rest.first().map_or(0, |byte| u32::from(byte & 0x7f));
                    parts.custom_rate =
                        Some(u32::from_le_bytes([low, middle, high, 0]) | top << 24);
                }
                true
            }
            id => id & ID_OPTIONAL != 0,
        };
        if !fine {
            return Err(Error::Malformed("a chunk of the wrong shape"));
        }
    }

    let base_rate = match SAMPLE_RATES.get(((flags >> RATE_LSB) & 0xf) as usize) {
        Some(&rate) => rate,
        None => parts
            .custom_rate
            .filter(|rate| *rate != 0)
            .unwrap_or(DEFAULT_RATE),
    };
    let count = frames * if mono { 1 } else { 2 };
    let muted = |silence: i32, sample_rate: u32, format: Format| Block {
        samples: vec![silence; frames * usize::from(channels)],
        channels,
        sample_rate,
        format,
        intact: false,
    };

    if header.is_dsd() {
        let payload = parts
            .dsd
            .ok_or(Error::Malformed("a DSD block without DSD data"))?;
        let sample_rate = dsd::rate_shift(payload)
            .and_then(|shift| {
                base_rate
                    .checked_shl(shift)
                    .filter(|rate| rate >> shift == base_rate)
            })
            .and_then(|byte_rate| byte_rate.checked_mul(8))
            .ok_or(Error::Malformed("the DSD rate is out of range"))?;
        let Some(decoded) =
            dsd::decode(payload, frames, mono).filter(|decoded| decoded.crc == header.crc)
        else {
            return Ok(muted(dsd::SILENCE, sample_rate, Format::Dsd));
        };
        return Ok(Block {
            samples: spread(decoded.samples, flags),
            channels,
            sample_rate,
            format: Format::Dsd,
            intact: true,
        });
    }

    let format = if flags & FLOAT_DATA != 0 {
        Format::Float {
            unity_exp: parts.float.unity_exp,
        }
    } else {
        Format::Int {
            bytes: (flags & BYTES_STORED) as u8 + 1,
        }
    };
    let audio = parts
        .audio
        .ok_or(Error::Unsupported("a block without its audio stream"))?;
    let lossy = flags & HYBRID != 0;

    let mut bits = Bits::new(audio);
    let mut samples = Vec::with_capacity(frames * usize::from(channels));
    let mut complete = true;
    if mono {
        for _ in 0..count {
            let Some(word) = words.next(&mut bits, 0) else {
                complete = false;
                break;
            };
            samples.push(word);
        }
    } else {
        for _ in 0..frames {
            let (Some(left), Some(right)) = (words.next(&mut bits, 0), words.next(&mut bits, 1))
            else {
                complete = false;
                break;
            };
            samples.push(left);
            samples.push(right);
        }
    }
    if !complete || bits.overrun() {
        return Ok(muted(0, base_rate, format));
    }

    let mut crc = u32::MAX;
    if mono {
        for pass in &mut parts.passes {
            pass.mono(&mut samples);
        }
        for &sample in &samples {
            crc = crc.wrapping_mul(3).wrapping_add(sample as u32);
        }
    } else {
        for pass in &mut parts.passes {
            pass.stereo(&mut samples);
        }
        let joint = flags & JOINT_STEREO != 0;
        for pair in samples.as_chunks_mut::<2>().0 {
            if joint {
                pair[1] = pair[1].wrapping_sub(pair[0] >> 1);
                pair[0] = pair[0].wrapping_add(pair[1]);
            }
            crc = crc
                .wrapping_mul(9)
                .wrapping_add((pair[0] as u32).wrapping_mul(3))
                .wrapping_add(pair[1] as u32);
        }
    }
    if crc != header.crc {
        return Ok(muted(0, base_rate, format));
    }

    let mut shift = (flags >> SHIFT_LSB) & 0x1f;
    let mut extra_intact = true;
    if flags & FLOAT_DATA != 0 {
        match parts.extra {
            Some((expected, data, shaped)) => {
                let mut extra = Bits::new(data);
                let fill = match shaped {
                    true => FloatFill {
                        least_zeros: extra.bits(5),
                        most_ones: extra.bits(5),
                    },
                    false => FloatFill::default(),
                };
                extra_intact = fixup::floats_extended(parts.float, fill, &mut samples, &mut extra)
                    == expected
                    && !extra.overrun();
            }
            None => fixup::floats(parts.float, &mut samples),
        }
    } else {
        if flags & INT32_DATA != 0 {
            let info = parts.int32;
            let redundant = u32::from(info.zeros & 0x1f)
                + u32::from(info.ones & 0x1f)
                + u32::from(info.dups & 0x1f);
            let sent = u32::from(info.sent_bits & 0x1f);
            match parts.extra {
                Some((expected, data, shaped)) => {
                    let mut extra = Bits::new(data);
                    let max_width = if shaped { extra.bits(5) } else { 0 };
                    extra_intact = fixup::int32_extended(info, max_width, &mut samples, &mut extra)
                        == expected
                        && !extra.overrun();
                }
                None if sent == 0 && redundant != 0 => {
                    let lossy_32 = lossy && flags & BYTES_STORED == 3;
                    fixup::int32_redundancy(info, &mut samples, lossy_32, &mut shift);
                }
                None => shift += sent + redundant,
            }
        }
        fixup::shift_and_clamp(&mut samples, shift, lossy.then_some(flags & BYTES_STORED));
    }
    if !extra_intact {
        return Ok(muted(0, base_rate, format));
    }

    Ok(Block {
        samples: spread(samples, flags),
        channels,
        sample_rate: base_rate,
        format,
        intact: true,
    })
}

fn spread(samples: Vec<i32>, flags: u32) -> Vec<i32> {
    if flags & FALSE_STEREO == 0 {
        return samples;
    }
    samples
        .iter()
        .flat_map(|&sample| [sample, sample])
        .collect()
}

#[cfg(test)]
mod tests;
