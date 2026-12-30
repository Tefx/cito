use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Zero and past deadlines both mean there is no budget left for another wait.
pub fn remaining_budget(deadline: Instant) -> Option<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
pub const EPOCH_MILLIS_THRESHOLD: u64 = 100_000_000_000;
pub const MILLIS_PER_SECOND: u64 = 1_000;

/// Normalize a provider timestamp whose integer does not carry a unit.
pub fn normalize_epoch_ms(value: u64) -> u64 {
    if value < EPOCH_MILLIS_THRESHOLD {
        value * MILLIS_PER_SECOND
    } else {
        value
    }
}

/// Parse RFC 3339 into nonnegative Unix epoch milliseconds, truncating sub-ms
/// precision. Leap seconds are not supported.
pub fn parse_rfc3339_ms(raw: &str) -> Option<u64> {
    fn decimal(digits: &[u8]) -> Option<i64> {
        digits.iter().try_fold(0, |n, &digit| {
            digit
                .is_ascii_digit()
                .then(|| n * 10 + i64::from(digit - b'0'))
        })
    }

    let (raw, mut zone) = raw.as_bytes().split_at_checked(19)?;
    if raw[4] != b'-'
        || raw[7] != b'-'
        || !matches!(raw[10], b'T' | b't')
        || raw[13] != b':'
        || raw[16] != b':'
    {
        return None;
    }
    let year = decimal(&raw[..4])?;
    let month = usize::try_from(decimal(&raw[5..7])?).ok()?;
    let day = decimal(&raw[8..10])?;
    let hour = decimal(&raw[11..13])?;
    let minute = decimal(&raw[14..16])?;
    let second = decimal(&raw[17..19])?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let months = [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let index = month.checked_sub(1)?;
    if !(1..=*months.get(index)?).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut millis = 0;
    if let Some(fraction) = zone.strip_prefix(b".") {
        let len = fraction.iter().take_while(|d| d.is_ascii_digit()).count();
        if len == 0 {
            return None;
        }
        let width = len.min(3);
        millis = decimal(&fraction[..width])? * [100, 10, 1][width - 1];
        zone = &fraction[len..];
    }
    let offset = match zone {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let hours = decimal(&[*h1, *h2])?;
            let minutes = decimal(&[*m1, *m2])?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            (hours * 3600 + minutes * 60) * if *sign == b'+' { 1 } else { -1 }
        }
        _ => return None,
    };
    let days_before_year = |year: i64| {
        let y = year - 1;
        365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400)
    };
    let days =
        days_before_year(year) - days_before_year(1970) + months[..index].iter().sum::<i64>() + day
            - 1;
    let utc_seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
    u64::try_from(utc_seconds * MILLIS_PER_SECOND as i64 + millis).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_timestamps_apply_offsets_and_truncate_submilliseconds() {
        for raw in [
            "2024-01-01T00:00:00.123Z",
            "2024-01-01T05:30:00.123456+05:30",
            "2023-12-31T21:00:00.123-03:00",
            "2024-01-01t23:59:00.123+23:59",
        ] {
            assert_eq!(parse_rfc3339_ms(raw), Some(1_704_067_200_123), "{raw}");
        }
        for (raw, expected) in [
            ("1969-12-31T23:59:00-00:01", 0),
            ("1970-01-01T00:00:00.1z", 100),
            ("1970-01-01T00:00:00.01Z", 10),
            ("2000-02-29T00:00:00Z", 951_782_400_000),
            ("2024-02-29T00:00:00Z", 1_709_164_800_000),
        ] {
            assert_eq!(parse_rfc3339_ms(raw), Some(expected), "{raw}");
        }
    }

    #[test]
    fn rfc3339_timestamps_reject_invalid_dates_times_and_zones() {
        for raw in [
            "2025-02-29T00:00:00Z",
            "2100-02-29T00:00:00Z",
            "2024-13-01T00:00:00Z",
            "2024-00-01T00:00:00Z",
            "2024-04-31T00:00:00Z",
            "2024-01-00T00:00:00Z",
            "2024-01-01T24:00:00Z",
            "2024-01-01T00:60:00Z",
            "2024-01-01T00:00:60Z",
            "2024-01-01T00:00:00+24:00",
            "2024-01-01T00:00:00-00:60",
            "2024-01-01T00:00:00++1:00",
            "2024-01-01T00:00:00+01:0",
            "2024-01-01T00:00:00.Z",
            "2024-01-01T00:00:00Zx",
            "2024-01-01T00:00:00",
            "2024-01-01 00:00:00Z",
            "2024-0é-01T00:00:00Z",
            "1970-01-01T00:00:00+00:01",
        ] {
            assert_eq!(parse_rfc3339_ms(raw), None, "{raw}");
        }
    }

    #[test]
    fn remaining_budget_excludes_expired_deadlines() {
        let now = Instant::now();
        assert_eq!(remaining_budget(now), None);
        let budget = Duration::from_secs(30);
        assert!(remaining_budget(now + budget).is_some_and(|left| left <= budget));
    }

    #[test]
    fn normalize_epoch_ms_scales_only_seconds() {
        for (raw, expected) in [
            (0, 0),
            (1_704_067_200, 1_704_067_200_000),
            (99_999_999_999, 99_999_999_999_000),
            (100_000_000_000, 100_000_000_000),
            (1_704_067_200_000, 1_704_067_200_000),
            (u64::MAX, u64::MAX),
        ] {
            assert_eq!(normalize_epoch_ms(raw), expected, "{raw}");
        }
    }
}
