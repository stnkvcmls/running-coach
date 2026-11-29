//! Python bindings for `app/streams.py`: generated from the signatures in `port.rs` by rust-anything.
//! Regenerate with `rust-anything refresh` after changing them.

#![allow(clippy::too_many_arguments)]

use pyo3::prelude::*;

pub mod js;
pub mod port;
pub mod pyconv;
pub mod pynum;

#[allow(unused_imports)]
use pynum::Num;

fn error(message: String) -> PyErr {
    use pyo3::exceptions as e;
    /// `Err("Kind: text")` for a `Kind` the match below does not know: a built-in exception's name or
    /// `package.module.Class`, called with the text. None when it names no `Exception` subclass or the
    /// class cannot be made from the text alone (its constructor takes more arguments).
    fn named_error(kind: &str, text: &str) -> Option<PyErr> {
        Python::attach(|py| {
            // Each dotted part must be a Python identifier, by Python's own rules (`str.isidentifier`).
            let identifier = |part: &str| {
                pyo3::types::PyString::new(py, part)
                    .call_method0("isidentifier")
                    .and_then(|ok| ok.extract::<bool>())
                    .unwrap_or(false)
            };
            if !kind.split('.').all(identifier) {
                return None;
            }
            let (module, name) = kind.rsplit_once('.').unwrap_or(("builtins", kind));
            let class = py.import(module).ok()?.getattr(name).ok()?;
            let class = class.cast_into::<pyo3::types::PyType>().ok()?;
            if !class
                .is_subclass_of::<pyo3::exceptions::PyException>()
                .ok()?
            {
                return None;
            }
            let value = class.call1((text,)).ok()?;
            if !value.is_instance(&class).ok()? {
                return None;
            }
            Some(PyErr::from_value(value))
        })
    }
    let (kind, text) = message.split_once(": ").unwrap_or(("", message.as_str()));
    let text = text.to_string();
    match kind {
        "TypeError" => e::PyTypeError::new_err(text),
        "KeyError" => e::PyKeyError::new_err(text),
        "IndexError" => e::PyIndexError::new_err(text),
        "OverflowError" => e::PyOverflowError::new_err(text),
        "ZeroDivisionError" => e::PyZeroDivisionError::new_err(text),
        "AttributeError" => e::PyAttributeError::new_err(text),
        "RuntimeError" => e::PyRuntimeError::new_err(text),
        "NotImplementedError" => e::PyNotImplementedError::new_err(text),
        "LookupError" => e::PyLookupError::new_err(text),
        "ArithmeticError" => e::PyArithmeticError::new_err(text),
        "UnicodeError" => e::PyUnicodeError::new_err(text),
        "ValueError" => e::PyValueError::new_err(text),
        _ => named_error(kind, &text).unwrap_or_else(|| e::PyValueError::new_err(message)),
    }
}

fn parse_streams_inner(
    details: Option<Bound<'_, PyAny>>,
) -> Result<Option<serde_json::Value>, String> {
    let details: Option<serde_json::Value> = match &details {
        None => None,
        Some(v) => Some(crate::pyconv::FromPy::from_py(v)?),
    };
    let out = port::parse_streams(details)?;
    Ok(out)
}

