pub(crate) const SILENCE: i32 = 0x55;

const MAX_HISTORY_BITS: u8 = 5;
const MAX_BYTES_PER_BIN: usize = 1280;
const PRECISION: u32 = 20;
const VALUE_ONE: i32 = 1 << PRECISION;
const TABLE_SHIFT: u32 = 8;
const UP: i32 = 0x0100_00fe;
const DOWN: i32 = 0x0001_0000;
const DECAY: u32 = 8;
const RATE_SLOPE: u8 = 20;

pub(crate) struct Decoded {
    pub samples: Vec<i32>,
    pub crc: u32,
}

pub(crate) fn rate_shift(payload: &[u8]) -> Option<u32> {
    let shift = *payload.first()?;
    (payload.len() >= 2 && shift <= 31).then_some(u32::from(shift))
}

pub(crate) fn decode(payload: &[u8], frames: usize, mono: bool) -> Option<Decoded> {
    let count = if mono { frames } else { frames * 2 };
    let body = payload.get(2..)?;
    let samples = match payload[1] {
        0 => (body.len() == count).then(|| body.iter().map(|&byte| i32::from(byte)).collect())?,
        1 => fast(body, count, mono)?,
        3 => high(body, frames, mono)?,
        _ => return None,
    };
    let crc = samples.iter().fold(u32::MAX, |crc, &byte| {
        crc.wrapping_mul(3).wrapping_add(byte as u32)
    });
    Some(Decoded { samples, crc })
}

struct Coder<'a> {
    input: std::slice::Iter<'a, u8>,
    low: u32,
    high: u32,
    value: u32,
}

impl<'a> Coder<'a> {
    fn new(input: &'a [u8]) -> Option<Self> {
        let (first, rest) = input.split_first_chunk::<4>()?;
        Some(Self {
            input: rest.iter(),
            low: 0,
            high: u32::MAX,
            value: u32::from_be_bytes(*first),
        })
    }

    #[inline]
    fn normalize(&mut self) {
        while (self.low ^ self.high) & 0xff00_0000 == 0 {
            let Some(&byte) = self.input.next() else {
                break;
            };
            self.value = (self.value << 8) | u32::from(byte);
            self.high = (self.high << 8) | 0xff;
            self.low <<= 8;
        }
    }
}

fn fast(body: &[u8], count: usize, mono: bool) -> Option<Vec<i32>> {
    let (&history_bits, rest) = body.split_first()?;
    if history_bits > MAX_HISTORY_BITS {
        return None;
    }
    let bins = 1usize << history_bits;
    let (&max_probability, mut rest) = rest.split_first()?;
    let mut probabilities = vec![[0u8; 256]; bins];
    if max_probability < 0xff {
        let mut out = probabilities.as_flattened_mut().iter_mut();
        let mut complete = false;
        while let Some((&code, tail)) = rest.split_first() {
            if out.len() == 0 {
                complete = true;
                break;
            }
            rest = tail;
            if code > max_probability {
                for slot in out.by_ref().take(usize::from(code - max_probability)) {
                    *slot = 0;
                }
            } else if code != 0 {
                *out.next()? = code;
            } else {
                break;
            }
        }
        if !(complete || out.len() == 0) {
            return None;
        }
        if let Some((&end, tail)) = rest.split_first() {
            if end != 0 {
                return None;
            }
            rest = tail;
        }
    } else {
        let table = bins * 256;
        if rest.len() <= table {
            return None;
        }
        probabilities
            .as_flattened_mut()
            .copy_from_slice(&rest[..table]);
        rest = &rest[table..];
    }

    let mut summed = vec![[0u16; 256]; bins];
    let mut lookup: Vec<u8> = Vec::new();
    let mut starts = vec![0usize; bins];
    for bin in 0..bins {
        let mut sum = 0u32;
        for (total, &probability) in summed[bin].iter_mut().zip(&probabilities[bin]) {
            sum += u32::from(probability);
            *total = sum as u16;
        }
        starts[bin] = lookup.len();
        if lookup.len() + sum as usize > bins * MAX_BYTES_PER_BIN {
            return None;
        }
        for (value, &probability) in probabilities[bin].iter().enumerate() {
            lookup.extend(std::iter::repeat_n(value as u8, usize::from(probability)));
        }
    }

    let mut coder = Coder::new(rest)?;
    let mask = bins - 1;
    let (mut p0, mut p1) = (0usize, 0usize);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let total = u32::from(summed[p0][255]);
        if total == 0 {
            return None;
        }
        let mut scale = coder.high.wrapping_sub(coder.low) / total;
        if scale == 0 {
            if let Some((next, tail)) = coder.input.as_slice().split_first_chunk::<4>() {
                for &byte in next {
                    coder.value = (coder.value << 8) | u32::from(byte);
                }
                coder.input = tail.iter();
            }
            coder.low = 0;
            coder.high = u32::MAX;
            scale = coder.high / total;
            if scale == 0 {
                return None;
            }
        }
        let index = coder.value.wrapping_sub(coder.low) / scale;
        if index >= total {
            return None;
        }
        let code = usize::from(lookup[starts[p0] + index as usize]);
        if code != 0 {
            coder.low = coder
                .low
                .wrapping_add(u32::from(summed[p0][code - 1]).wrapping_mul(scale));
        }
        coder.high = coder
            .low
            .wrapping_add(u32::from(probabilities[p0][code]).wrapping_mul(scale))
            .wrapping_sub(1);
        out.push(code as i32);
        if mono {
            p0 = code & mask;
        } else {
            p0 = p1;
            p1 = code & mask;
        }
        coder.normalize();
    }
    Some(out)
}

