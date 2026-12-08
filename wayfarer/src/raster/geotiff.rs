//! A streaming GeoTIFF writer for travel-time rasters, in plain Rust.
//!
//! The file is a classic little-endian TIFF 6.0 image: one strip of rows
//! after another as the rows arrive, then the image file directory at the
//! end (its offset patched into the header), so the writer needs `Write +
//! Seek` but never holds more than one strip. It writes:
//!
//! - 32-bit samples, float (`SampleFormat` 3) or unsigned (1), one per band,
//!   pixel-interleaved (`PlanarConfiguration` 1, `ExtraSamples` 0 for every
//!   band after the first);
//! - strips of about 64 KiB, uncompressed or Deflate (`Compression` 8, a
//!   zlib stream), no predictor;
//! - GeoTIFF 1.1 (OGC 19-008r4) georeferencing: `ModelPixelScaleTag` and
//!   one `ModelTiepointTag` at the north-west corner of the first cell, and
//!   a `GeoKeyDirectoryTag` (version 1.1.1) with `GTModelTypeGeoKey` 2
//!   (geographic), `GTRasterTypeGeoKey` 1 (pixel is area),
//!   `GeodeticCRSGeoKey` 4326 and `GeogAngularUnitsGeoKey` 9102 (degree);
//! - GDAL's `GDAL_NODATA` (42113) and `GDAL_METADATA` (42112) tags: the
//!   nodata value, band descriptions and units, and the layout's metadata.
//!
//! No date, software or host value goes in, so the same raster gives the
//! same bytes. A file needs offsets below 4 GiB (classic TIFF); a larger one
//! fails with an error rather than writing BigTIFF.

use std::io::{self, Seek, SeekFrom, Write};

use super::{RasterLayout, RasterSampleFormat, RasterSamples, RasterSink};

/// How strips are compressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GeoTiffCompression {
    /// Uncompressed (`Compression` 1).
    None,
    /// Deflate (`Compression` 8) at zlib's default level.
    #[default]
    Deflate,
}

/// Bytes of uncompressed samples a strip aims at.
const STRIP_BYTES: usize = 64 * 1024;

/// A [`RasterSink`] writing a GeoTIFF (see the [module docs](self)).
pub struct GeoTiffWriter<W: Write + Seek> {
    out: W,
    compression: GeoTiffCompression,
    layout: Option<RasterLayout>,
    rows_per_strip: u32,
    strip: Vec<u8>,
    strip_rows: u32,
    offsets: Vec<u32>,
    counts: Vec<u32>,
    position: u64,
    rows: u32,
}

impl<W: Write + Seek> GeoTiffWriter<W> {
    /// A writer of Deflate-compressed strips into `out`, from its start.
    pub fn new(out: W) -> Self {
        Self {
            out,
            compression: GeoTiffCompression::Deflate,
            layout: None,
            rows_per_strip: 1,
            strip: Vec::new(),
            strip_rows: 0,
            offsets: Vec::new(),
            counts: Vec::new(),
            position: 0,
            rows: 0,
        }
    }

    pub fn with_compression(mut self, compression: GeoTiffCompression) -> Self {
        self.compression = compression;
        self
    }

    /// The sink, after [`RasterSink::finish`].
    pub fn into_inner(self) -> W {
        self.out
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.position += bytes.len() as u64;
        if self.position > u64::from(u32::MAX) {
            return Err(io::Error::other(
                "the raster is larger than a classic TIFF holds (4 GiB); use larger cells or a smaller area",
            ));
        }
        Ok(())
    }

    fn flush_strip(&mut self) -> io::Result<()> {
        if self.strip_rows == 0 {
            return Ok(());
        }
        let strip = std::mem::take(&mut self.strip);
        let bytes = match self.compression {
            GeoTiffCompression::None => strip,
            GeoTiffCompression::Deflate => {
                let mut encoder =
                    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(&strip)?;
                encoder.finish()?
            }
        };
        self.offsets.push(self.position as u32);
        self.counts.push(bytes.len() as u32);
        self.write_all(&bytes)?;
        self.strip_rows = 0;
        Ok(())
    }
}

