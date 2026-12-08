//! `*:conditional` access and maxspeed tags: parsing the clauses and
//! evaluating their date, weekday and time conditions.

use chrono::{Datelike, Timelike, Weekday};
use wayfarer_package::MobilityProfile;

use crate::{ProfilePolicy, RouteCostingOptions};

/// What the active `*:conditional` access tags do to an edge for a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConditionalAccess {
    /// No active tag binds the profile, or none limits it.
    Unchanged,
    /// Open only to reach somewhere on it (`destination`, `private`, …), as
    /// a way with that static access is (see `EdgeCostFlags::DESTINATION_ONLY`).
    DestinationOnly,
    /// Closed (`no`, or `private` to everyone but motor vehicles).
    Closed,
}

/// The strongest effect of the `*:conditional` access tags active at the
/// options' evaluation time (in local time,
/// [`RouteCostingOptions::conditional_restriction_local_time`]) on
/// `profile`; [`ConditionalAccess::Unchanged`] without an evaluation time.
pub fn active_conditional_access(
    conditional_restrictions: &[String],
    options: &RouteCostingOptions,
    profile: ProfilePolicy,
) -> ConditionalAccess {
    let Some(local_time) = options.conditional_restriction_local_time() else {
        return ConditionalAccess::Unchanged;
    };
    conditional_restrictions
        .iter()
        .flat_map(|restriction| parse_conditional_restrictions(restriction))
        .filter(|parsed| conditional_key_blocks_profile(&parsed.key, profile))
        .filter(|parsed| parsed_condition_active(parsed.condition.as_deref(), local_time))
        .map(|parsed| parsed.access_effect(profile))
        .max()
        .unwrap_or(ConditionalAccess::Unchanged)
}

/// Whether an active `*:conditional` tag closes the edge to `profile` (see
/// [`active_conditional_access`]).
pub fn active_conditional_access_block(
    conditional_restrictions: &[String],
    options: &RouteCostingOptions,
    profile: ProfilePolicy,
) -> bool {
    active_conditional_access(conditional_restrictions, options, profile)
        == ConditionalAccess::Closed
}

/// The first `*:conditional` tag whose closure (`no` at the options'
/// evaluation time) applies to `profile`, as reported by the SAR
/// `conditional` relaxation; `None` without an evaluation time.
pub fn active_conditional_access_closure<'r>(
    conditional_restrictions: &'r [String],
    options: &RouteCostingOptions,
    profile: MobilityProfile,
) -> Option<&'r str> {
    let local_time = options.conditional_restriction_local_time()?;
    let profile = ProfilePolicy::from_profile(profile);
    conditional_restrictions
        .iter()
        .find(|restriction| {
            parse_conditional_restrictions(restriction)
                .into_iter()
                .any(|parsed| {
                    conditional_key_blocks_profile(&parsed.key, profile)
                        && parsed.access_effect(profile) == ConditionalAccess::Closed
                        && parsed_condition_active(parsed.condition.as_deref(), local_time)
                })
        })
        .map(String::as_str)
}

