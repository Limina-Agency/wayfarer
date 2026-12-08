//! The CSV form of a traffic speeds document ([`TrafficSpeeds::from_csv`]):
//! a header row naming the columns, then one rule per row.

use super::{
    TrafficDirection, TrafficSpeedRule, TrafficSpeeds, TrafficSpeedsError, TrafficTimeBand,
};
use crate::types::MobilityProfile;
use wayfarer_package::RoadType;

/// A CSV column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Id,
    RoadClass,
    Highway,
    EdgeId,
    OsmWayId,
    Direction,
    SpeedKph,
    Factor,
    Profiles,
    Days,
    Start,
    End,
}

impl Column {
    fn parse(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "id" => Self::Id,
            "road_class" | "road_classes" => Self::RoadClass,
            "highway" | "highways" => Self::Highway,
            "edge_id" | "edge_ids" => Self::EdgeId,
            "osm_way_id" | "osm_way_ids" => Self::OsmWayId,
            "direction" => Self::Direction,
            "speed_kph" => Self::SpeedKph,
            "factor" => Self::Factor,
            "profile" | "profiles" => Self::Profiles,
            "days" => Self::Days,
            "start" => Self::Start,
            "end" => Self::End,
            _ => return None,
        })
    }
}

pub(super) fn parse(text: &str) -> Result<TrafficSpeeds, TrafficSpeedsError> {
    let error = |line: usize, reason: String| TrafficSpeedsError::Csv { line, reason };
    let mut rows = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line.trim_start_matches('\u{feff}')))
        .filter(|(_, line)| !line.trim().is_empty() && !line.trim_start().starts_with('#'));
    let Some((header_line, header)) = rows.next() else {
        return Err(error(1, "no header row".to_string()));
    };
    let columns = split_row(header)
        .map_err(|reason| error(header_line, reason))?
        .iter()
        .map(|name| {
            Column::parse(name).ok_or_else(|| {
                error(
                    header_line,
                    format!(
                        "unknown column {name:?} (id, road_class, highway, edge_id, osm_way_id, \
                         direction, speed_kph, factor, profiles, days, start, end)"
                    ),
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (index, column) in columns.iter().enumerate() {
        if columns[..index].contains(column) {
            return Err(error(header_line, format!("column {column:?} given twice")));
        }
    }
    let mut speeds = TrafficSpeeds::default();
    for (line, row) in rows {
        let cells = split_row(row).map_err(|reason| error(line, reason))?;
        if cells.len() > columns.len() {
            return Err(error(
                line,
                format!("{} cells for {} columns", cells.len(), columns.len()),
            ));
        }
        let mut rule = TrafficSpeedRule::default();
        let (mut days, mut start, mut end) = (None, None, None);
        for (column, cell) in columns.iter().zip(&cells) {
            let cell = cell.trim();
            if cell.is_empty() {
                continue;
            }
            let values = || {
                cell.split([';', '|'])
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            };
            let number = |what: &str| {
                cell.parse::<f64>()
                    .map_err(|_| error(line, format!("{what} {cell:?} is not a number")))
            };
            match column {
                Column::Id => rule.id = Some(cell.to_string()),
                Column::RoadClass => {
                    for value in values() {
                        rule.road_classes
                            .push(json_name::<RoadType>(value).ok_or_else(|| {
                                error(
                                    line,
                                    format!(
                                        "unknown road class {value:?} (motorway, primary, \
                                         secondary, tertiary, residential, track, path, other)"
                                    ),
                                )
                            })?);
                    }
                }
                Column::Highway => rule.highways.extend(values().map(str::to_string)),
                Column::EdgeId => {
                    for value in values() {
                        rule.edge_ids.push(value.parse().map_err(|_| {
                            error(line, format!("edge id {value:?} is not a number"))
                        })?);
                    }
                }
                Column::OsmWayId => {
                    for value in values() {
                        rule.osm_way_ids.push(value.parse().map_err(|_| {
                            error(line, format!("OSM way id {value:?} is not a number"))
                        })?);
                    }
                }
                Column::Direction => {
                    rule.direction = json_name::<TrafficDirection>(cell).ok_or_else(|| {
                        error(
                            line,
                            format!("unknown direction {cell:?} (both, forward, backward)"),
                        )
                    })?;
                }
                Column::SpeedKph => rule.speed_kph = Some(number("speed_kph")?),
                Column::Factor => rule.factor = Some(number("factor")?),
                Column::Profiles => {
                    for value in values() {
                        rule.profiles
                            .push(json_name::<MobilityProfile>(value).ok_or_else(|| {
                                error(line, format!("unknown profile {value:?}"))
                            })?);
                    }
                }
                Column::Days => days = Some(cell.to_string()),
                Column::Start => start = Some(cell.to_string()),
                Column::End => end = Some(cell.to_string()),
            }
        }
        match (start, end) {
            (Some(start), Some(end)) => rule.times.push(TrafficTimeBand { days, start, end }),
            (None, None) if days.is_none() => {}
            _ => {
                return Err(error(
                    line,
                    "a time band needs both start and end".to_string(),
                ));
            }
        }
        speeds.rules.push(rule);
    }
    Ok(speeds)
}

/// A JSON enum value by its name.
fn json_name<T: serde::de::DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_value(serde_json::Value::String(name.to_ascii_lowercase())).ok()
}

/// One row's cells: comma-separated, a cell in double quotes may hold commas
/// and `""` for a quote.
fn split_row(row: &str) -> Result<Vec<String>, String> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut chars = row.chars().peekable();
    let mut quoted = false;
    let mut at_cell_start = true;
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cell.push('"');
                } else {
                    quoted = false;
                }
            }
            '"' if at_cell_start => quoted = true,
            ',' if !quoted => {
                cells.push(std::mem::take(&mut cell));
                at_cell_start = true;
                continue;
            }
            _ => cell.push(ch),
        }
        at_cell_start = false;
    }
    if quoted {
        return Err("a quoted cell is not closed".to_string());
    }
    cells.push(cell);
    Ok(cells)
}