impl<W: Write + Seek> RasterSink for GeoTiffWriter<W> {
    fn begin(&mut self, layout: &RasterLayout) -> io::Result<()> {
        let row_bytes = layout.width as usize * layout.bands.len() * 4;
        self.rows_per_strip =
            (STRIP_BYTES / row_bytes.max(1)).clamp(1, layout.height as usize) as u32;
        self.layout = Some(layout.clone());
        self.out.seek(SeekFrom::Start(0))?;
        self.position = 0;
        // Byte order, 42, and the directory's offset, patched at the end.
        self.write_all(b"II\x2a\x00\x00\x00\x00\x00")
    }

    fn write_row(&mut self, row: u32, samples: &RasterSamples) -> io::Result<()> {
        let layout = self
            .layout
            .as_ref()
            .ok_or_else(|| io::Error::other("a row before begin"))?;
        if row != self.rows || row >= layout.height {
            return Err(io::Error::other("rows out of order"));
        }
        let expected = layout.width as usize * layout.bands.len();
        if samples.len() != expected {
            return Err(io::Error::other("a row of the wrong length"));
        }
        match (layout.sample_format, samples) {
            (RasterSampleFormat::Float32, RasterSamples::Float32(values)) => {
                for value in values {
                    self.strip.extend_from_slice(&value.to_le_bytes());
                }
            }
            (RasterSampleFormat::UInt32, RasterSamples::UInt32(values)) => {
                for value in values {
                    self.strip.extend_from_slice(&value.to_le_bytes());
                }
            }
            _ => return Err(io::Error::other("a row of another sample format")),
        }
        self.rows += 1;
        self.strip_rows += 1;
        if self.strip_rows == self.rows_per_strip {
            self.flush_strip()?;
        }
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        let layout = self
            .layout
            .clone()
            .ok_or_else(|| io::Error::other("finish before begin"))?;
        if self.rows != layout.height {
            return Err(io::Error::other("finish before the last row"));
        }
        self.flush_strip()?;
        if self.position % 2 == 1 {
            self.write_all(&[0])?;
        }
        let directory = directory(
            &layout,
            self.compression,
            self.rows_per_strip,
            &self.offsets,
            &self.counts,
            self.position as u32,
        );
        let start = self.position;
        self.write_all(&directory)?;
        self.out.seek(SeekFrom::Start(4))?;
        self.out.write_all(&(start as u32).to_le_bytes())?;
        self.out.seek(SeekFrom::End(0))?;
        self.out.flush()
    }
}

/// A tag's value: its TIFF type and bytes.
enum Value {
    Short(Vec<u16>),
    Long(Vec<u32>),
    Double(Vec<f64>),
    Ascii(String),
}

impl Value {
    fn kind(&self) -> u16 {
        match self {
            Value::Ascii(_) => 2,
            Value::Short(_) => 3,
            Value::Long(_) => 4,
            Value::Double(_) => 12,
        }
    }

