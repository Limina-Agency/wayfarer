//! Reads well-known text geometries (as QGIS and ogr2ogr write in CSV):
//! POINT, LINESTRING, POLYGON and their MULTI forms, with any Z or M
//! values dropped and an optional `SRID=4326;` prefix.

use wayfarer::GeoPoint;

use super::InputGeometry;

/// A nested list of numbers, as WKT's parentheses group them.
#[derive(Debug)]
enum Node {
    Position(Vec<f64>),
    List(Vec<Node>),
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

impl Parser<'_> {
    fn skip_space(&mut self) {
        while self.text[self.at..].starts_with(char::is_whitespace) {
            self.at += 1;
        }
    }

    fn eat(&mut self, c: char) -> bool {
        self.skip_space();
        if self.text[self.at..].starts_with(c) {
            self.at += c.len_utf8();
            true
        } else {
            false
        }
    }

    /// `( … )`: either a list of lists or a list of positions.
    fn list(&mut self) -> Result<Node, String> {
        if !self.eat('(') {
            return Err("expected `(`".into());
        }
        let mut items = Vec::new();
        loop {
            self.skip_space();
            if self.text[self.at..].starts_with('(') {
                items.push(self.list()?);
            } else {
                items.push(self.position()?);
            }
            if self.eat(',') {
                continue;
            }
            if self.eat(')') {
                return Ok(Node::List(items));
            }
            return Err("expected `,` or `)`".into());
        }
    }

    fn position(&mut self) -> Result<Node, String> {
        let mut numbers = Vec::new();
        loop {
            self.skip_space();
            let rest = &self.text[self.at..];
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ',' || c == ')')
                .unwrap_or(rest.len());
            if end == 0 {
                break;
            }
            numbers.push(
                rest[..end]
                    .parse::<f64>()
                    .map_err(|_| format!("`{}` is not a number", &rest[..end]))?,
            );
            self.at += end;
        }
        if numbers.len() < 2 {
            return Err("a position needs x and y".into());
        }
        Ok(Node::Position(numbers))
    }
}

fn point(node: &Node) -> Result<GeoPoint, String> {
    match node {
        Node::Position(numbers) => Ok(GeoPoint::new(numbers[1], numbers[0])),
        // MULTIPOINT ((1 2), (3 4))
        Node::List(items) if items.len() == 1 => point(&items[0]),
        Node::List(_) => Err("expected a position".into()),
    }
}

fn points(node: &Node) -> Result<Vec<GeoPoint>, String> {
    match node {
        Node::List(items) => items.iter().map(point).collect(),
        Node::Position(_) => Err("expected a list of positions".into()),
    }
}

fn rings(node: &Node) -> Result<Vec<Vec<GeoPoint>>, String> {
    match node {
        Node::List(items) => items.iter().map(points).collect(),
        Node::Position(_) => Err("expected a list of rings".into()),
    }
}

/// A WKT geometry.
pub(crate) fn parse(text: &str) -> Result<InputGeometry, String> {
    let text = text.trim();
    let text = match text.split_once(';') {
        Some((srid, rest)) if srid.trim().to_ascii_uppercase().starts_with("SRID=") => {
            let code = srid.trim()[5..].trim();
            if code != "4326" {
                return Err(format!(
                    "WKT in SRID {code}; reproject to EPSG:4326 (ogr2ogr -t_srs EPSG:4326)"
                ));
            }
            rest.trim()
        }
        _ => text,
    };
    let open = text
        .find('(')
        .ok_or_else(|| format!("`{text}` is not WKT"))?;
    let tag = text[..open].trim().to_ascii_uppercase();
    let kind = tag
        .trim_end_matches(" ZM")
        .trim_end_matches(" Z")
        .trim_end_matches(" M")
        .trim_end_matches("ZM")
        .trim_end_matches('Z')
        .trim_end();
    let mut parser = Parser { text, at: open };
    let node = parser
        .list()
        .map_err(|error| format!("bad WKT `{text}`: {error}"))?;
    parser.skip_space();
    if parser.at != text.len() {
        return Err(format!("bad WKT `{text}`: text after the geometry"));
    }
    let wrap = |error: String| format!("bad WKT `{text}`: {error}");
    Ok(match kind {
        "POINT" => match &node {
            Node::List(items) if items.len() == 1 => {
                InputGeometry::Point(point(&items[0]).map_err(wrap)?)
            }
            _ => return Err(wrap("a POINT has one position".into())),
        },
        "MULTIPOINT" => InputGeometry::MultiPoint(points(&node).map_err(wrap)?),
        "LINESTRING" => InputGeometry::LineString(points(&node).map_err(wrap)?),
        "MULTILINESTRING" => InputGeometry::MultiLineString(rings(&node).map_err(wrap)?),
        "POLYGON" => InputGeometry::Polygon(rings(&node).map_err(wrap)?),
        "MULTIPOLYGON" => match &node {
            Node::List(items) => InputGeometry::MultiPolygon(
                items
                    .iter()
                    .map(rings)
                    .collect::<Result<_, _>>()
                    .map_err(wrap)?,
            ),
            Node::Position(_) => return Err(wrap("expected polygons".into())),
        },
        other => return Err(format!("unsupported WKT geometry `{other}`")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(lng: f64, lat: f64) -> GeoPoint {
        GeoPoint::new(lat, lng)
    }

    #[test]
    fn wkt_geometries_parse() {
        assert_eq!(
            parse("POINT (19.9 50.1)").unwrap(),
            InputGeometry::Point(p(19.9, 50.1))
        );
        assert_eq!(
            parse("Point Z(1 2 3)").unwrap(),
            InputGeometry::Point(p(1.0, 2.0))
        );
        assert_eq!(
            parse("SRID=4326;LINESTRING(0 0, 1 1)").unwrap(),
            InputGeometry::LineString(vec![p(0.0, 0.0), p(1.0, 1.0)])
        );
        assert_eq!(
            parse("MULTIPOINT ((0 0), (1 1))").unwrap(),
            InputGeometry::MultiPoint(vec![p(0.0, 0.0), p(1.0, 1.0)])
        );
        assert_eq!(
            parse("MULTIPOINT (0 0, 1 1)").unwrap(),
            InputGeometry::MultiPoint(vec![p(0.0, 0.0), p(1.0, 1.0)])
        );
        let InputGeometry::MultiPolygon(polygons) =
            parse("MULTIPOLYGON (((0 0, 1 0, 1 1, 0 0)), ((5 5, 6 5, 6 6, 5 5), (5.2 5.2, 5.4 5.2, 5.2 5.4, 5.2 5.2)))")
                .unwrap()
        else {
            panic!("not a multipolygon");
        };
        assert_eq!(polygons.len(), 2);
        assert_eq!(polygons[1].len(), 2);
        assert!(parse("POINT (1)").is_err());
        assert!(parse("CIRCLE (1 2)").is_err());
        assert!(
            parse("SRID=2180;POINT (1 2)")
                .unwrap_err()
                .contains("EPSG:4326")
        );
        assert!(parse("POINT (1 2) x").is_err());
    }
}
