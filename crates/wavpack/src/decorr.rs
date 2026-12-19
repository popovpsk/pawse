use crate::words::{exp2s, signed16};

pub(crate) const MAX_TERMS: usize = 16;
const MAX_TERM: usize = 8;

#[derive(Default, Clone, Copy)]
pub(crate) struct Pass {
    term: i32,
    delta: i32,
    weight_a: i32,
    weight_b: i32,
    samples_a: [i32; MAX_TERM],
    samples_b: [i32; MAX_TERM],
}

#[inline]
fn apply_weight(weight: i32, sample: i32) -> i32 {
    if sample == i32::from(sample as i16) {
        weight.wrapping_mul(sample).wrapping_add(512) >> 10
    } else {
        let low = (sample & 0xffff).wrapping_mul(weight) >> 9;
        let high = ((sample & !0xffff) >> 9).wrapping_mul(weight);
        low.wrapping_add(high).wrapping_add(1) >> 1
    }
}

#[inline]
fn update_weight(weight: &mut i32, delta: i32, source: i32, result: i32) {
    if source != 0 && result != 0 {
        let sign = (source ^ result) >> 31;
        *weight = (delta ^ sign).wrapping_add(weight.wrapping_sub(sign));
    }
}

#[inline]
fn update_weight_clip(weight: &mut i32, delta: i32, source: i32, result: i32) {
    if source != 0 && result != 0 {
        let sign = (source ^ result) >> 31;
        let mut next = (*weight ^ sign).wrapping_add(delta.wrapping_sub(sign));
        if next > 1024 {
            next = 1024;
        }
        *weight = (next ^ sign).wrapping_sub(sign);
    }
}

fn restore_weight(stored: u8) -> i32 {
    let weight = i32::from(stored as i8) * 8;
    if weight > 0 {
        weight + ((weight + 64) >> 7)
    } else {
        weight
    }
}

pub(crate) fn read_terms(data: &[u8], mono: bool) -> Option<Vec<Pass>> {
    if data.len() > MAX_TERMS {
        return None;
    }
    let mut passes = vec![Pass::default(); data.len()];
    for (pass, &byte) in passes.iter_mut().rev().zip(data) {
        pass.term = i32::from(byte & 0x1f) - 5;
        pass.delta = i32::from(byte >> 5);
        let valid =
            matches!(pass.term, 1..=8 | 17 | 18) || (!mono && (-3..=-1).contains(&pass.term));
        if !valid {
            return None;
        }
    }
    Some(passes)
}

pub(crate) fn read_weights(passes: &mut [Pass], data: &[u8], mono: bool) -> bool {
    let per_pass = if mono { 1 } else { 2 };
    if data.len() / per_pass > passes.len() {
        return false;
    }
    for pass in passes.iter_mut() {
        pass.weight_a = 0;
        pass.weight_b = 0;
    }
    for (pass, bytes) in passes.iter_mut().rev().zip(data.chunks_exact(per_pass)) {
        pass.weight_a = restore_weight(bytes[0]);
        if !mono {
            pass.weight_b = restore_weight(bytes[1]);
        }
    }
    true
}

pub(crate) fn read_samples(passes: &mut [Pass], data: &[u8], mono: bool, skip: usize) -> bool {
    for pass in passes.iter_mut() {
        pass.samples_a = [0; MAX_TERM];
        pass.samples_b = [0; MAX_TERM];
    }
    if data.len() < skip {
        return false;
    }
    let mut at = skip;
    let take = |at: &mut usize| -> Option<i32> {
        let value = (data.len() >= *at + 2).then(|| exp2s(signed16(data, *at)))?;
        *at += 2;
        Some(value)
    };
    let fill = |pass: &mut Pass, at: &mut usize| -> Option<()> {
        if pass.term > MAX_TERM as i32 {
            pass.samples_a[0] = take(at)?;
            pass.samples_a[1] = take(at)?;
            if !mono {
                pass.samples_b[0] = take(at)?;
                pass.samples_b[1] = take(at)?;
            }
        } else if pass.term < 0 {
            pass.samples_a[0] = take(at)?;
            pass.samples_b[0] = take(at)?;
        } else {
            for m in 0..pass.term as usize {
                pass.samples_a[m] = take(at)?;
                if !mono {
                    pass.samples_b[m] = take(at)?;
                }
            }
        }
        Some(())
    };
    for pass in passes.iter_mut().rev() {
        if at >= data.len() {
            break;
        }
        if fill(pass, &mut at).is_none() {
            return false;
        }
    }
    at == data.len()
}