    fn count(&self) -> u32 {
        match self {
            Value::Short(values) => values.len() as u32,
            Value::Long(values) => values.len() as u32,
            Value::Double(values) => values.len() as u32,
            Value::Ascii(text) => text.len() as u32 + 1,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        match self {
            Value::Short(values) => values.iter().flat_map(|v| v.to_le_bytes()).collect(),
            Value::Long(values) => values.iter().flat_map(|v| v.to_le_bytes()).collect(),
            Value::Double(values) => values.iter().flat_map(|v| v.to_le_bytes()).collect(),
            Value::Ascii(text) => text.bytes().chain(std::iter::once(0)).collect(),
        }
    }
}

/// XML text with `&`, `<`, `>` and `"` escaped.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// GDAL's metadata: band descriptions and units, then the layout's items.
fn gdal_metadata(layout: &RasterLayout) -> String {
    let mut xml = String::from("<GDALMetadata>\n");
    for (name, value) in &layout.metadata {
        xml += &format!(
            "  <Item name=\"{}\">{}</Item>\n",
            escape(name),
            escape(value)
        );
    }
    for (sample, band) in layout.bands.iter().enumerate() {
        xml += &format!(
            "  <Item name=\"DESCRIPTION\" sample=\"{sample}\" role=\"description\">{}</Item>\n",
            escape(band.description(layout.time_unit))
        );
        let unit = band.unit(layout.time_unit);
        if !unit.is_empty() {
            xml += &format!(
                "  <Item name=\"UNITTYPE\" sample=\"{sample}\" role=\"unittype\">{}</Item>\n",
                escape(unit)
            );
        }
    }
    xml += "</GDALMetadata>";
    xml
}

/// The image file directory, to be written at `start`: its entries in
/// ascending tag order, then the values that do not fit in an entry.
fn directory(
    layout: &RasterLayout,
    compression: GeoTiffCompression,
    rows_per_strip: u32,
    offsets: &[u32],
    counts: &[u32],
    start: u32,
) -> Vec<u8> {
    let bands = layout.bands.len() as u16;
    let format = match layout.sample_format {
        RasterSampleFormat::Float32 => 3,
        RasterSampleFormat::UInt32 => 1,
    };
    let cell = layout.cell_deg();
    let nodata = match layout.sample_format {
        RasterSampleFormat::Float32 => format!("{}", super::RASTER_NODATA_F32),
        RasterSampleFormat::UInt32 => format!("{}", super::RASTER_NODATA_U32),
    };
    let mut tags: Vec<(u16, Value)> = vec![
        (256, Value::Long(vec![layout.width])),
        (257, Value::Long(vec![layout.height])),
        (258, Value::Short(vec![32; bands as usize])),
        (
            259,
            Value::Short(vec![match compression {
                GeoTiffCompression::None => 1,
                GeoTiffCompression::Deflate => 8,
            }]),
        ),
        // BlackIsZero.
        (262, Value::Short(vec![1])),
        (273, Value::Long(offsets.to_vec())),
        (277, Value::Short(vec![bands])),
        (278, Value::Long(vec![rows_per_strip])),
        (279, Value::Long(counts.to_vec())),
        // Chunky: the bands of a cell together.
        (284, Value::Short(vec![1])),
    ];
    if bands > 1 {
        // Unspecified extra samples.
        tags.push((338, Value::Short(vec![0; bands as usize - 1])));
    }
    tags.extend([
        (339, Value::Short(vec![format; bands as usize])),
        (33550, Value::Double(vec![cell, cell, 0.0])),
        (
            33922,
            Value::Double(vec![
                0.0,
                0.0,
                0.0,
                layout.west_deg(),
                layout.north_deg(),
                0.0,
            ]),
        ),
        (
            34735,
            Value::Short(vec![
                // Version 1, revision 1.1, four keys.
                1, 1, 1, 4, //
                1024, 0, 1, 2, // GTModelTypeGeoKey: geographic
                1025, 0, 1, 1, // GTRasterTypeGeoKey: pixel is area
                2048, 0, 1, 4326, // GeodeticCRSGeoKey: WGS 84
                2054, 0, 1, 9102, // GeogAngularUnitsGeoKey: degree
            ]),
        ),
        (42112, Value::Ascii(gdal_metadata(layout))),
        (42113, Value::Ascii(nodata)),
    ]);
    let entries = tags.len();
    let size = 2 + entries * 12 + 4;
    let mut head = Vec::with_capacity(size);
    let mut tail = Vec::new();
    head.extend_from_slice(&(entries as u16).to_le_bytes());
    for (tag, value) in &tags {
        let bytes = value.bytes();
        head.extend_from_slice(&tag.to_le_bytes());
        head.extend_from_slice(&value.kind().to_le_bytes());
        head.extend_from_slice(&value.count().to_le_bytes());
        if bytes.len() <= 4 {
            let mut inline = [0u8; 4];
            inline[..bytes.len()].copy_from_slice(&bytes);
            head.extend_from_slice(&inline);
        } else {
            let at = start as usize + size + tail.len();
            head.extend_from_slice(&(at as u32).to_le_bytes());
            tail.extend_from_slice(&bytes);
            if tail.len() % 2 == 1 {
                tail.push(0);
            }
        }
    }
    // No next directory.
    head.extend_from_slice(&0u32.to_le_bytes());
    head.extend_from_slice(&tail);
    head
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::raster::{RasterBand, RasterTimeUnit};

    fn layout(bands: Vec<RasterBand>, format: RasterSampleFormat) -> RasterLayout {
        RasterLayout {
            width: 3,
            height: 2,
            west_ticks: 7 * 432_000 + 3_600,
            north_ticks: 43 * 432_000 + 7_200,
            cell_ticks: 360,
            bands,
            time_unit: RasterTimeUnit::Minutes,
            sample_format: format,
            metadata: vec![("WAYFARER_PROFILE".into(), "on_foot".into())],
        }
    }

    fn write(
        layout: &RasterLayout,
        rows: &[RasterSamples],
        compression: GeoTiffCompression,
    ) -> Vec<u8> {
        let mut writer = GeoTiffWriter::new(Cursor::new(Vec::new())).with_compression(compression);
        writer.begin(layout).unwrap();
        for (row, samples) in rows.iter().enumerate() {
            writer.write_row(row as u32, samples).unwrap();
        }
        writer.finish().unwrap();
        writer.into_inner().into_inner()
    }

    #[test]
    fn rows_out_of_order_or_short_are_refused() {
        let layout = layout(vec![RasterBand::Time], RasterSampleFormat::Float32);
        let mut writer = GeoTiffWriter::new(Cursor::new(Vec::new()));
        writer.begin(&layout).unwrap();
        assert!(
            writer
                .write_row(1, &RasterSamples::Float32(vec![0.0; 3]))
                .is_err()
        );
        assert!(
            writer
                .write_row(0, &RasterSamples::Float32(vec![0.0; 2]))
                .is_err()
        );
        assert!(
            writer
                .write_row(0, &RasterSamples::UInt32(vec![0; 3]))
                .is_err()
        );
        writer
            .write_row(0, &RasterSamples::Float32(vec![0.0; 3]))
            .unwrap();
        assert!(writer.finish().is_err());
    }

    #[test]
    fn single_band_files_round_trip_through_the_terrain_reader() {
        use wayfarer_terrain_compiler::tiff::{SampleType, decode_chunk, read_chunk, read_info};
        let layout = layout(vec![RasterBand::Time], RasterSampleFormat::Float32);
        let rows = [
            RasterSamples::Float32(vec![0.5, 1.25, -9_999.0]),
            RasterSamples::Float32(vec![2.0, 3.5, 4.75]),
        ];
        for compression in [GeoTiffCompression::None, GeoTiffCompression::Deflate] {
            let bytes = write(&layout, &rows, compression);
            let mut cursor = Cursor::new(bytes.clone());
            let info = read_info(&mut cursor, "t.tif").unwrap();
            assert_eq!((info.width, info.height), (3, 2));
            assert_eq!(info.sample, SampleType::F32);
            assert_eq!(info.scale, Some([360.0 / 432_000.0, 360.0 / 432_000.0]));
            assert_eq!(
                info.tiepoint,
                Some([
                    0.0,
                    0.0,
                    7.0 + 3_600.0 / 432_000.0,
                    43.0 + 7_200.0 / 432_000.0
                ])
            );
            assert_eq!(info.geo_key(1024), Some(2));
            assert_eq!(info.geo_key(1025), Some(1));
            assert_eq!(info.geo_key(2048), Some(4326));
            assert_eq!(info.nodata, Some(-9_999.0));
            let mut values = Vec::new();
            let mut scratch = Vec::new();
            for chunk in 0..info.offsets.len() {
                let raw = read_chunk(&mut cursor, &info, "t.tif", chunk, &mut scratch).unwrap();
                let decoded =
                    decode_chunk(&info, "t.tif", chunk, &raw, f32::NAN, |v| v as f32).unwrap();
                values.extend(decoded);
            }
            values.truncate(6);
            assert_eq!(values, vec![0.5, 1.25, -9_999.0, 2.0, 3.5, 4.75]);
            // The same rows, the same bytes.
            assert_eq!(write(&layout, &rows, compression), bytes);
        }
    }

    #[test]
    fn the_directory_is_sorted_and_names_the_bands() {
        let layout = layout(
            vec![
                RasterBand::Time,
                RasterBand::RoadDistance,
                RasterBand::Facility,
            ],
            RasterSampleFormat::Float32,
        );
        let rows = [
            RasterSamples::Float32(vec![1.0; 9]),
            RasterSamples::Float32(vec![2.0; 9]),
        ];
        let bytes = write(&layout, &rows, GeoTiffCompression::Deflate);
        let at = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let entries = u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()) as usize;
        let tags: Vec<u16> = (0..entries)
            .map(|k| {
                u16::from_le_bytes(bytes[at + 2 + 12 * k..at + 4 + 12 * k].try_into().unwrap())
            })
            .collect();
        let mut sorted = tags.clone();
        sorted.sort_unstable();
        assert_eq!(tags, sorted);
        assert!(tags.contains(&338));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("role=\"description\">travel time (minutes)</Item>"));
        assert!(text.contains("sample=\"2\" role=\"description\">nearest facility id"));
    }
}