fn probability_table(rate: u8) -> [i32; 256] {
    let step = |value: &mut i32| *value += (DOWN - *value) >> DECAY;
    let mut table = [0i32; 256];
    let mut value = 0x0080_8000i32;
    let mut rate = i32::from(rate) << 8;
    for _ in 0..(rate + 128) >> 8 {
        step(&mut value);
    }
    for i in 0..128 {
        table[i] = value;
        table[255 - i] = 0x0100_ffff - value;
        if value > DOWN {
            rate =
                rate.wrapping_add(rate.wrapping_mul(i32::from(RATE_SLOPE)).wrapping_add(128) >> 8);
            for _ in 0..(rate + 64) >> 7 {
                step(&mut value);
            }
        }
    }
    table
}

#[derive(Default, Clone, Copy)]
struct Filter {
    value: i32,
    stages: [i32; 6],
    factor: i32,
    byte: u32,
}

impl Filter {
    fn new(seed: &[u8; 7]) -> Self {
        let mut stages = [0i32; 6];
        for (stage, &byte) in stages.iter_mut().zip(&seed[..5]) {
            *stage = i32::from(byte) << (PRECISION - 8);
        }
        let mut filter = Self {
            value: 0,
            stages,
            factor: i32::from(i16::from_le_bytes([seed[5], seed[6]])),
            byte: 0,
        };
        filter.predict();
        filter
    }

    #[inline]
    fn predict(&mut self) {
        self.value = self.stages[0]
            .wrapping_sub(self.stages[4])
            .wrapping_add(self.stages[5].wrapping_mul(self.factor) >> 2);
    }

