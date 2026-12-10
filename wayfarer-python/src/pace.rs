//! The walking pace model (`wayfarer::pace`) and its calibration from a
//! team's GPS tracks (`wayfarer::pace_calibration`), as `wayfarer pace`
//! has them. A model is what a SAR reach request takes as `pace`.

use pyo3::prelude::*;
use serde_json::{Value, json};
use wayfarer::pace::{PaceModel, PaceTrailClass};
use wayfarer::pace_calibration::{
    GpsPoint, GpsTrack, PaceCalibrationError, PaceCalibrationOptions, calibrate_pace, parse_gpx,
};

use crate::{Failure, Kind, to_python};

/// One track point from Python: `(lat, lng, elevation_m or None, unix_ms)`.
type TrackPoint = (f64, f64, Option<f64>, i64);

/// The built-in walking pace model as a dict (`wayfarer pace default`).
#[pyfunction]
pub(crate) fn default_pace_model(py: Python<'_>) -> PyResult<Py<PyAny>> {
    to_python(py, &PaceModel::default())
}

/// Fits a pace model to GPS tracks: `gpx` are GPX texts (every `<trkseg>`
/// with timestamps is a track) and `tracks` are tracks as lists of
/// `(lat, lng, elevation_m, unix_ms)`. Returns `{"model", "report"}`, as
/// `wayfarer pace calibrate` prints them. Too little walking raises
/// `InvalidRequestError` with code `not_enough_data` and the report in its
/// details.
#[pyfunction]
#[pyo3(signature = (gpx = Vec::new(), tracks = Vec::new(), *, base = None, label = String::new(), trail = "unknown", refit_curve = true, prior_segments = None, min_tracks_for_spread = None))]
pub(crate) fn calibrate_pace_tracks(
    py: Python<'_>,
    gpx: Vec<String>,
    tracks: Vec<Vec<TrackPoint>>,
    base: Option<&Bound<'_, PyAny>>,
    label: String,
    trail: &str,
    refit_curve: bool,
    prior_segments: Option<u32>,
    min_tracks_for_spread: Option<u32>,
) -> PyResult<Py<PyAny>> {
    let invalid = |message: String| Failure::invalid(message).into_py_err(py);
    let base = match base {
        None => PaceModel::default(),
        Some(base) => {
            let value = crate::request_value(base, "base").map_err(|f| f.into_py_err(py))?;
            let text = serde_json::to_string(&value).map_err(|e| invalid(format!("base: {e}")))?;
            PaceModel::from_json(&text).map_err(|e| invalid(format!("base: {e}")))?
        }
    };
    let class: PaceTrailClass =
        serde_json::from_value(Value::String(trail.to_owned())).map_err(|_| {
            invalid(format!(
                "trail must be paved, track, path, mountain_path, alpine_path, steps or \
                 unknown, not {trail:?}"
            ))
        })?;
    let mut all = Vec::new();
    for (index, text) in gpx.iter().enumerate() {
        let parsed = parse_gpx(text).map_err(|e| invalid(format!("gpx[{index}]: {e}")))?;
        all.extend(parsed);
    }
    all.extend(tracks.into_iter().map(|points| {
        GpsTrack {
            points: points
                .into_iter()
                .map(|(lat, lon, ele_m, time_ms)| GpsPoint {
                    lat,
                    lon,
                    ele_m,
                    time_ms,
                })
                .collect(),
        }
    }));
    let defaults = PaceCalibrationOptions::default();
    let options = PaceCalibrationOptions {
        label,
        class,
        refit_curve,
        prior_segments: prior_segments.unwrap_or(defaults.prior_segments),
        min_tracks_for_spread: min_tracks_for_spread.unwrap_or(defaults.min_tracks_for_spread),
    };
    let fitted = py.detach(|| calibrate_pace(&all, &base, None, &options));
    match fitted {
        Ok((model, report)) => to_python(py, &json!({ "model": model, "report": report })),
        Err(error @ PaceCalibrationError::NotEnoughData { .. }) => {
            let mut failure =
                Failure::new(Kind::InvalidRequest, "not_enough_data", error.to_string());
            if let PaceCalibrationError::NotEnoughData { report, .. } = &error {
                failure.error["report"] = serde_json::to_value(report).unwrap_or(Value::Null);
            }
            Err(failure.into_py_err(py))
        }
        Err(error) => Err(invalid(error.to_string())),
    }
}
