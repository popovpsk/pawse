use crate::bits::Bits;
use crate::tables::{EXP2, LOG2};

const LIMIT_ONES: u32 = 16;
const SLOW_SHIFT: u32 = 8;
const SLOW_ROUND: u32 = 1 << (SLOW_SHIFT - 1);
const DIVISORS: [u32; 3] = [128, 64, 32];

pub(crate) const HYBRID: u32 = 0x8;
pub(crate) const HYBRID_BITRATE: u32 = 0x200;
pub(crate) const HYBRID_BALANCE: u32 = 0x400;

pub(crate) fn exp2s(log: i32) -> i32 {
    if log < 0 {
        return exp2s(log.checked_neg().unwrap_or(i32::MAX)).wrapping_neg();
    }
    let value = u32::from(EXP2[(log & 0xff) as usize]) | 0x100;
    let power = log >> 8;
    if power <= 9 {
        (value >> (9 - power)) as i32
    } else {
        (value << ((power - 9) & 0x1f)) as i32
    }
}

fn log2(value: u32) -> i32 {
    let value = value.wrapping_add(value >> 9);
    let bits = 32 - value.leading_zeros();
    let fraction = if value < 256 {
        value << (9 - bits)
    } else {
        value >> (bits - 9)
    };
    ((bits << 8) + u32::from(LOG2[(fraction & 0xff) as usize])) as i32
}

fn word16(bytes: &[u8], at: usize) -> i32 {
    i32::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]))
}

pub(crate) fn signed16(bytes: &[u8], at: usize) -> i32 {
    i32::from(i16::from_le_bytes([bytes[at], bytes[at + 1]]))
}

#[derive(Default, Clone, Copy)]
struct Channel {
    median: [u32; 3],
    slow_level: u32,
    error_limit: u32,
}

impl Channel {
    #[inline]
    fn level(&self, n: usize) -> u32 {
        (self.median[n] >> 4) + 1
    }

    #[inline]
    fn up(&mut self, n: usize) {
        let divisor = DIVISORS[n];
        self.median[n] =
            self.median[n].wrapping_add((self.median[n].wrapping_add(divisor) / divisor) * 5);
    }

    #[inline]
    fn down(&mut self, n: usize) {
        let divisor = DIVISORS[n];
        self.median[n] =
            self.median[n].wrapping_sub((self.median[n].wrapping_add(divisor - 2) / divisor) * 2);
    }

    #[inline]
    fn decay(&mut self) {
        self.slow_level = self
            .slow_level
            .wrapping_sub(self.slow_level.wrapping_add(SLOW_ROUND) >> SLOW_SHIFT);
    }
}

#[derive(Default)]
pub(crate) struct Words {
    flags: u32,
    mono: bool,
    channels: [Channel; 2],
    bitrate_delta: [u32; 2],
    bitrate_acc: [u32; 2],
    holding_one: u32,
    holding_zero: bool,
    zeros: u32,
}

impl Words {
    pub(crate) fn new(flags: u32, mono: bool) -> Self {
        Self {
            flags,
            mono,
            ..Self::default()
        }
    }

    pub(crate) fn read_medians(&mut self, data: &[u8]) -> bool {
        let channels = if self.mono { 1 } else { 2 };
        if data.len() != channels * 6 {
            return false;
        }
        for (channel, bytes) in self.channels.iter_mut().zip(data.as_chunks::<6>().0) {
            for (n, median) in channel.median.iter_mut().enumerate() {
                *median = exp2s(word16(bytes, n * 2)) as u32;
            }
        }
        true
    }