    #[inline]
    fn bit(&mut self, coder: &mut Coder, table: &mut [i32; 256]) {
        let slot = &mut table[((self.value >> (PRECISION - 12)) & 0xff) as usize];
        let split = coder.low.wrapping_add(
            (coder.high.wrapping_sub(coder.low) >> TABLE_SHIFT).wrapping_mul((*slot >> 16) as u32),
        );
        let one = if coder.value <= split {
            coder.high = split;
            *slot += (UP - *slot) >> DECAY;
            -1i32
        } else {
            coder.low = split.wrapping_add(1);
            *slot += (DOWN - *slot) >> DECAY;
            0
        };
        coder.normalize();

        let [s1, s2, s3, s4, s5, s6] = &mut self.stages;
        self.value = self.value.wrapping_add(s6.wrapping_mul(8));
        self.byte = (self.byte << 1) | (one & 1) as u32;
        self.factor = self.factor.wrapping_add(
            (((self.value ^ one) >> 31) | 1)
                & ((self.value ^ self.value.wrapping_sub(s6.wrapping_mul(16))) >> 31),
        );
        let level = one & VALUE_ONE;
        *s1 = s1.wrapping_add(level.wrapping_sub(*s1) >> 6);
        *s2 = s2.wrapping_add(level.wrapping_sub(*s2) >> 4);
        *s3 = s3.wrapping_add(s2.wrapping_sub(*s3) >> 4);
        *s4 = s4.wrapping_add(s3.wrapping_sub(*s4) >> 4);
        let step = s4.wrapping_sub(*s5) >> 4;
        *s5 = s5.wrapping_add(step);
        *s6 = s6.wrapping_add(step.wrapping_sub(*s6) >> 3);
        self.predict();
    }

    #[inline]
    fn finish_byte(&mut self) -> i32 {
        self.factor = self
            .factor
            .wrapping_sub(self.factor.wrapping_add(512) >> 10);
        self.predict();
        (self.byte & 0xff) as i32
    }
}

fn high(body: &[u8], frames: usize, mono: bool) -> Option<Vec<i32>> {
    let channels = if mono { 1 } else { 2 };
    if body.len() < if mono { 13 } else { 20 } {
        return None;
    }
    if body[1] != RATE_SLOPE {
        return None;
    }
    let mut table = probability_table(body[0]);
    let (seeds, rest) = body[2..].split_at(7 * channels);
    let mut coder = Coder::new(rest)?;
    let mut out = Vec::with_capacity(frames * channels);
    let (first, second) = seeds.as_chunks::<7>().0.split_first()?;
    let mut left = Filter::new(first);
    match second.first() {
        None => {
            for _ in 0..frames {
                for _ in 0..8 {
                    left.bit(&mut coder, &mut table);
                }
                out.push(left.finish_byte());
            }
        }
        Some(seed) => {
            let mut right = Filter::new(seed);
            for _ in 0..frames {
                for _ in 0..8 {
                    left.bit(&mut coder, &mut table);
                    right.bit(&mut coder, &mut table);
                }
                out.push(left.finish_byte());
                out.push(right.finish_byte());
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_bytes_must_be_as_many_as_the_block_says() {
        let payload = [3u8, 0, 0x55, 0xaa, 0x0f, 0xf0];
        assert_eq!(
            decode(&payload, 2, false).unwrap().samples,
            vec![0x55, 0xaa, 0x0f, 0xf0]
        );
        assert_eq!(decode(&payload, 4, true).unwrap().samples.len(), 4);
        assert!(decode(&payload, 3, true).is_none());
        assert!(decode(&payload, 3, false).is_none());
        assert_eq!(rate_shift(&payload), Some(3));
        assert_eq!(rate_shift(&[32, 0]), None);
        assert_eq!(rate_shift(&[3]), None);
    }

    #[test]
    fn unknown_modes_and_short_headers_are_refused() {
        assert!(decode(&[0, 2, 1, 2], 1, false).is_none());
        assert!(decode(&[0, 3, 0, 20, 0, 0], 1, true).is_none());
        assert!(decode(&[0, 1], 1, true).is_none());
        assert!(decode(&[0, 1, 6, 0], 1, true).is_none());
        let mut wrong_slope = vec![0u8, 3, 0, 19];
        wrong_slope.extend([0u8; 20]);
        assert!(decode(&wrong_slope, 1, true).is_none());
    }

    #[test]
    fn the_probability_table_mirrors_itself() {
        for rate in [0u8, 1, 40, 255] {
            let table = probability_table(rate);
            for i in 0..128 {
                assert_eq!(table[i] + table[255 - i], 0x0100_ffff);
                assert!((1..=255).contains(&(table[i] >> 16)));
            }
        }
    }
}