/// `parse_streams`.
#[pyfunction]
#[pyo3(name = "parse_streams", signature = (details))]
fn parse_streams(py: Python<'_>, details: Option<Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
    parse_streams_inner(details)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn minetti_factor_inner(grade: f64) -> Result<f64, String> {
    let out = port::minetti_factor(grade)?;
    Ok(out)
}

/// `minetti_factor`.
#[pyfunction]
#[pyo3(name = "minetti_factor", signature = (grade))]
fn minetti_factor(grade: f64) -> PyResult<f64> {
    minetti_factor_inner(grade).map_err(error)
}

fn grade_adjusted_speed_inner(
    speed: Bound<'_, PyAny>,
    elevation: Bound<'_, PyAny>,
    distance: Bound<'_, PyAny>,
) -> Result<Vec<Option<f64>>, String> {
    let speed: Vec<Option<f64>> = crate::pyconv::FromPy::from_py(&speed)?;
    let elevation: Vec<Option<f64>> = crate::pyconv::FromPy::from_py(&elevation)?;
    let distance: Vec<Option<f64>> = crate::pyconv::FromPy::from_py(&distance)?;
    let out = port::grade_adjusted_speed(speed, elevation, distance)?;
    Ok(out)
}

/// `grade_adjusted_speed`.
#[pyfunction]
#[pyo3(name = "grade_adjusted_speed", signature = (speed, elevation, distance))]
fn grade_adjusted_speed(
    py: Python<'_>,
    speed: Bound<'_, PyAny>,
    elevation: Bound<'_, PyAny>,
    distance: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    grade_adjusted_speed_inner(speed, elevation, distance)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn mean_max_curve_inner(
    time: Bound<'_, PyAny>,
    values: Bound<'_, PyAny>,
    durations: Option<Bound<'_, PyAny>>,
) -> Result<serde_json::Value, String> {
    let time: Vec<Option<f64>> = crate::pyconv::FromPy::from_py(&time)?;
    let values: Vec<Option<f64>> = crate::pyconv::FromPy::from_py(&values)?;
    let durations: Option<serde_json::Value> = match &durations {
        None => None,
        Some(v) => Some(crate::pyconv::FromPy::from_py(v)?),
    };
    let out = port::mean_max_curve(time, values, durations)?;
    Ok(out)
}

/// `mean_max_curve`.
#[pyfunction]
#[pyo3(name = "mean_max_curve", signature = (time, values, durations=None))]
fn mean_max_curve(
    py: Python<'_>,
    time: Bound<'_, PyAny>,
    values: Bound<'_, PyAny>,
    durations: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    mean_max_curve_inner(time, values, durations)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn compute_distance_efforts_inner(
    streams: Bound<'_, PyAny>,
    activity_type: Option<String>,
) -> Result<serde_json::Value, String> {
    let streams: serde_json::Value = crate::pyconv::FromPy::from_py(&streams)?;
    let out = port::compute_distance_efforts(streams, activity_type)?;
    Ok(out)
}

/// `compute_distance_efforts`.
#[pyfunction]
#[pyo3(name = "compute_distance_efforts", signature = (streams, activity_type=None))]
fn compute_distance_efforts(
    py: Python<'_>,
    streams: Bound<'_, PyAny>,
    activity_type: Option<String>,
) -> PyResult<Py<PyAny>> {
    compute_distance_efforts_inner(streams, activity_type)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn compute_curves_from_details_inner(
    details: Option<Bound<'_, PyAny>>,
    activity_type: Option<String>,
) -> Result<Option<serde_json::Value>, String> {
    let details: Option<serde_json::Value> = match &details {
        None => None,
        Some(v) => Some(crate::pyconv::FromPy::from_py(v)?),
    };
    let out = port::compute_curves_from_details(details, activity_type)?;
    Ok(out)
}

/// `compute_curves_from_details`.
#[pyfunction]
#[pyo3(name = "compute_curves_from_details", signature = (details, activity_type=None))]
fn compute_curves_from_details(
    py: Python<'_>,
    details: Option<Bound<'_, PyAny>>,
    activity_type: Option<String>,
) -> PyResult<Py<PyAny>> {
    compute_curves_from_details_inner(details, activity_type)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn compute_early_mean_max_curve_inner(
    streams: Bound<'_, PyAny>,
    fatigue_offset_sec: f64,
    durations: Option<Bound<'_, PyAny>>,
) -> Result<serde_json::Value, String> {
    let streams: serde_json::Value = crate::pyconv::FromPy::from_py(&streams)?;
    let durations: Option<serde_json::Value> = match &durations {
        None => None,
        Some(v) => Some(crate::pyconv::FromPy::from_py(v)?),
    };
    let out = port::compute_early_mean_max_curve(streams, fatigue_offset_sec, durations)?;
    Ok(out)
}

/// `compute_early_mean_max_curve`.
#[pyfunction]
#[pyo3(name = "compute_early_mean_max_curve", signature = (streams, fatigue_offset_sec, durations=None))]
fn compute_early_mean_max_curve(
    py: Python<'_>,
    streams: Bound<'_, PyAny>,
    fatigue_offset_sec: f64,
    durations: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    compute_early_mean_max_curve_inner(streams, fatigue_offset_sec, durations)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn compute_late_mean_max_curve_inner(
    streams: Bound<'_, PyAny>,
    fatigue_offset_sec: f64,
    durations: Option<Bound<'_, PyAny>>,
) -> Result<serde_json::Value, String> {
    let streams: serde_json::Value = crate::pyconv::FromPy::from_py(&streams)?;
    let durations: Option<serde_json::Value> = match &durations {
        None => None,
        Some(v) => Some(crate::pyconv::FromPy::from_py(v)?),
    };
    let out = port::compute_late_mean_max_curve(streams, fatigue_offset_sec, durations)?;
    Ok(out)
}

/// `compute_late_mean_max_curve`.
#[pyfunction]
#[pyo3(name = "compute_late_mean_max_curve", signature = (streams, fatigue_offset_sec, durations=None))]
fn compute_late_mean_max_curve(
    py: Python<'_>,
    streams: Bound<'_, PyAny>,
    fatigue_offset_sec: f64,
    durations: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    compute_late_mean_max_curve_inner(streams, fatigue_offset_sec, durations)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn compute_aerobic_metrics_inner(streams: Bound<'_, PyAny>) -> Result<serde_json::Value, String> {
    let streams: serde_json::Value = crate::pyconv::FromPy::from_py(&streams)?;
    let out = port::compute_aerobic_metrics(streams)?;
    Ok(out)
}

/// `compute_aerobic_metrics`.
#[pyfunction]
#[pyo3(name = "compute_aerobic_metrics", signature = (streams))]
fn compute_aerobic_metrics(py: Python<'_>, streams: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    compute_aerobic_metrics_inner(streams)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn compute_aerobic_metrics_from_details_inner(
    details: Option<Bound<'_, PyAny>>,
) -> Result<serde_json::Value, String> {
    let details: Option<serde_json::Value> = match &details {
        None => None,
        Some(v) => Some(crate::pyconv::FromPy::from_py(v)?),
    };
    let out = port::compute_aerobic_metrics_from_details(details)?;
    Ok(out)
}

/// `compute_aerobic_metrics_from_details`.
#[pyfunction]
#[pyo3(name = "compute_aerobic_metrics_from_details", signature = (details))]
fn compute_aerobic_metrics_from_details(
    py: Python<'_>,
    details: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    compute_aerobic_metrics_from_details_inner(details)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

#[pymodule]
#[pyo3(name = "_native")]
fn native_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(parse_streams, m)?)?;
    m.add_function(wrap_pyfunction!(minetti_factor, m)?)?;
    m.add_function(wrap_pyfunction!(grade_adjusted_speed, m)?)?;
    m.add_function(wrap_pyfunction!(mean_max_curve, m)?)?;
    m.add_function(wrap_pyfunction!(compute_distance_efforts, m)?)?;
    m.add_function(wrap_pyfunction!(compute_curves_from_details, m)?)?;
    m.add_function(wrap_pyfunction!(compute_early_mean_max_curve, m)?)?;
    m.add_function(wrap_pyfunction!(compute_late_mean_max_curve, m)?)?;
    m.add_function(wrap_pyfunction!(compute_aerobic_metrics, m)?)?;
    m.add_function(wrap_pyfunction!(compute_aerobic_metrics_from_details, m)?)?;
    Ok(())
}