    pub(crate) fn read_hybrid_profile(&mut self, data: &[u8]) -> bool {
        let channels = if self.mono { 1 } else { 2 };
        let mut at = 0;
        if self.flags & HYBRID_BITRATE != 0 {
            if data.len() < at + channels * 2 {
                return false;
            }
            for channel in &mut self.channels[..channels] {
                channel.slow_level = exp2s(word16(data, at)) as u32;
                at += 2;
            }
        }
        if data.len() < at + channels * 2 {
            return false;
        }
        for acc in &mut self.bitrate_acc[..channels] {
            *acc = (word16(data, at) as u32) << 16;
            at += 2;
        }
        self.bitrate_delta = [0; 2];
        if at < data.len() {
            if data.len() != at + channels * 2 {
                return false;
            }
            for delta in &mut self.bitrate_delta[..channels] {
                *delta = exp2s(signed16(data, at)) as u32;
                at += 2;
            }
        }
        true
    }

    fn update_error_limit(&mut self) {
        self.bitrate_acc[0] = self.bitrate_acc[0].wrapping_add(self.bitrate_delta[0]);
        let mut bitrate_0 = (self.bitrate_acc[0] >> 16) as i32;
        let slow =
            |channel: &Channel| (channel.slow_level.wrapping_add(SLOW_ROUND) >> SLOW_SHIFT) as i32;
        let limit = |slow_log: i32, bitrate: i32| {
            if slow_log.wrapping_sub(bitrate) > -0x100 {
                exp2s(slow_log.wrapping_sub(bitrate).wrapping_add(0x100)) as u32
            } else {
                0
            }
        };
        if self.mono {
            self.channels[0].error_limit = if self.flags & HYBRID_BITRATE != 0 {
                limit(slow(&self.channels[0]), bitrate_0)
            } else {
                exp2s(bitrate_0) as u32
            };
            return;
        }
        self.bitrate_acc[1] = self.bitrate_acc[1].wrapping_add(self.bitrate_delta[1]);
        let mut bitrate_1 = (self.bitrate_acc[1] >> 16) as i32;
        if self.flags & HYBRID_BITRATE == 0 {
            self.channels[0].error_limit = exp2s(bitrate_0) as u32;
            self.channels[1].error_limit = exp2s(bitrate_1) as u32;
            return;
        }
        let slow_0 = slow(&self.channels[0]);
        let slow_1 = slow(&self.channels[1]);
        if self.flags & HYBRID_BALANCE != 0 {
            let balance = (slow_1 - slow_0 + bitrate_1 + 1) >> 1;
            if balance > bitrate_0 {
                bitrate_1 = bitrate_0 * 2;
                bitrate_0 = 0;
            } else if -balance > bitrate_0 {
                bitrate_0 *= 2;
                bitrate_1 = 0;
            } else {
                bitrate_1 = bitrate_0 + balance;
                bitrate_0 -= balance;
            }
        }
        self.channels[0].error_limit = limit(slow_0, bitrate_0);
        self.channels[1].error_limit = limit(slow_1, bitrate_1);
    }

    fn escaped(bits: &mut Bits) -> Option<u32> {
        let count = bits.ones(33);
        match count {
            33 => None,
            0 | 1 => Some(count),
            _ => Some(bits.bits(count - 1) | 1 << (count - 1)),
        }
    }

