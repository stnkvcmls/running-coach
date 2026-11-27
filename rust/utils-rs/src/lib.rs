//! Python bindings for `app/utils.py`: generated from the signatures in `port.rs` by rust-anything.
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

fn parse_activity_charts_inner(laps_data: Bound<'_, PyAny>) -> Result<serde_json::Value, String> {
    let laps_data: serde_json::Value = crate::pyconv::FromPy::from_py(&laps_data)?;
    let out = port::parse_activity_charts(laps_data)?;
    Ok(out)
}

/// `parse_activity_charts`.
#[pyfunction]
#[pyo3(name = "parse_activity_charts", signature = (laps_data))]
fn parse_activity_charts(py: Python<'_>, laps_data: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    parse_activity_charts_inner(laps_data)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn parse_activity_route_inner(
    laps_data: Bound<'_, PyAny>,
    points: Option<i64>,
) -> Result<Option<serde_json::Value>, String> {
    let laps_data: serde_json::Value = crate::pyconv::FromPy::from_py(&laps_data)?;
    let out = port::parse_activity_route(laps_data, points)?;
    Ok(out)
}

/// `parse_activity_route`.
#[pyfunction]
#[pyo3(name = "parse_activity_route", signature = (laps_data, points=300))]
fn parse_activity_route(
    py: Python<'_>,
    laps_data: Bound<'_, PyAny>,
    points: Option<i64>,
) -> PyResult<Py<PyAny>> {
    parse_activity_route_inner(laps_data, points)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

fn safe_json_loads_inner(raw: Option<String>) -> Result<serde_json::Value, String> {
    let out = port::safe_json_loads(raw)?;
    Ok(out)
}

/// `safe_json_loads`.
#[pyfunction]
#[pyo3(name = "safe_json_loads", signature = (raw))]
fn safe_json_loads(py: Python<'_>, raw: Option<String>) -> PyResult<Py<PyAny>> {
    safe_json_loads_inner(raw)
        .map_err(error)
        .and_then(|v| crate::pyconv::ToPy::to_py(&v, py))
}

#[pymodule]
#[pyo3(name = "_native")]
fn native_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(parse_activity_charts, m)?)?;
    m.add_function(wrap_pyfunction!(parse_activity_route, m)?)?;
    m.add_function(wrap_pyfunction!(safe_json_loads, m)?)?;
    Ok(())
}
