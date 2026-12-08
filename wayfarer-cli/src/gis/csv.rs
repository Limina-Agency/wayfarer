//! Reads CSV point tables (RFC 4180): a header row, then one feature per
//! row, with its coordinates in latitude and longitude columns or a WKT
//! column. The delimiter is the first of comma, semicolon or tab found in
//! the header.

use serde_json::Value;
use wayfarer::GeoPoint;

use super::{ColumnArgs, InputFeature, text_value, wkt};

const LAT_NAMES: [&str; 3] = ["lat", "latitude", "y"];
const LNG_NAMES: [&str; 5] = ["lng", "lon", "long", "longitude", "x"];
const WKT_NAMES: [&str; 4] = ["wkt", "geometry", "geom", "the_geom"];
const TIME_NAMES: [&str; 6] = [
    "time",
    "timestamp",
    "datetime",
    "sampled_at",
    "sampledatms",
    "sampled_at_ms",
];

/// The rows of a CSV text, cells unquoted.
pub(crate) fn parse(text: &str) -> Result<Vec<Vec<String>>, String> {
    let text = text.trim_start_matches('\u{feff}');
    let header_line = text.lines().next().unwrap_or("");
    let delimiter = [',', ';', '\t']
        .into_iter()
        .find(|delimiter| header_line.contains(*delimiter))
        .unwrap_or(',');
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    let mut line = 1usize;
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => quoted = false,
                _ => {
                    if c == '\n' {
                        line += 1;
                    }
                    cell.push(c);
                }
            }
            continue;
        }
        match c {
            '"' if cell.is_empty() => quoted = true,
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                line += 1;
            }
            _ if c == delimiter => row.push(std::mem::take(&mut cell)),
            _ => cell.push(c),
        }
    }
    if quoted {
        return Err(format!("an unclosed quote (from line {line})"));
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows.retain(|row| !(row.len() == 1 && row[0].trim().is_empty()));
    Ok(rows)
}

/// The column named `wanted` (any case), or the first of `defaults`.
fn find_column(
    header: &[String],
    wanted: Option<&str>,
    defaults: &[&str],
) -> Result<Option<usize>, String> {
    let position = |name: &str| {
        header
            .iter()
            .position(|column| column.trim().eq_ignore_ascii_case(name))
    };
    match wanted {
        Some(name) => position(name)
            .map(Some)
            .ok_or_else(|| format!("no column `{name}` (columns: {})", header.join(", "))),
        None => Ok(defaults.iter().find_map(|name| position(name))),
    }
}

/// The features of a CSV point table. Every column but the coordinates
/// becomes a property; the id column (`--id-field`, else `id`) is the
/// feature's id, and the time column, if any, its single time.
pub(crate) fn read_features(
    text: &str,
    columns: &ColumnArgs,
    time_column: Option<&str>,
) -> Result<Vec<InputFeature>, String> {
    let rows = parse(text)?;
    let Some((header, records)) = rows.split_first() else {
        return Ok(Vec::new());
    };
    let lat = find_column(header, columns.lat_column.as_deref(), &LAT_NAMES)?;
    let lng = find_column(header, columns.lng_column.as_deref(), &LNG_NAMES)?;
    let wkt_column = find_column(header, None, &WKT_NAMES)?;
    let coordinates = match (lat, lng, wkt_column) {
        (Some(lat), Some(lng), _) => Coordinates::LatLng(lat, lng),
        (None, None, Some(wkt)) => Coordinates::Wkt(wkt),
        _ => {
            return Err(format!(
                "no latitude and longitude columns (looked for {} and {}, or a WKT column; \
                 name them with --lat-column and --lng-column)",
                LAT_NAMES.join("/"),
                LNG_NAMES.join("/")
            ));
        }
    };
    let id = find_column(header, columns.id_field.as_deref(), &["id"])?;
    let time = find_column(header, time_column, &TIME_NAMES)?;
    let skip: Vec<usize> = match coordinates {
        Coordinates::LatLng(lat, lng) => vec![lat, lng],
        Coordinates::Wkt(wkt) => vec![wkt],
    };
    let mut features = Vec::with_capacity(records.len());
    for (index, record) in records.iter().enumerate() {
        let row_number = index + 2;
        let cell = |column: usize| record.get(column).map_or("", |cell| cell.trim());
        let geometry = match coordinates {
            Coordinates::LatLng(lat, lng) => {
                let number = |column: usize, what: &str| {
                    let text = cell(column).replace(',', ".");
                    text.parse::<f64>().map_err(|_| {
                        format!(
                            "row {row_number}: {what} `{}` is not a number",
                            cell(column)
                        )
                    })
                };
                if cell(lat).is_empty() && cell(lng).is_empty() {
                    None
                } else {
                    Some(super::InputGeometry::Point(GeoPoint::new(
                        number(lat, "latitude")?,
                        number(lng, "longitude")?,
                    )))
                }
            }
            Coordinates::Wkt(column) => {
                if cell(column).is_empty() {
                    None
                } else {
                    Some(
                        wkt::parse(cell(column))
                            .map_err(|error| format!("row {row_number}: {error}"))?,
                    )
                }
            }
        };
        let properties: Vec<(String, Value)> = header
            .iter()
            .enumerate()
            .filter(|(column, _)| !skip.contains(column))
            .map(|(column, name)| (name.trim().to_string(), text_value(cell(column))))
            .collect();
        let times = match time {
            Some(column) => vec![super::time::parse_time_ms(cell(column))],
            None => Vec::new(),
        };
        features.push(InputFeature {
            id: id.map(|column| text_value(cell(column))),
            geometry,
            properties,
            times,
        });
    }
    Ok(features)
}