impl Pass {
    pub(crate) fn mono(&mut self, samples: &mut [i32]) {
        let delta = self.delta;
        let mut weight = self.weight_a;
        match self.term {
            17 | 18 => {
                let steep = self.term == 17;
                let [mut newest, mut older, ..] = self.samples_a;
                for sample in samples.iter_mut() {
                    let predicted = if steep {
                        newest.wrapping_mul(2).wrapping_sub(older)
                    } else {
                        newest.wrapping_mul(3).wrapping_sub(older) >> 1
                    };
                    older = newest;
                    newest = apply_weight(weight, predicted).wrapping_add(*sample);
                    update_weight(&mut weight, delta, predicted, *sample);
                    *sample = newest;
                }
                self.samples_a[0] = newest;
                self.samples_a[1] = older;
            }
            term => {
                let mut m = 0;
                let mut k = term as usize & (MAX_TERM - 1);
                for sample in samples.iter_mut() {
                    let delayed = self.samples_a[m];
                    let restored = apply_weight(weight, delayed).wrapping_add(*sample);
                    update_weight(&mut weight, delta, delayed, *sample);
                    self.samples_a[k] = restored;
                    *sample = restored;
                    m = (m + 1) & (MAX_TERM - 1);
                    k = (k + 1) & (MAX_TERM - 1);
                }
            }
        }
        self.weight_a = weight;
    }

