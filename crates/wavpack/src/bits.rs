pub(crate) struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    window: u64,
    held: u32,
    padding: u32,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            window: 0,
            held: 0,
            padding: 0,
        }
    }

    pub(crate) fn overrun(&self) -> bool {
        self.held < self.padding
    }

    #[inline]
    fn refill(&mut self) {
        while self.held <= 56 {
            let byte = match self.data.get(self.pos) {
                Some(&byte) => {
                    self.pos += 1;
                    byte
                }
                None => {
                    self.padding = self.padding.saturating_add(8);
                    0xff
                }
            };
            self.window |= u64::from(byte) << self.held;
            self.held += 8;
        }
    }

    #[inline]
    pub(crate) fn bit(&mut self) -> bool {
        if self.held == 0 {
            self.refill();
        }
        let bit = self.window & 1 != 0;
        self.window >>= 1;
        self.held -= 1;
        bit
    }

    #[inline]
    pub(crate) fn bits(&mut self, count: u32) -> u32 {
        debug_assert!(count <= 32);
        if count == 0 {
            return 0;
        }
        if self.held < count {
            self.refill();
        }
        let value = (self.window & ((1u64 << count) - 1)) as u32;
        self.window >>= count;
        self.held -= count;
        value
    }

    #[inline]
    pub(crate) fn ones(&mut self, limit: u32) -> u32 {
        debug_assert!(limit < 56);
        if self.held <= limit {
            self.refill();
        }
        let run = (!self.window).trailing_zeros();
        let (count, used) = if run < limit {
            (run, run + 1)
        } else {
            (limit, limit)
        };
        self.window >>= used;
        self.held -= used;
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_come_least_significant_first() {
        let mut bits = Bits::new(&[0b1010_0101, 0xff, 0x00]);
        assert!(bits.bit());
        assert!(!bits.bit());
        assert_eq!(bits.bits(6), 0b10_1001);
        assert_eq!(bits.ones(16), 8);
        assert_eq!(bits.bits(7), 0);
        assert!(!bits.overrun());
    }

    #[test]
    fn a_run_of_ones_stops_at_the_limit_without_eating_the_next_bit() {
        let mut bits = Bits::new(&[0xff, 0xff, 0b0000_0101]);
        assert_eq!(bits.ones(16), 16);
        assert!(bits.bit());
        assert!(!bits.bit());
        assert!(bits.bit());
    }

    #[test]
    fn reading_past_the_end_gives_ones_and_is_remembered() {
        let mut bits = Bits::new(&[0x00]);
        assert_eq!(bits.bits(8), 0);
        assert!(!bits.overrun());
        assert_eq!(bits.ones(33), 33);
        assert!(bits.overrun());
        assert_eq!(bits.bits(32), u32::MAX);
    }
}
