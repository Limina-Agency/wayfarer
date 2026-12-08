//! Timestamps in input files, as UTC milliseconds.

use chrono::{DateTime, NaiveDateTime};

/// ISO 8601 / RFC 3339 (`2024-05-01T10:00:00Z`, `…+02:00`, fractions), a
/// date and time with no zone (read as UTC; `T` or a space between), or an
/// epoch number: milliseconds when above 10^11, else seconds.
pub(crate) fn parse_time_ms(text: &str) -> Option<i64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(number) = text.parse::<f64>() {
        if !number.is_finite() {
            return None;
        }
        let ms = if number.abs() > 1e11 {
            number
        } else {
            number * 1000.0
        };
        return Some(ms.round() as i64);
    }
    if let Ok(time) = DateTime::parse_from_rfc3339(text) {
        return Some(time.timestamp_millis());
    }
    let spaced = text.replacen(' ', "T", 1);
    if let Ok(time) = DateTime::parse_from_rfc3339(&spaced) {
        return Some(time.timestamp_millis());
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(time) = NaiveDateTime::parse_from_str(&spaced, format) {
            return Some(time.and_utc().timestamp_millis());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_and_epoch_times_parse() {
        let at = Some(1_714_557_600_000);
        assert_eq!(parse_time_ms("2024-05-01T10:00:00Z"), at);
        assert_eq!(parse_time_ms("2024-05-01T12:00:00+02:00"), at);
        assert_eq!(parse_time_ms("2024-05-01 10:00:00"), at);
        assert_eq!(parse_time_ms("2024-05-01T10:00"), at);
        assert_eq!(
            parse_time_ms("2024-05-01T10:00:00.250Z"),
            Some(1_714_557_600_250)
        );
        assert_eq!(parse_time_ms("1714557600"), at);
        assert_eq!(parse_time_ms("1714557600000"), at);
        assert_eq!(parse_time_ms("yesterday"), None);
        assert_eq!(parse_time_ms(""), None);
    }
}