pub fn active_conditional_maxspeed_kph(
    conditional_restrictions: &[String],
    options: &RouteCostingOptions,
) -> Option<f64> {
    let local_time = options.conditional_restriction_local_time()?;
    conditional_restrictions
        .iter()
        .flat_map(|restriction| parse_conditional_restrictions(restriction))
        .filter(|restriction| restriction.key == "maxspeed")
        .filter(|restriction| parsed_condition_active(restriction.condition.as_deref(), local_time))
        .filter_map(|restriction| parse_conditional_speed_kph(&restriction.value))
        .next()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedConditionalRestriction {
    key: String,
    value: String,
    condition: Option<String>,
}

impl ParsedConditionalRestriction {
    /// The tag key without `:conditional`, lower case (`motor_vehicle`,
    /// `maxspeed`).
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The value that holds while the condition does, lower case (`no`,
    /// `destination`, `30`).
    pub fn value(&self) -> &str {
        &self.value
    }

    /// The condition after `@`, without its parentheses; `None` when the
    /// clause has none (it always holds).
    pub fn condition(&self) -> Option<&str> {
        self.condition.as_deref()
    }

    /// What the value does to `profile` while active, as the same static
    /// access value does: `no` (and `military`, `agricultural`, `forestry`)
    /// closes; `private` and `customers` leave motor
    /// vehicles a destination-only way and close it to everyone else;
    /// `destination`, `delivery` and `permit` make it destination-only for
    /// vehicles.
    fn access_effect(&self, profile: ProfilePolicy) -> ConditionalAccess {
        match self.value.as_str() {
            "no" | "military" | "agricultural" | "forestry" => ConditionalAccess::Closed,
            "private" | "customers" if profile.is_vehicle_like() => {
                ConditionalAccess::DestinationOnly
            }
            "private" | "customers" => ConditionalAccess::Closed,
            "destination" | "delivery" | "permit" if profile.is_vehicle_like() => {
                ConditionalAccess::DestinationOnly
            }
            _ => ConditionalAccess::Unchanged,
        }
    }
}

pub fn parse_conditional_restrictions(value: &str) -> Vec<ParsedConditionalRestriction> {
    let mut restrictions = Vec::new();
    let mut inherited_key: Option<String> = None;
    for clause in split_outside_parentheses(value, ';')
        .map(str::trim)
        .filter(|clause| !clause.is_empty())
    {
        if let Some(parsed) = parse_conditional_restriction(clause) {
            inherited_key = Some(parsed.key.clone());
            restrictions.push(parsed);
        } else if let Some(key) = inherited_key.as_deref()
            && let Some(parsed) = parse_conditional_value_clause(key, clause)
        {
            restrictions.push(parsed);
        }
    }
    restrictions
}

/// `value` split at each `separator` outside parentheses: a condition in
/// parentheses may hold `;` itself (`no @ (Mo-Fr 07:00-09:00; Sa 08:00-12:00)`).
fn split_outside_parentheses(value: &str, separator: char) -> impl Iterator<Item = &str> {
    let mut depth = 0usize;
    value.split(move |ch: char| {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        ch == separator && depth == 0
    })
}

pub fn parse_conditional_restriction(value: &str) -> Option<ParsedConditionalRestriction> {
    let (left, condition) = split_conditional_clause(value);
    let (key, raw_value) = left.split_once('=')?;
    let key = key
        .trim()
        .trim_end_matches(":conditional")
        .to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    Some(ParsedConditionalRestriction {
        key,
        value: raw_value.trim().to_ascii_lowercase(),
        condition: condition
            .map(str::trim)
            .filter(|condition| !condition.is_empty())
            .map(ToOwned::to_owned),
    })
}

pub fn parse_conditional_value_clause(
    key: &str,
    value: &str,
) -> Option<ParsedConditionalRestriction> {
    let (raw_value, condition) = split_conditional_clause(value);
    let value = raw_value.trim().to_ascii_lowercase();
    if key.is_empty() || value.is_empty() {
        return None;
    }
    Some(ParsedConditionalRestriction {
        key: key.to_ascii_lowercase(),
        value,
        condition: condition
            .map(str::trim)
            .filter(|condition| !condition.is_empty())
            .map(ToOwned::to_owned),
    })
}

pub fn split_conditional_clause(value: &str) -> (&str, Option<&str>) {
    value
        .split_once('@')
        .map_or((value, None), |(left, condition)| {
            (
                left,
                Some(condition.trim().trim_matches(|ch| ch == '(' || ch == ')')),
            )
        })
}

/// Whether a conditional access key binds `profile`: `vehicle` binds the
/// vehicles (bicycles too), `motor_vehicle` the motor vehicles, `motorcar`
/// the cars, `hgv` and `goods` trucks, `bicycle` bicycles and `foot`
/// walkers. `bus` and `psv` bind no profile.
pub fn conditional_key_blocks_profile(key: &str, profile: ProfilePolicy) -> bool {
    let truck = matches!(profile, ProfilePolicy::Truck(_));
    let bicycle = matches!(profile, ProfilePolicy::Bicycle(_));
    match key {
        "access" => true,
        "vehicle" => profile.is_vehicle_like() || bicycle,
        "motor_vehicle" => profile.is_vehicle_like(),
        "motorcar" => profile.is_vehicle_like() && !truck,
        "hgv" | "goods" => truck,
        "bicycle" => bicycle,
        "foot" | "pedestrian" => profile.is_pedestrian_like(),
        _ => false,
    }
}

pub fn parse_conditional_speed_kph(value: &str) -> Option<f64> {
    let digits = value
        .split_whitespace()
        .next()
        .unwrap_or(value)
        .trim()
        .trim_end_matches("km/h")
        .trim_end_matches("kph");
    digits
        .parse::<f64>()
        .ok()
        .filter(|&speed| speed.is_finite() && speed > 0.0)
}

/// Whether a condition holds at the local date and time `datetime` (a
/// clause without one always does). Public and school holidays (`PH`, `SH`)
/// and sun times (`sunrise`, `sunset`, `dawn`, `dusk`) are not supported: a
/// term that needs one to hold never holds (`Mo-Fr sunset-sunrise`,
/// `PH 08:00-12:00`), and a holiday listed with weekdays is left out
/// (`Mo-Fr,PH` holds Monday to Friday).
pub fn parsed_condition_active(condition: Option<&str>, datetime: chrono::NaiveDateTime) -> bool {
    let Some(condition) = condition.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    condition
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .any(|part| condition_part_active(part, datetime))
}

/// Whether one `;`-separated part of a condition holds at `datetime`. Each
/// `AND` term must hold; a term with no date, weekday or time (a vehicle
/// property such as `weight>7.5`, or `wet`) never holds, as the request has
/// no vehicle that could meet it.
pub fn condition_part_active(part: &str, datetime: chrono::NaiveDateTime) -> bool {
    let words = part.split_whitespace().collect::<Vec<_>>();
    words
        .split(|word| *word == "AND")
        .all(|term| condition_term_active(&term.join(" "), datetime))
}

/// Whether some local date and time makes the condition hold, as
/// [`parsed_condition_active`] evaluates it (a clause without one always
/// does): false when every `;`-separated part has a term this engine never
/// evaluates as holding (a vehicle property such as `weight>7.5`, a sun time
/// or a holiday on its own). Routing ignores a clause whose condition can't
/// hold.
pub fn condition_can_hold(condition: Option<&str>) -> bool {
    let Some(condition) = condition.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    // Whether a term is evaluable doesn't depend on the time it is
    // evaluated at, only whether it then holds.
    let probe = chrono::NaiveDate::from_ymd_opt(2024, 1, 1)
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .unwrap_or_default();
    condition
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .any(|part| {
            let words = part.split_whitespace().collect::<Vec<_>>();
            words
                .split(|word| *word == "AND")
                .all(|term| condition_term_evaluation(&term.join(" "), probe).is_some())
        })
}

/// Whether a `*:conditional` clause with `key` changes how `profile` is
/// routed while its condition holds: the access keys
/// [`conditional_key_blocks_profile`] names for it, and `maxspeed` for the
/// vehicle profiles.
pub fn conditional_key_binds_profile(key: &str, profile: MobilityProfile) -> bool {
    let policy = ProfilePolicy::from_profile(profile);
    if key == "maxspeed" {
        return policy.is_vehicle_like();
    }
    conditional_key_blocks_profile(key, policy)
}

fn condition_term_active(part: &str, datetime: chrono::NaiveDateTime) -> bool {
    condition_term_evaluation(part, datetime) == Some(true)
}

/// Whether one `AND` term holds at `datetime`; `None` for a term that is
/// never evaluated as holding (see [`condition_term_active`]).
fn condition_term_evaluation(part: &str, datetime: chrono::NaiveDateTime) -> Option<bool> {
    let date_active = date_range_active(part, datetime.date());
    let weekday_active = weekday_condition_active(part, datetime.weekday());
    let time_active = time_condition_active(part, datetime.hour() * 60 + datetime.minute());
    // Holidays and sun times need a calendar and a location this engine
    // doesn't have: a sun time makes the term unknown, and so does a holiday
    // that selects days on its own (`PH 08:00-12:00`, `SH Mo-Su`); one listed
    // with weekdays is left out (`Mo-Fr,PH` keeps Mo-Fr).
    let sun_time = part
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|word| matches!(word, "sunrise" | "sunset" | "dawn" | "dusk"));
    let holiday = part.split_whitespace().any(|word| {
        word.trim_matches(|ch| matches!(ch, '(' | ')'))
            .split(',')
            .all(|segment| matches!(segment, "PH" | "SH"))
    });
    if sun_time
        || holiday
        || (date_active.is_none() && weekday_active.is_none() && time_active.is_none())
    {
        return None;
    }
    Some(
        date_active.unwrap_or(true)
            && weekday_active.unwrap_or(true)
            && time_active.unwrap_or(true),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MonthDay {
    month: u32,
    day: u32,
}

pub fn date_range_active(part: &str, date: chrono::NaiveDate) -> Option<bool> {
    let month_names = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if !month_names.iter().any(|month| part.contains(month)) {
        return None;
    }
    let (start, end) = part.split_once('-')?;
    if let (Some(start), Some(end)) = (
        parse_osm_absolute_date(start.trim()),
        parse_osm_absolute_date(end.trim()),
    ) {
        return Some(date >= start && date <= end);
    }
    let start = parse_osm_month_day(start.trim())?;
    let end = parse_osm_month_day(end.trim())?;
    Some(month_day_in_range(
        MonthDay {
            month: date.month(),
            day: date.day(),
        },
        start,
        end,
    ))
}

pub fn parse_osm_absolute_date(value: &str) -> Option<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(value, "%Y %b %d")
        .or_else(|_| chrono::NaiveDate::parse_from_str(value, "%Y %B %d"))
        .ok()
}

pub fn parse_osm_month_day(value: &str) -> Option<MonthDay> {
    let date = chrono::NaiveDate::parse_from_str(&format!("2000 {value}"), "%Y %b %d")
        .or_else(|_| chrono::NaiveDate::parse_from_str(&format!("2000 {value}"), "%Y %B %d"))
        .ok()?;
    Some(MonthDay {
        month: date.month(),
        day: date.day(),
    })
}

pub fn month_day_in_range(day: MonthDay, start: MonthDay, end: MonthDay) -> bool {
    if start <= end {
        day >= start && day <= end
    } else {
        day >= start || day <= end
    }
}

pub fn weekday_condition_active(part: &str, day: Weekday) -> Option<bool> {
    let ranges = parse_weekday_ranges(part)?;
    Some(
        ranges
            .iter()
            .any(|(start, end)| weekday_in_range(day, *start, *end)),
    )
}

pub fn parse_weekday_ranges(part: &str) -> Option<Vec<(Weekday, Weekday)>> {
    let token = part.split_whitespace().find(|token| {
        token
            .split(',')
            .any(|segment| parse_weekday_segment(segment).is_some())
    })?;
    let ranges = token
        .split(',')
        .filter_map(parse_weekday_segment)
        .collect::<Vec<_>>();
    (!ranges.is_empty()).then_some(ranges)
}

pub fn parse_weekday_segment(value: &str) -> Option<(Weekday, Weekday)> {
    let value = value.trim_matches(|ch| matches!(ch, ',' | ';' | '(' | ')'));
    if let Some((start, end)) = value.split_once('-') {
        return Some((parse_weekday(start)?, parse_weekday(end)?));
    }
    let day = parse_weekday(value)?;
    Some((day, day))
}

pub fn parse_weekday(value: &str) -> Option<Weekday> {
    match value.trim_matches(|ch| matches!(ch, ',' | ';' | '(' | ')')) {
        "Mo" => Some(Weekday::Mon),
        "Tu" => Some(Weekday::Tue),
        "We" => Some(Weekday::Wed),
        "Th" => Some(Weekday::Thu),
        "Fr" => Some(Weekday::Fri),
        "Sa" => Some(Weekday::Sat),
        "Su" => Some(Weekday::Sun),
        _ => None,
    }
}

pub fn weekday_in_range(day: Weekday, start: Weekday, end: Weekday) -> bool {
    let day = day.num_days_from_monday();
    let start = start.num_days_from_monday();
    let end = end.num_days_from_monday();
    if start <= end {
        day >= start && day <= end
    } else {
        day >= start || day <= end
    }
}

pub fn time_condition_active(part: &str, minutes: u32) -> Option<bool> {
    let ranges = parse_time_ranges(part)?;
    Some(ranges.iter().any(|(start_minutes, end_minutes)| {
        if start_minutes <= end_minutes {
            minutes >= *start_minutes && minutes <= *end_minutes
        } else {
            minutes >= *start_minutes || minutes <= *end_minutes
        }
    }))
}

pub fn parse_time_ranges(part: &str) -> Option<Vec<(u32, u32)>> {
    let token = part.split_whitespace().find(|token| {
        token
            .split(',')
            .any(|segment| parse_time_segment(segment).is_some())
    })?;
    let ranges = token
        .split(',')
        .filter_map(parse_time_segment)
        .collect::<Vec<_>>();
    (!ranges.is_empty()).then_some(ranges)
}

pub fn parse_time_segment(value: &str) -> Option<(u32, u32)> {
    let value = value.trim_matches(|ch| matches!(ch, ',' | ';' | '(' | ')'));
    let (start, end) = value.split_once('-')?;
    Some((parse_time_minutes(start)?, parse_time_minutes(end)?))
}

pub fn parse_time_minutes(value: &str) -> Option<u32> {
    let (hour, minute) = value
        .trim_matches(|ch| matches!(ch, ',' | ';' | '(' | ')'))
        .split_once(':')?;
    let hour = hour.parse::<u32>().ok()?;
    let minute = minute.parse::<u32>().ok()?;
    // `24:00` is the end of the day (`22:00-24:00`).
    if (hour < 24 && minute < 60) || (hour, minute) == (24, 0) {
        Some(hour * 60 + minute)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OnFootPolicy, WheeledPolicy};

    const CAR: ProfilePolicy = ProfilePolicy::Wheeled(WheeledPolicy);
    const WALKER: ProfilePolicy = ProfilePolicy::OnFoot(OnFootPolicy);

    /// Options evaluating conditionals on 2026-11-`day` (the 18th is a
    /// Wednesday, the 21st a Saturday) at `hour`:`minute` UTC.
    fn at(day: u32, hour: u32, minute: u32) -> RouteCostingOptions {
        let time = chrono::NaiveDate::from_ymd_opt(2026, 11, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
            .and_utc();
        RouteCostingOptions {
            conditional_restriction_eval_at_ms: Some(time.timestamp_millis()),
            ..RouteCostingOptions::default()
        }
    }

    #[test]
    fn conditions_that_can_never_hold() {
        assert!(condition_can_hold(None));
        assert!(condition_can_hold(Some("Mo-Fr 07:00-09:00")));
        assert!(condition_can_hold(Some("Nov 1-Mar 31")));
        assert!(condition_can_hold(Some("weight>7.5; Sa 08:00-12:00")));
        assert!(!condition_can_hold(Some("weight>7.5")));
        assert!(!condition_can_hold(Some("sunset-sunrise")));
        assert!(!condition_can_hold(Some("PH")));
        assert!(!condition_can_hold(Some("wet")));
        assert!(!condition_can_hold(Some(
            "Mo-Fr 07:00-09:00 AND weight>7.5"
        )));
    }

    #[test]
    fn conditional_keys_bind_profiles() {
        let bound = |key: &str, profile| conditional_key_binds_profile(key, profile);
        assert!(bound("motor_vehicle", MobilityProfile::Wheeled));
        assert!(!bound("motor_vehicle", MobilityProfile::OnFoot));
        assert!(bound("maxspeed", MobilityProfile::Truck));
        assert!(!bound("maxspeed", MobilityProfile::Bicycle));
        assert!(!bound("psv", MobilityProfile::Wheeled));
        let parsed = parse_conditional_restriction("hgv:conditional=no @ (Mo-Fr)").unwrap();
        assert_eq!(
            (parsed.key(), parsed.value(), parsed.condition()),
            ("hgv", "no", Some("Mo-Fr"))
        );
    }

    fn access(
        tag: &str,
        options: &RouteCostingOptions,
        profile: ProfilePolicy,
    ) -> ConditionalAccess {
        active_conditional_access(&[tag.to_string()], options, profile)
    }

    #[test]
    fn conditional_keys_bind_only_the_profiles_they_name() {
        let options = at(18, 8, 0);
        let always = "@ (Mo-Su 00:00-24:00)";
        for (key, car, walker) in [
            (
                "access",
                ConditionalAccess::Closed,
                ConditionalAccess::Closed,
            ),
            (
                "vehicle",
                ConditionalAccess::Closed,
                ConditionalAccess::Unchanged,
            ),
            (
                "motor_vehicle",
                ConditionalAccess::Closed,
                ConditionalAccess::Unchanged,
            ),
            (
                "motorcar",
                ConditionalAccess::Closed,
                ConditionalAccess::Unchanged,
            ),
            (
                "foot",
                ConditionalAccess::Unchanged,
                ConditionalAccess::Closed,
            ),
            (
                "bicycle",
                ConditionalAccess::Unchanged,
                ConditionalAccess::Unchanged,
            ),
            (
                "hgv",
                ConditionalAccess::Unchanged,
                ConditionalAccess::Unchanged,
            ),
            (
                "goods",
                ConditionalAccess::Unchanged,
                ConditionalAccess::Unchanged,
            ),
            (
                "bus",
                ConditionalAccess::Unchanged,
                ConditionalAccess::Unchanged,
            ),
            (
                "psv",
                ConditionalAccess::Unchanged,
                ConditionalAccess::Unchanged,
            ),
        ] {
            let tag = format!("{key}:conditional=no {always}");
            assert_eq!(access(&tag, &options, CAR), car, "{tag} for cars");
            assert_eq!(access(&tag, &options, WALKER), walker, "{tag} for walkers");
        }
    }

    #[test]
    fn destination_and_private_limit_vehicles_to_destination_traffic() {
        let weekend = "motor_vehicle:conditional=destination @ (Sa,Su)";
        assert_eq!(
            access(weekend, &at(21, 12, 0), CAR),
            ConditionalAccess::DestinationOnly
        );
        assert_eq!(
            access(weekend, &at(18, 12, 0), CAR),
            ConditionalAccess::Unchanged
        );
        assert_eq!(
            access(weekend, &at(21, 12, 0), WALKER),
            ConditionalAccess::Unchanged
        );
        // As static `access=private`: motor vehicles may reach somewhere on
        // the way, everyone else is kept out.
        let private = "access:conditional=private @ (Mo-Fr 06:00-18:00)";
        assert_eq!(
            access(private, &at(18, 8, 0), CAR),
            ConditionalAccess::DestinationOnly
        );
        assert_eq!(
            access(private, &at(18, 8, 0), WALKER),
            ConditionalAccess::Closed
        );
        let delivery = "access:conditional=delivery @ (Mo-Fr 06:00-18:00)";
        assert_eq!(
            access(delivery, &at(18, 8, 0), CAR),
            ConditionalAccess::DestinationOnly
        );
        assert_eq!(
            access(delivery, &at(18, 8, 0), WALKER),
            ConditionalAccess::Unchanged
        );
        // Neither counts as a closure for the SAR `conditional` relaxation.
        assert_eq!(
            active_conditional_access_closure(
                &[weekend.to_string()],
                &at(21, 12, 0),
                MobilityProfile::Wheeled
            ),
            None
        );
    }

    #[test]
    fn the_strongest_active_clause_wins() {
        let tag = "access:conditional=destination @ (Mo-Fr); no @ (Mo-Fr 07:00-09:00)";
        assert_eq!(access(tag, &at(18, 8, 0), CAR), ConditionalAccess::Closed);
        assert_eq!(
            access(tag, &at(18, 12, 0), CAR),
            ConditionalAccess::DestinationOnly
        );
        assert_eq!(
            access(tag, &at(21, 8, 0), CAR),
            ConditionalAccess::Unchanged
        );
    }

    #[test]
    fn semicolons_inside_parentheses_separate_condition_parts_not_clauses() {
        let tag = "access:conditional=no @ (Mo-Fr 07:00-09:00; Sa 10:00-12:00); destination @ (Su)";
        let parsed = parse_conditional_restrictions(tag);
        assert_eq!(
            parsed
                .iter()
                .map(|parsed| (
                    parsed.key.as_str(),
                    parsed.value.as_str(),
                    parsed.condition.as_deref()
                ))
                .collect::<Vec<_>>(),
            [
                ("access", "no", Some("Mo-Fr 07:00-09:00; Sa 10:00-12:00")),
                ("access", "destination", Some("Su")),
            ]
        );
        assert_eq!(access(tag, &at(18, 8, 0), CAR), ConditionalAccess::Closed);
        assert_eq!(access(tag, &at(21, 11, 0), CAR), ConditionalAccess::Closed);
        assert_eq!(
            access(tag, &at(21, 13, 0), CAR),
            ConditionalAccess::Unchanged
        );
        assert_eq!(
            access(tag, &at(22, 13, 0), CAR),
            ConditionalAccess::DestinationOnly
        );
    }

    #[test]
    fn every_and_term_must_hold() {
        // No request vehicle weighs over 7.5 t, so the closure never binds.
        let heavy = "motor_vehicle:conditional=no @ (weight>7.5 AND Mo-Fr 06:00-22:00)";
        assert_eq!(
            access(heavy, &at(18, 8, 0), CAR),
            ConditionalAccess::Unchanged
        );
        let timed = "motor_vehicle:conditional=no @ (Mo-Fr AND 06:00-22:00)";
        assert_eq!(access(timed, &at(18, 8, 0), CAR), ConditionalAccess::Closed);
        assert_eq!(
            access(timed, &at(18, 23, 0), CAR),
            ConditionalAccess::Unchanged
        );
        assert_eq!(
            access(timed, &at(21, 8, 0), CAR),
            ConditionalAccess::Unchanged
        );
    }

    #[test]
    fn midnight_may_be_written_as_24_00() {
        assert_eq!(parse_time_minutes("24:00"), Some(1440));
        assert_eq!(parse_time_minutes("24:30"), None);
        assert_eq!(parse_time_minutes("25:00"), None);
        let late = "access:conditional=no @ (22:00-24:00)";
        assert_eq!(
            access(late, &at(18, 23, 30), CAR),
            ConditionalAccess::Closed
        );
        assert_eq!(
            access(late, &at(18, 21, 30), CAR),
            ConditionalAccess::Unchanged
        );
    }

    #[test]
    fn no_evaluation_time_changes_nothing() {
        let tag = "access:conditional=no @ (Mo-Su 00:00-24:00)";
        assert_eq!(
            access(tag, &RouteCostingOptions::default(), CAR),
            ConditionalAccess::Unchanged
        );
    }

    #[test]
    fn conditions_are_local_times_at_the_package_offset() {
        // Mo-Fr 07:00-09:00 local in Poland in summer (UTC+2): 05:00-07:00
        // UTC. 2026-11-18 is a Wednesday; take a summer offset to see it.
        let tag = "motor_vehicle:conditional=no @ (Mo-Fr 07:00-09:00)";
        let summer = |hour, minute| RouteCostingOptions {
            conditional_restriction_utc_offset_s: 7_200,
            ..at(18, hour, minute)
        };
        assert_eq!(access(tag, &summer(5, 30), CAR), ConditionalAccess::Closed);
        assert_eq!(
            access(tag, &summer(7, 30), CAR),
            ConditionalAccess::Unchanged
        );
        // In UTC the same instants read the other way round.
        assert_eq!(
            access(tag, &at(18, 5, 30), CAR),
            ConditionalAccess::Unchanged
        );
        assert_eq!(access(tag, &at(18, 7, 30), CAR), ConditionalAccess::Closed);
        // The offset moves the weekday too: Friday 23:30 UTC is Saturday
        // 00:30 at UTC+1.
        let night = "motor_vehicle:conditional=no @ (Sa 00:00-01:00)";
        let friday_late = RouteCostingOptions {
            conditional_restriction_utc_offset_s: 3_600,
            ..at(20, 23, 30)
        };
        assert_eq!(access(night, &friday_late, CAR), ConditionalAccess::Closed);
        assert_eq!(
            access(night, &at(20, 23, 30), CAR),
            ConditionalAccess::Unchanged
        );
    }

    #[test]
    fn holidays_and_sun_times_are_not_evaluated() {
        for tag in [
            "access:conditional=no @ (PH)",
            "access:conditional=no @ (PH 00:00-24:00)",
            "access:conditional=no @ (sunset-sunrise)",
            "access:conditional=no @ (Mo-Su sunset-sunrise)",
            "access:conditional=no @ (Mo-Su (sunset-01:00)-24:00)",
            "access:conditional=no @ (Mo-Su dusk-dawn)",
            "access:conditional=no @ (SH Mo-Su)",
        ] {
            assert_eq!(
                access(tag, &at(18, 8, 0), CAR),
                ConditionalAccess::Unchanged,
                "{tag}"
            );
        }
        // A holiday beside weekdays is left out.
        let weekdays = "access:conditional=no @ (Mo-Fr,PH 07:00-09:00)";
        assert_eq!(
            access(weekdays, &at(18, 8, 0), CAR),
            ConditionalAccess::Closed
        );
        assert_eq!(
            access(weekdays, &at(21, 8, 0), CAR),
            ConditionalAccess::Unchanged
        );
    }
}