    #[inline]
    pub(crate) fn next(&mut self, bits: &mut Bits, channel: usize) -> Option<i32> {
        if self.channels[0].median[0] < 2
            && !self.holding_zero
            && self.holding_one == 0
            && self.channels[1].median[0] < 2
        {
            if self.zeros != 0 {
                self.zeros -= 1;
                if self.zeros != 0 {
                    self.channels[channel].decay();
                    return Some(0);
                }
            } else {
                self.zeros = Self::escaped(bits)?;
                if self.zeros != 0 {
                    self.channels[channel].decay();
                    self.channels[0].median = [0; 3];
                    self.channels[1].median = [0; 3];
                    return Some(0);
                }
            }
        }

        let ones = if self.holding_zero {
            self.holding_zero = false;
            0
        } else {
            let mut ones = bits.ones(LIMIT_ONES + 1);
            if ones == LIMIT_ONES + 1 {
                return None;
            }
            if ones == LIMIT_ONES {
                ones = Self::escaped(bits)?.wrapping_add(LIMIT_ONES);
            }
            let carried = self.holding_one;
            self.holding_one = ones & 1;
            self.holding_zero = self.holding_one == 0;
            (ones >> 1).wrapping_add(carried)
        };

        if self.flags & HYBRID != 0 && channel == 0 {
            self.update_error_limit();
        }

        let entropy = &mut self.channels[channel];
        let mut low;
        let mut high;
        if ones == 0 {
            low = 0;
            high = entropy.level(0) - 1;
            entropy.down(0);
        } else {
            low = entropy.level(0);
            entropy.up(0);
            if ones == 1 {
                high = low.wrapping_add(entropy.level(1)).wrapping_sub(1);
                entropy.down(1);
            } else {
                low = low.wrapping_add(entropy.level(1));
                entropy.up(1);
                if ones == 2 {
                    high = low.wrapping_add(entropy.level(2)).wrapping_sub(1);
                    entropy.down(2);
                } else {
                    low = low.wrapping_add((ones - 2).wrapping_mul(entropy.level(2)));
                    high = low.wrapping_add(entropy.level(2)).wrapping_sub(1);
                    entropy.up(2);
                }
            }
        }
        low &= 0x7fff_ffff;
        high &= 0x7fff_ffff;
        if low > high {
            high = low;
        }

        let mut mid = (high + low + 1) >> 1;
        if entropy.error_limit == 0 {
            mid = read_code(bits, high - low) + low;
        } else {
            while high - low > entropy.error_limit {
                if bits.bit() {
                    low = mid;
                } else {
                    high = mid - 1;
                }
                mid = (high + low + 1) >> 1;
            }
        }
        let negative = bits.bit();

        if self.flags & HYBRID_BITRATE != 0 {
            entropy.decay();
            entropy.slow_level = entropy.slow_level.wrapping_add(log2(mid) as u32);
        }
        Some(if negative { !mid as i32 } else { mid as i32 })
    }
}

#[inline]
fn read_code(bits: &mut Bits, max: u32) -> u32 {
    if max < 2 {
        return if max == 1 { u32::from(bits.bit()) } else { 0 };
    }
    let count = 32 - max.leading_zeros();
    let extras = (1u64 << count) as u32;
    let extras = extras.wrapping_sub(max).wrapping_sub(1);
    let code = bits.bits(count - 1);
    if code >= extras {
        (code << 1) - extras + u32::from(bits.bit())
    } else {
        code
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exp2s_matches_the_reference_at_its_edges() {
        assert_eq!(exp2s(0), 0);
        assert_eq!(exp2s(0x100), 1);
        assert_eq!(exp2s(0x900), 256);
        assert_eq!(exp2s(0xa00), 512);
        assert_eq!(exp2s(-0x900), -256);
        assert_eq!(exp2s(0x9ff), 511);
        assert_eq!(exp2s(i32::MIN), -exp2s(i32::MAX));
    }

    #[test]
    fn log2_is_the_inverse_within_its_resolution() {
        assert_eq!(log2(0), 0);
        assert_eq!(log2(1), 0x100);
        assert_eq!(log2(256), 0x900);
        for value in [3u32, 100, 1000, 65_535, 1 << 20, 1 << 30] {
            let back = exp2s(log2(value)) as i64;
            assert!((back - i64::from(value)).abs() <= i64::from(value) / 128 + 1);
        }
    }

    #[test]
    fn a_code_takes_fewer_bits_for_its_low_values() {
        let mut bits = Bits::new(&[0b1111_1100]);
        assert_eq!(read_code(&mut bits, 4), 0);
        assert_eq!(bits.bits(6), 0b11_1111);
        let mut bits = Bits::new(&[0b0000_0111]);
        assert_eq!(read_code(&mut bits, 4), 4);
        assert_eq!(bits.bits(5), 0);
        let mut bits = Bits::new(&[0b0000_0001]);
        assert_eq!(read_code(&mut bits, 1), 1);
        assert_eq!(read_code(&mut bits, 0), 0);
        assert_eq!(bits.bits(7), 0);
    }
}
