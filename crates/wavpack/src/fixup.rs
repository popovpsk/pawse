use crate::bits::Bits;

pub(crate) const FLOAT_SHIFT_ONES: u8 = 0x1;
pub(crate) const FLOAT_SHIFT_SAME: u8 = 0x2;
pub(crate) const FLOAT_SHIFT_SENT: u8 = 0x4;
pub(crate) const FLOAT_ZEROS_SENT: u8 = 0x8;
pub(crate) const FLOAT_NEG_ZEROS: u8 = 0x10;

const MANTISSA: u32 = 0x007f_ffff;
const SIGN: u32 = 0x8000_0000;

#[derive(Default, Clone, Copy)]
pub(crate) struct FloatInfo {
    pub flags: u8,
    pub shift: u8,
    pub max_exp: u8,
    pub unity_exp: u8,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct FloatFill {
    pub least_zeros: u32,
    pub most_ones: u32,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Int32Info {
    pub sent_bits: u8,
    pub zeros: u8,
    pub ones: u8,
    pub dups: u8,
}

fn pack(sign: u32, exponent: i32, mantissa: u32) -> u32 {
    sign | ((exponent as u32 & 0xff) << 23) | (mantissa & MANTISSA)
}

pub(crate) fn floats(info: FloatInfo, samples: &mut [i32]) {
    for sample in samples.iter_mut() {
        let mut exponent = i32::from(info.max_exp);
        let mut value = *sample;
        if value == 0 {
            continue;
        }
        value = ((value as u32) << (info.shift & 0x1f)) as i32;
        let mut sign = 0;
        if value < 0 {
            value = value.wrapping_neg();
            sign = SIGN;
        }
        if value >= 0x0100_0000 {
            while value & 0x0f00_0000 != 0 {
                value >>= 1;
                exponent += 1;
            }
        } else if exponent != 0 {
            let mut shifted = 0u32;
            while value & 0x0080_0000 == 0 {
                exponent -= 1;
                if exponent == 0 {
                    break;
                }
                shifted += 1;
                value = ((value as u32) << 1) as i32;
            }
            shifted &= 0x1f;
            if shifted != 0 && info.flags & FLOAT_SHIFT_ONES != 0 {
                value |= ((1u32 << shifted) - 1) as i32;
            }
        }
        *sample = pack(sign, exponent, value as u32) as i32;
    }
}

pub(crate) fn floats_extended(
    info: FloatInfo,
    fill_shape: FloatFill,
    samples: &mut [i32],
    extra: &mut Bits,
) -> u32 {
    let mut crc = u32::MAX;
    for sample in samples.iter_mut() {
        let mut exponent = i32::from(info.max_exp);
        let mut value = *sample;
        let mut out = 0u32;
        if value == 0 {
            if info.flags & FLOAT_ZEROS_SENT != 0 {
                if extra.bit() {
                    out = extra.bits(23) & MANTISSA;
                    if exponent >= 25 {
                        out |= extra.bits(8) << 23;
                    }
                    if extra.bit() {
                        out |= SIGN;
                    }
                } else if info.flags & FLOAT_NEG_ZEROS != 0 && extra.bit() {
                    out = SIGN;
                }
            }
        } else {
            value = ((value as u32) << (info.shift & 0x1f)) as i32;
            let mut sign = 0;
            if value < 0 {
                value = value.wrapping_neg();
                sign = SIGN;
            }
            if value == 0x0100_0000 {
                let mantissa = if extra.bit() { extra.bits(23) } else { 0 };
                out = pack(sign, 255, mantissa);
            } else {
                let mut shifted = 0u32;
                if exponent != 0 {
                    while value & 0x0080_0000 == 0 {
                        exponent -= 1;
                        if exponent == 0 {
                            break;
                        }
                        shifted += 1;
                        value = ((value as u32) << 1) as i32;
                    }
                }
                shifted &= 0x1f;
                if shifted != 0 {
                    let fill = (1u32 << shifted) - 1;
                    if info.flags & FLOAT_SHIFT_ONES != 0
                        || (info.flags & FLOAT_SHIFT_SAME != 0 && extra.bit())
                    {
                        value |= fill as i32;
                    } else if info.flags & FLOAT_SHIFT_SENT != 0 {
                        let mut zeros = 0;
                        if fill_shape.most_ones != 0 && shifted > fill_shape.most_ones {
                            zeros = shifted - fill_shape.most_ones;
                        }
                        if fill_shape.least_zeros > zeros {
                            zeros = fill_shape.least_zeros.min(shifted);
                        }
                        if shifted > zeros {
                            value |= ((extra.bits(shifted - zeros) << zeros) & fill) as i32;
                        }
                    }
                }
                out = pack(sign, exponent, value as u32);
            }
        }
        crc = crc
            .wrapping_mul(27)
            .wrapping_add((out & MANTISSA).wrapping_mul(9))
            .wrapping_add(((out >> 23) & 0xff).wrapping_mul(3))
            .wrapping_add(out >> 31);
        *sample = out as i32;
    }
    crc
}

#[inline]
fn widen(info: Int32Info, value: i32) -> i32 {
    let zeros = u32::from(info.zeros & 0x1f);
    let ones = u32::from(info.ones & 0x1f);
    let dups = u32::from(info.dups & 0x1f);
    if zeros != 0 {
        ((value as u32) << zeros) as i32
    } else if ones != 0 {
        ((value.wrapping_add(1) as u32) << ones).wrapping_sub(1) as i32
    } else if dups != 0 {
        let low = value & 1;
        ((value.wrapping_add(low) as u32) << dups).wrapping_sub(low as u32) as i32
    } else {
        value
    }
}

pub(crate) fn int32_extended(
    info: Int32Info,
    max_width: u32,
    samples: &mut [i32],
    extra: &mut Bits,
) -> u32 {
    let sent = u32::from(info.sent_bits & 0x1f);
    let mut crc = u32::MAX;
    for sample in samples.iter_mut() {
        let mut bits = *sample as u32;
        if sent != 0 {
            let mut read = sent;
            if max_width != 0 {
                let magnitude = if *sample < 0 { !bits } else { bits };
                let width = 32 - magnitude.leading_zeros() + sent;
                read = sent.saturating_sub(width.saturating_sub(max_width));
            }
            let low = extra.bits(read) & ((1u32 << read) - 1);
            bits = ((bits << read) | low) << (sent - read);
        }
        let value = widen(info, bits as i32);
        let bits = value as u32;
        crc = crc
            .wrapping_mul(9)
            .wrapping_add((bits & 0xffff).wrapping_mul(3))
            .wrapping_add(bits >> 16);
        *sample = value;
    }
    crc
}

pub(crate) fn int32_redundancy(
    mut info: Int32Info,
    samples: &mut [i32],
    lossy_32: bool,
    shift: &mut u32,
) {
    info.zeros &= 0x1f;
    info.ones &= 0x1f;
    info.dups &= 0x1f;
    while lossy_32 && *shift < 8 {
        if info.zeros != 0 {
            info.zeros -= 1;
        } else if info.ones != 0 {
            info.ones -= 1;
        } else if info.dups != 0 {
            info.dups -= 1;
        } else {
            break;
        }
        *shift += 1;
    }
    for sample in samples.iter_mut() {
        *sample = widen(info, *sample);
    }
}

pub(crate) fn shift_and_clamp(samples: &mut [i32], shift: u32, lossy_bytes: Option<u32>) {
    let shift = shift & 0x1f;
    match lossy_bytes {
        Some(bytes) => {
            let (floor, ceiling): (i32, i32) = match bytes {
                0 => (-128, 127),
                1 => (-32768, 32767),
                2 => (-8_388_608, 8_388_607),
                _ => (i32::MIN, i32::MAX),
            };
            let (low, high) = (floor >> shift, ceiling >> shift);
            let (low_out, high_out) = (((low as u32) << shift) as i32, high << shift);
            for sample in samples.iter_mut() {
                *sample = if *sample < low {
                    low_out
                } else if *sample > high {
                    high_out
                } else {
                    ((*sample as u32) << shift) as i32
                };
            }
        }
        None if shift != 0 => {
            for sample in samples.iter_mut() {
                *sample = ((*sample as u32) << shift) as i32;
            }
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_integer_becomes_the_float_with_the_block_exponent() {
        let info = FloatInfo {
            flags: 0,
            shift: 0,
            max_exp: 127 + 23,
            unity_exp: 127,
        };
        let mut samples = [0x0080_0000, -0x0080_0000, 0, 0x0040_0000, 0x0100_0000];
        floats(info, &mut samples);
        let values: Vec<f32> = samples.iter().map(|&s| f32::from_bits(s as u32)).collect();
        assert_eq!(
            values,
            [8_388_608.0, -8_388_608.0, 0.0, 4_194_304.0, 16_777_216.0]
        );
    }

    #[test]
    fn redundant_low_bits_come_back() {
        let zeros = Int32Info {
            zeros: 8,
            ..Int32Info::default()
        };
        let ones = Int32Info {
            ones: 4,
            ..Int32Info::default()
        };
        let dups = Int32Info {
            dups: 4,
            ..Int32Info::default()
        };
        assert_eq!(widen(zeros, -3), -768);
        assert_eq!(widen(ones, 2), 0x2f);
        assert_eq!(widen(dups, 3), 0x3f);
        assert_eq!(widen(dups, 2), 0x20);
    }

    #[test]
    fn a_lossy_sample_is_clamped_to_its_width() {
        let mut samples = [40_000, -40_000, 100];
        shift_and_clamp(&mut samples, 0, Some(1));
        assert_eq!(samples, [32_767, -32_768, 100]);
        let mut samples = [3, -3];
        shift_and_clamp(&mut samples, 4, None);
        assert_eq!(samples, [48, -48]);
    }
}
