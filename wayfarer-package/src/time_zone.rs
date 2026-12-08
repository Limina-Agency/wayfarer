//! A package's time zone, as a POSIX TZ rule (`CET-1CEST,M3.5.0,M10.5.0/3`).
//!
//! Conditional restrictions (`no @ (Mo-Fr 07:00-09:00)`) are local times, so
//! the engine needs the package's UTC offset at the request's time. A POSIX
//! rule is the zone's current rule as a short string (the footer of a TZif
//! file): a standard offset and, for a zone with daylight saving time, its
//! offset and the two yearly transitions. It needs no zone database, so the
//! engine evaluates it the same on every platform; the compiler resolves IANA
//! names (`Europe/Warsaw`) to it. It has no history: a time before the zone's
//! last rule change gets today's rule.

/// A parsed POSIX TZ rule (see the [module docs](self)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PosixTimeZone {
    /// Standard time's offset east of UTC, in seconds.
    std_offset_s: i32,
    dst: Option<Dst>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Dst {
    /// Daylight saving time's offset east of UTC, in seconds.
    offset_s: i32,
    /// When it starts, in standard time, and ends, in daylight saving time.
    start: Transition,
    end: Transition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Transition {
    day: TransitionDay,
    /// Local time of day, in seconds (it may be negative or past 24 h).
    time_s: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransitionDay {
    /// `Jn`: day 1 to 365, February 29 never counted.
    Julian(u16),
    /// `n`: day 0 to 365, February 29 counted in leap years.
    ZeroBased(u16),
    /// `Mm.w.d`: weekday `d` (0 is Sunday) of week `w` (5 is the last) of
    /// month `m`.
    MonthWeekDay { month: u8, week: u8, weekday: u8 },
}

const DAY_S: i64 = 86_400;

impl PosixTimeZone {
    /// UTC all year.
    pub const UTC: Self = Self {
        std_offset_s: 0,
        dst: None,
    };

    /// Parses a POSIX TZ rule: `std offset [dst [offset],start[/time],end[/time]]`,
    /// names alphabetic or in angle brackets (`<+03>-3`), offsets west of
    /// UTC as POSIX writes them (`CET-1` is an hour east). Daylight saving
    /// time without its transitions is refused, as POSIX leaves them to the
    /// implementation.
    pub fn parse(rule: &str) -> Option<Self> {
        let mut parser = Parser {
            bytes: rule.as_bytes(),
            at: 0,
        };
        parser.name()?;
        let std_offset_s = -parser.offset(24)?;
        if parser.done() {
            return Some(Self {
                std_offset_s,
                dst: None,
            });
        }
        parser.name()?;
        let offset_s = if parser.peek() == Some(b',') {
            std_offset_s + 3_600
        } else {
            -parser.offset(24)?
        };
        parser.expect(b',')?;
        let start = parser.transition()?;
        parser.expect(b',')?;
        let end = parser.transition()?;
        parser.done().then_some(Self {
            std_offset_s,
            dst: Some(Dst {
                offset_s,
                start,
                end,
            }),
        })
    }

    /// The offset east of UTC, in seconds, at `utc_ms` (milliseconds since
    /// the Unix epoch).
    pub fn utc_offset_s(&self, utc_ms: i64) -> i32 {
        let Some(dst) = self.dst else {
            return self.std_offset_s;
        };
        let t = utc_ms.div_euclid(1000);
        // The transitions of the year that holds `t` in standard time.
        let (year, _, _) = civil_from_days((t + i64::from(self.std_offset_s)).div_euclid(DAY_S));
        let start = dst.start.local_s(year) - i64::from(self.std_offset_s);
        let end = dst.end.local_s(year) - i64::from(dst.offset_s);
        let in_dst = if start < end {
            start <= t && t < end
        } else {
            // Southern hemisphere: daylight saving time spans the new year.
            !(end <= t && t < start)
        };
        if in_dst {
            dst.offset_s
        } else {
            self.std_offset_s
        }
    }

    /// The UTC time (milliseconds since the Unix epoch) of `local_ms`, a
    /// wall-clock time in this zone written as milliseconds since the epoch
    /// (`2026-12-08T08:00` local as if it were UTC). A local time that
    /// happens twice, when daylight saving time ends, is the earlier one; a
    /// local time the switch to daylight saving time skips is read with
    /// standard time's offset (so it lands just after the switch).
    pub fn utc_ms_from_local_ms(&self, local_ms: i64) -> i64 {
        let candidate = |offset_s: i32| local_ms.saturating_sub(i64::from(offset_s) * 1000);
        let standard = candidate(self.std_offset_s);
        let Some(dst) = self.dst else {
            return standard;
        };
        let daylight = candidate(dst.offset_s);
        let holds = |utc_ms: i64, offset_s: i32| self.utc_offset_s(utc_ms) == offset_s;
        match (
            holds(standard, self.std_offset_s),
            holds(daylight, dst.offset_s),
        ) {
            (true, true) => standard.min(daylight),
            (false, true) => daylight,
            _ => standard,
        }
    }
}

impl Transition {
    /// Seconds from the epoch to the transition in `year`, in the local time
    /// it is written in.
    fn local_s(&self, year: i64) -> i64 {
        let jan_1 = days_from_civil(year, 1, 1);
        let day = match self.day {
            TransitionDay::Julian(day) => {
                let day = i64::from(day);
                jan_1 + day - 1 + i64::from(is_leap(year) && day >= 60)
            }
            TransitionDay::ZeroBased(day) => jan_1 + i64::from(day),
            TransitionDay::MonthWeekDay {
                month,
                week,
                weekday,
            } => {
                let month = u32::from(month);
                let first = days_from_civil(year, month, 1);
                let next = if month == 12 {
                    days_from_civil(year + 1, 1, 1)
                } else {
                    days_from_civil(year, month + 1, 1)
                };
                // 1970-01-01 was a Thursday (4).
                let first_weekday = (first + 4).rem_euclid(7);
                let mut day = first
                    + (i64::from(weekday) - first_weekday).rem_euclid(7)
                    + 7 * (i64::from(week) - 1);
                while day >= next {
                    day -= 7;
                }
                day
            }
        };
        day * DAY_S + i64::from(self.time_s)
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn done(&self) -> bool {
        self.at == self.bytes.len()
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        (self.peek()? == byte).then(|| self.at += 1)
    }

    /// A zone abbreviation: three or more letters, or three or more
    /// letters, digits and signs in angle brackets.
    fn name(&mut self) -> Option<()> {
        let start = self.at;
        if self.peek() == Some(b'<') {
            self.at += 1;
            while self
                .peek()
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'-')
            {
                self.at += 1;
            }
            let len = self.at - start - 1;
            self.expect(b'>')?;
            (len >= 3).then_some(())
        } else {
            while self.peek().is_some_and(|byte| byte.is_ascii_alphabetic()) {
                self.at += 1;
            }
            (self.at - start >= 3).then_some(())
        }
    }

    fn number(&mut self, max: u32) -> Option<u32> {
        let start = self.at;
        let mut value = 0u32;
        while let Some(digit) = self.peek().filter(u8::is_ascii_digit) {
            value = value.checked_mul(10)? + u32::from(digit - b'0');
            self.at += 1;
            if value > max {
                return None;
            }
        }
        (self.at > start).then_some(value)
    }

    /// `[+-]hh[:mm[:ss]]`, hours up to `max_hours`, as signed seconds.
    fn offset(&mut self, max_hours: u32) -> Option<i32> {
        let sign = match self.peek() {
            Some(b'-') => {
                self.at += 1;
                -1
            }
            Some(b'+') => {
                self.at += 1;
                1
            }
            _ => 1,
        };
        let mut seconds = self.number(max_hours)? * 3_600;
        for unit in [60, 1] {
            if self.peek() != Some(b':') {
                break;
            }
            self.at += 1;
            seconds += self.number(59)? * unit;
        }
        Some(sign * i32::try_from(seconds).ok()?)
    }

    /// `date[/time]`, the time 02:00 when absent.
    fn transition(&mut self) -> Option<Transition> {
        let day = match self.peek()? {
            b'J' => {
                self.at += 1;
                let day = self.number(365)?;
                (day >= 1).then_some(TransitionDay::Julian(day as u16))?
            }
            b'M' => {
                self.at += 1;
                let month = self.number(12)?;
                self.expect(b'.')?;
                let week = self.number(5)?;
                self.expect(b'.')?;
                let weekday = self.number(6)?;
                (month >= 1 && week >= 1).then_some(TransitionDay::MonthWeekDay {
                    month: month as u8,
                    week: week as u8,
                    weekday: weekday as u8,
                })?
            }
            _ => TransitionDay::ZeroBased(self.number(365)? as u16),
        };
        let time_s = if self.peek() == Some(b'/') {
            self.at += 1;
            // RFC 9636 allows -167 to 167 hours.
            self.offset(167)?
        } else {
            7_200
        };
        Some(Transition { day, time_s })
    }
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// Days from 1970-01-01 to `year-month-day` (proleptic Gregorian; Howard
/// Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date `days` after 1970-01-01, as (year, month, day).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Milliseconds of `year-month-day hour:minute` UTC.
    fn utc_ms(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> i64 {
        (days_from_civil(year, month, day) * DAY_S + hour * 3_600 + minute * 60) * 1000
    }

    #[test]
    fn civil_days_round_trip() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        for days in [-800_000, -1, 0, 59, 11_016, 20_000, 2_000_000] {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
    }

    #[test]
    fn local_times_convert_to_utc_across_the_switches() {
        let warsaw = PosixTimeZone::parse("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        // Winter and summer: one hour and two ahead of UTC.
        assert_eq!(
            warsaw.utc_ms_from_local_ms(utc_ms(2026, 12, 8, 8, 0)),
            utc_ms(2026, 12, 8, 7, 0)
        );
        assert_eq!(
            warsaw.utc_ms_from_local_ms(utc_ms(2026, 7, 1, 8, 0)),
            utc_ms(2026, 7, 1, 6, 0)
        );
        // 02:30 on 29 March 2026 is skipped: read in standard time, it is
        // 01:30 UTC (03:30 summer time).
        assert_eq!(
            warsaw.utc_ms_from_local_ms(utc_ms(2026, 3, 29, 2, 30)),
            utc_ms(2026, 3, 29, 1, 30)
        );
        // 02:30 on 25 October 2026 happens twice: the first, in summer time.
        assert_eq!(
            warsaw.utc_ms_from_local_ms(utc_ms(2026, 10, 25, 2, 30)),
            utc_ms(2026, 10, 25, 0, 30)
        );
        assert_eq!(
            PosixTimeZone::UTC.utc_ms_from_local_ms(utc_ms(2026, 1, 1, 0, 0)),
            utc_ms(2026, 1, 1, 0, 0)
        );
    }

    #[test]
    fn central_europe_switches_on_the_last_sundays_of_march_and_october() {
        let warsaw = PosixTimeZone::parse("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        // 2026: DST from 29 March 01:00 UTC to 25 October 01:00 UTC.
        assert_eq!(warsaw.utc_offset_s(utc_ms(2026, 1, 15, 12, 0)), 3_600);
        assert_eq!(warsaw.utc_offset_s(utc_ms(2026, 3, 29, 0, 59)), 3_600);
        assert_eq!(warsaw.utc_offset_s(utc_ms(2026, 3, 29, 1, 0)), 7_200);
        assert_eq!(warsaw.utc_offset_s(utc_ms(2026, 7, 1, 12, 0)), 7_200);
        assert_eq!(warsaw.utc_offset_s(utc_ms(2026, 10, 25, 0, 59)), 7_200);
        assert_eq!(warsaw.utc_offset_s(utc_ms(2026, 10, 25, 1, 0)), 3_600);
        assert_eq!(warsaw.utc_offset_s(utc_ms(2026, 12, 31, 23, 30)), 3_600);
    }

    #[test]
    fn southern_hemisphere_dst_spans_the_new_year() {
        // Sydney: DST from the first Sunday of October to the first Sunday
        // of April, 03:00 local.
        let sydney = PosixTimeZone::parse("AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
        assert_eq!(sydney.utc_offset_s(utc_ms(2026, 1, 10, 0, 0)), 39_600);
        assert_eq!(sydney.utc_offset_s(utc_ms(2026, 6, 10, 0, 0)), 36_000);
        assert_eq!(sydney.utc_offset_s(utc_ms(2026, 12, 31, 20, 0)), 39_600);
        // 2026-04-05 03:00 AEDT is 04-04 16:00 UTC.
        assert_eq!(sydney.utc_offset_s(utc_ms(2026, 4, 4, 15, 59)), 39_600);
        assert_eq!(sydney.utc_offset_s(utc_ms(2026, 4, 4, 16, 0)), 36_000);
    }

    #[test]
    fn fixed_and_bracketed_zones() {
        let utc = PosixTimeZone::parse("UTC0").unwrap();
        assert_eq!(utc, PosixTimeZone::UTC);
        let kolkata = PosixTimeZone::parse("IST-5:30").unwrap();
        assert_eq!(kolkata.utc_offset_s(0), 19_800);
        let istanbul = PosixTimeZone::parse("<+03>-3").unwrap();
        assert_eq!(istanbul.utc_offset_s(0), 10_800);
        let new_york = PosixTimeZone::parse("EST5EDT,M3.2.0,M11.1.0").unwrap();
        assert_eq!(new_york.utc_offset_s(utc_ms(2026, 1, 1, 0, 0)), -18_000);
        assert_eq!(new_york.utc_offset_s(utc_ms(2026, 7, 1, 0, 0)), -14_400);
        // Greenland's transitions are at -1:00 and 0:00 local.
        let nuuk = PosixTimeZone::parse("<-02>2<-01>,M3.5.0/-1,M10.5.0/0").unwrap();
        assert_eq!(nuuk.utc_offset_s(utc_ms(2026, 7, 1, 0, 0)), -3_600);
        assert_eq!(nuuk.utc_offset_s(utc_ms(2026, 1, 1, 0, 0)), -7_200);
        // Julian and zero-based days.
        let julian = PosixTimeZone::parse("AAA0BBB,J60/0,J300/0").unwrap();
        // J60 is 1 March, leap year or not.
        assert_eq!(julian.utc_offset_s(utc_ms(2028, 2, 29, 12, 0)), 0);
        assert_eq!(julian.utc_offset_s(utc_ms(2028, 3, 1, 0, 0)), 3_600);
        let zero_based = PosixTimeZone::parse("AAA0BBB,59/0,300/0").unwrap();
        // Day 59 is 29 February in a leap year.
        assert_eq!(zero_based.utc_offset_s(utc_ms(2028, 2, 29, 0, 0)), 3_600);
        assert_eq!(zero_based.utc_offset_s(utc_ms(2027, 2, 28, 23, 0)), 0);
    }

    #[test]
    fn permanent_dst_covers_the_whole_year() {
        let all_year = PosixTimeZone::parse("EST5EDT,0/0,J365/25").unwrap();
        for month in 1..=12 {
            assert_eq!(all_year.utc_offset_s(utc_ms(2026, month, 1, 6, 0)), -14_400);
        }
    }

    #[test]
    fn malformed_rules_are_refused() {
        for rule in [
            "",
            "CET",
            "CE-1",
            "CET-1CEST",
            "CET-1CEST,M3.5.0",
            "CET-1CEST,M13.5.0,M10.5.0",
            "CET-1CEST,M3.6.0,M10.5.0",
            "CET-1CEST,M3.5.7,M10.5.0",
            "CET-1CEST,J0,J300",
            "CET-25",
            "CET-1:60",
            "CET-1 ",
            "<+3>-3",
            "Europe/Warsaw",
        ] {
            assert_eq!(PosixTimeZone::parse(rule), None, "{rule:?}");
        }
    }
}