    pub(crate) fn stereo(&mut self, samples: &mut [i32]) {
        let delta = self.delta;
        let mut weight_a = self.weight_a;
        let mut weight_b = self.weight_b;
        match self.term {
            17 | 18 => {
                let steep = self.term == 17;
                let predict = |newest: i32, older: i32| {
                    if steep {
                        newest.wrapping_mul(2).wrapping_sub(older)
                    } else {
                        newest.wrapping_add(newest.wrapping_sub(older) >> 1)
                    }
                };
                let [mut a0, mut a1, ..] = self.samples_a;
                let [mut b0, mut b1, ..] = self.samples_b;
                for pair in samples.as_chunks_mut::<2>().0 {
                    let predicted = predict(a0, a1);
                    a1 = a0;
                    a0 = apply_weight(weight_a, predicted).wrapping_add(pair[0]);
                    update_weight(&mut weight_a, delta, predicted, pair[0]);
                    pair[0] = a0;

                    let predicted = predict(b0, b1);
                    b1 = b0;
                    b0 = apply_weight(weight_b, predicted).wrapping_add(pair[1]);
                    update_weight(&mut weight_b, delta, predicted, pair[1]);
                    pair[1] = b0;
                }
                self.samples_a[0] = a0;
                self.samples_a[1] = a1;
                self.samples_b[0] = b0;
                self.samples_b[1] = b1;
            }
            -1 => {
                let mut held = self.samples_a[0];
                for pair in samples.as_chunks_mut::<2>().0 {
                    let left = pair[0].wrapping_add(apply_weight(weight_a, held));
                    update_weight_clip(&mut weight_a, delta, held, pair[0]);
                    pair[0] = left;
                    held = pair[1].wrapping_add(apply_weight(weight_b, left));
                    update_weight_clip(&mut weight_b, delta, left, pair[1]);
                    pair[1] = held;
                }
                self.samples_a[0] = held;
            }
            -2 => {
                let mut held = self.samples_b[0];
                for pair in samples.as_chunks_mut::<2>().0 {
                    let right = pair[1].wrapping_add(apply_weight(weight_b, held));
                    update_weight_clip(&mut weight_b, delta, held, pair[1]);
                    pair[1] = right;
                    held = pair[0].wrapping_add(apply_weight(weight_a, right));
                    update_weight_clip(&mut weight_a, delta, right, pair[0]);
                    pair[0] = held;
                }
                self.samples_b[0] = held;
            }
            -3 => {
                let mut held_a = self.samples_a[0];
                let mut held_b = self.samples_b[0];
                for pair in samples.as_chunks_mut::<2>().0 {
                    let left = pair[0].wrapping_add(apply_weight(weight_a, held_a));
                    update_weight_clip(&mut weight_a, delta, held_a, pair[0]);
                    let right = pair[1].wrapping_add(apply_weight(weight_b, held_b));
                    update_weight_clip(&mut weight_b, delta, held_b, pair[1]);
                    pair[0] = left;
                    pair[1] = right;
                    held_b = left;
                    held_a = right;
                }
                self.samples_a[0] = held_a;
                self.samples_b[0] = held_b;
            }
            term => {
                let mut m = 0;
                let mut k = term as usize & (MAX_TERM - 1);
                for pair in samples.as_chunks_mut::<2>().0 {
                    let delayed = self.samples_a[m];
                    let restored = apply_weight(weight_a, delayed).wrapping_add(pair[0]);
                    update_weight(&mut weight_a, delta, delayed, pair[0]);
                    self.samples_a[k] = restored;
                    pair[0] = restored;

                    let delayed = self.samples_b[m];
                    let restored = apply_weight(weight_b, delayed).wrapping_add(pair[1]);
                    update_weight(&mut weight_b, delta, delayed, pair[1]);
                    self.samples_b[k] = restored;
                    pair[1] = restored;

                    m = (m + 1) & (MAX_TERM - 1);
                    k = (k + 1) & (MAX_TERM - 1);
                }
            }
        }
        self.weight_a = weight_a;
        self.weight_b = weight_b;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_weights_expand_like_the_reference() {
        assert_eq!(restore_weight(0), 0);
        assert_eq!(restore_weight(1), 8);
        assert_eq!(restore_weight(127), 1016 + ((1016 + 64) >> 7));
        assert_eq!(restore_weight(0x80), -1024);
        assert_eq!(restore_weight(0xff), -8);
    }

    #[test]
    fn terms_are_stored_last_pass_first_and_checked() {
        let passes = read_terms(&[(2 << 5) | (17 + 5), 3 + 5], false).unwrap();
        assert_eq!((passes[0].term, passes[0].delta), (3, 0));
        assert_eq!((passes[1].term, passes[1].delta), (17, 2));
        assert!(read_terms(&[5], false).is_none());
        assert!(read_terms(&[9 + 5], false).is_none());
        assert!(read_terms(&[4], true).is_none());
        assert!(read_terms(&[4], false).is_some());
        assert!(read_terms(&[6; 17], false).is_none());
    }

    #[test]
    fn a_wide_sample_takes_the_split_multiply() {
        assert_eq!(apply_weight(1024, 1000), 1000);
        assert_eq!(apply_weight(1024, 1 << 20), 1 << 20);
        assert_eq!(apply_weight(1024, 1 << 22), 1 << 22);
        assert_eq!(apply_weight(512, -(1 << 20)), -(1 << 19));
        assert_eq!(apply_weight(-1024, 40_000), -40_000);
    }

    #[test]
    fn history_bytes_must_match_the_terms_exactly() {
        let mut passes = read_terms(&[17 + 5, 2 + 5], true).unwrap();
        assert!(read_samples(
            &mut passes,
            &[0, 1, 0, 2, 0, 3, 0, 4],
            true,
            0
        ));
        assert_eq!(passes[1].samples_a[..2], [1, 2]);
        assert_eq!(passes[0].samples_a[..2], [4, 8]);
        assert!(!read_samples(&mut passes, &[0, 1, 0], true, 0));
        assert!(read_samples(&mut passes, &[], true, 0));
    }
}
