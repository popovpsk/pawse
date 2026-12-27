use chrono::{Datelike, NaiveDate};

pub fn today() -> bool {
    contains(chrono::Local::now().date_naive())
}

fn contains(date: NaiveDate) -> bool {
    matches!((date.month(), date.day()), (12, 15..) | (1, ..=10))
}

#[cfg(test)]
mod tests {
    use super::contains;
    use chrono::NaiveDate;

    fn snows(year: i32, month: u32, day: u32) -> bool {
        contains(NaiveDate::from_ymd_opt(year, month, day).unwrap())
    }

    #[test]
    fn snows_from_mid_december_to_the_tenth_of_january_every_year() {
        for year in [2026, 2027, 2028, 2040] {
            assert!(!snows(year, 12, 14));
            assert!(snows(year, 12, 15));
            assert!(snows(year, 12, 31));
            assert!(snows(year + 1, 1, 1));
            assert!(snows(year + 1, 1, 10));
            assert!(!snows(year + 1, 1, 11));
        }
        assert!(!snows(2027, 2, 5));
        assert!(!snows(2027, 7, 20));
        assert!(!snows(2027, 11, 30));
    }
}