#[derive(Clone, Copy)]
enum Coordinates {
    LatLng(usize, usize),
    Wkt(usize),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gis::InputGeometry;
    use serde_json::json;

    #[test]
    fn quoted_cells_and_delimiters_parse() {
        assert_eq!(
            parse("a,b\n\"x, \"\"y\"\"\",2\r\n\n3,\"multi\nline\"\n").unwrap(),
            vec![
                vec!["a".to_string(), "b".to_string()],
                vec!["x, \"y\"".to_string(), "2".to_string()],
                vec!["3".to_string(), "multi\nline".to_string()],
            ]
        );
        assert_eq!(parse("a;b\n1,5;2").unwrap()[1], vec!["1,5", "2"]);
        assert_eq!(parse("a\tb\n1\t2").unwrap()[1], vec!["1", "2"]);
        assert!(parse("a\n\"open").is_err());
    }

    #[test]
    fn points_come_from_default_columns_with_ids_and_properties() {
        let features = read_features(
            "ID,Name,Latitude,Longitude\n7,Clinic,50.06,19.94\nA2,\"Post, main\",50.05,19.93\n",
            &ColumnArgs::default(),
            None,
        )
        .unwrap();
        assert_eq!(features.len(), 2);
        assert_eq!(features[0].id, Some(json!(7)));
        assert_eq!(features[1].id, Some(json!("A2")));
        assert_eq!(
            features[0].geometry,
            Some(InputGeometry::Point(GeoPoint::new(50.06, 19.94)))
        );
        assert_eq!(
            features[1].properties,
            vec![
                ("ID".to_string(), json!("A2")),
                ("Name".to_string(), json!("Post, main"))
            ]
        );
    }

    #[test]
    fn named_columns_wkt_semicolons_and_decimal_commas() {
        let columns = ColumnArgs {
            id_field: Some("code".into()),
            lat_column: Some("N".into()),
            lng_column: Some("E".into()),
        };
        let features = read_features("code;N;E\nk1;50,06;19,94\n", &columns, None).unwrap();
        assert_eq!(features[0].id, Some(json!("k1")));
        assert_eq!(
            features[0].geometry,
            Some(InputGeometry::Point(GeoPoint::new(50.06, 19.94)))
        );
        let features = read_features(
            "WKT,id\n\"POINT (19.94 50.06)\",1\n",
            &ColumnArgs::default(),
            None,
        )
        .unwrap();
        assert_eq!(
            features[0].geometry,
            Some(InputGeometry::Point(GeoPoint::new(50.06, 19.94)))
        );
        assert!(read_features("a,b\n1,2\n", &ColumnArgs::default(), None).is_err());
        assert!(read_features("lat,lng\nx,2\n", &ColumnArgs::default(), None).is_err());
    }

    #[test]
    fn a_time_column_gives_each_row_its_time() {
        let features = read_features(
            "lat,lon,time\n50,19,2024-05-01T10:00:00Z\n50,19,\n",
            &ColumnArgs::default(),
            None,
        )
        .unwrap();
        assert_eq!(features[0].times, vec![Some(1_714_557_600_000)]);
        assert_eq!(features[1].times, vec![None]);
    }
}
