//! The Rust port of `app/nutrition.py`.
//!
//! Python's `round()` is banker's rounding (see rust/RULES.md), returns an arbitrary-precision
//! int, and raises for NaN and infinity. `PyInt` keeps the exact decimal digits so absurdly
//! large inputs give the same integers Python does.

#![forbid(unsafe_code)]

use crate::pynum::Num;
use serde_json::{Value, json};

const DEFAULT_WEIGHT_KG: f64 = 70.0;
const FLUID_ML_PER_KG_PER_HOUR: f64 = 6.5;
const HEAT_FLUID_BUMP: f64 = 1.15;
const RACE_CARB_BUMP_G: i64 = 15;
/// Largest integer a JSON number carries exactly; bigger ints travel as `{"$int": "digits"}`.
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

/// A non-negative Python int, kept as exact decimal digits (no leading zeros).
#[derive(Clone, Debug, PartialEq)]
struct PyInt(String);

impl PyInt {
    fn from_u64(n: u64) -> Self {
        Self(n.to_string())
    }

    /// `n * m` for a small multiplier, digit by digit.
    fn mul_small(&self, m: u32) -> Self {
        let mut carry: u64 = 0;
        let mut out: Vec<u8> = Vec::with_capacity(self.0.len() + 10);
        for d in self.0.bytes().rev() {
            let v = u64::from(d - b'0') * u64::from(m) + carry;
            out.push(b'0' + (v % 10) as u8);
            carry = v / 10;
        }
        while carry > 0 {
            out.push(b'0' + (carry % 10) as u8);
            carry /= 10;
        }
        while out.len() > 1 && out.last() == Some(&b'0') {
            out.pop();
        }
        out.reverse();
        // INFALLIBLE: every byte pushed above is an ASCII digit.
        Self(String::from_utf8(out).unwrap_or_else(|_| "0".to_string()))
    }

    /// Python's `float(int)`: correctly rounded, `OverflowError` past the float range.
    fn to_f64(&self) -> Result<f64, String> {
        match self.0.parse::<f64>() {
            Ok(f) if f.is_finite() => Ok(f),
            _ => Err("OverflowError: int too large to convert to float".to_string()),
        }
    }

    /// A JSON number when exact, else the `$int` wrapper the bridge decodes to a Python int.
    fn json(&self) -> Value {
        match self.0.parse::<u64>() {
            Ok(n) if n <= MAX_SAFE_INT => json!(n),
            _ => json!({ "$int": self.0 }),
        }
    }
}

impl std::fmt::Display for PyInt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Python's `round(x)` for a float: half to even, exact big ints, and the same errors for NaN
/// and infinity. Inputs here are never negative.
fn py_round(x: f64) -> Result<PyInt, String> {
    if x.is_nan() {
        return Err("ValueError: cannot convert float NaN to integer".to_string());
    }
    if x.is_infinite() {
        return Err("OverflowError: cannot convert float infinity to integer".to_string());
    }
    let r = x.round_ties_even();
    if r == 0.0 {
        return Ok(PyInt::from_u64(0));
    }
    // `{:.0}` prints the exact decimal expansion of the (integral) float.
    Ok(PyInt(format!("{r:.0}")))
}

fn carbs_g_per_hour(duration_sec: f64, intensity: Option<&str>) -> i64 {
    let hours = duration_sec / 3600.0;
    let base = if hours < 1.5 {
        30
    } else if hours < 2.5 {
        60
    } else {
        90
    };
    if intensity == Some("race") {
        base + RACE_CARB_BUMP_G
    } else {
        base
    }
}

fn fluid_ml_per_hour(weight_kg: Option<f64>, heat_stress: bool) -> Result<PyInt, String> {
    // `weight_kg if weight_kg and weight_kg > 0 else default`: zero and negatives (and NaN,
    // which is truthy but not > 0) fall back to the default.
    let weight = match weight_kg {
        Some(w) if w > 0.0 => w,
        _ => DEFAULT_WEIGHT_KG,
    };
    let mut fluid = FLUID_ML_PER_KG_PER_HOUR * weight;
    if heat_stress {
        fluid *= HEAT_FLUID_BUMP;
    }
    Ok(py_round(fluid / 25.0)?.mul_small(25))
}

fn format_duration(duration_sec: f64) -> Result<String, String> {
    let total_min = py_round(duration_sec / 60.0)?;
    // `divmod(total_min, 60)` on a non-negative int, done on the digits so huge values work.
    let (hours, minutes) = divmod_60(&total_min.0);
    Ok(if hours != "0" && minutes != 0 {
        format!("{hours}h{minutes:02}m")
    } else if hours != "0" {
        format!("{hours}h")
    } else {
        format!("{minutes}m")
    })
}

/// Long division of a decimal string by 60: (quotient digits, remainder).
fn divmod_60(digits: &str) -> (String, u32) {
    let mut rem: u32 = 0;
    let mut quotient = String::with_capacity(digits.len());
    for d in digits.bytes() {
        let cur = rem * 10 + u32::from(d - b'0');
        quotient.push(char::from(b'0' + (cur / 60) as u8));
        rem = cur % 60;
    }
    let trimmed = quotient.trim_start_matches('0');
    (
        if trimmed.is_empty() {
            "0".to_string()
        } else {
            trimmed.to_string()
        },
        rem,
    )
}

/// Port of `compute_fuelling_guidance` (`app/nutrition.py:67`).
///
/// `intensity` defaults to `"long"` in the source; `None` behaves the same (only `"race"`
/// changes anything).
///
/// `weight_kg` defaults to `None` in the source.
///
/// `heat_stress` defaults to `False` in the source.
pub fn compute_fuelling_guidance(
    duration_sec: Option<Num>,
    intensity: Option<String>,
    weight_kg: Option<f64>,
    heat_stress: bool,
) -> Result<Option<serde_json::Value>, String> {
    // `duration_sec is None or duration_sec < 3600`
    let Some(duration_sec) = duration_sec else {
        return Ok(None);
    };
    let secs = duration_sec.f();
    if secs < 3600.0 {
        return Ok(None);
    }

    let hours = secs / 3600.0;
    let carbs_per_hour = carbs_g_per_hour(secs, intensity.as_deref());
    let fluid_per_hour = fluid_ml_per_hour(weight_kg, heat_stress)?;
    let total_carbs = py_round(carbs_per_hour as f64 * hours)?;
    let total_fluid = py_round(fluid_per_hour.to_f64()? * hours / 25.0)?.mul_small(25);

    let mut note = format!(
        "~{carbs_per_hour} g carbs/hr and ~{fluid_per_hour} ml fluid/hr over this {} effort",
        format_duration(secs)?
    );
    if heat_stress {
        note.push_str(" \u{2014} recent heat means extra fluid");
    }

    // `duration_sec` comes back exactly as passed (an int stays an int).
    let duration = match duration_sec {
        Num::Int(i) => json!(i),
        Num::Float(f) => json!(f),
    };
    // A `FuellingGuidance` dataclass instance: the bridge rebuilds it from this shape.
    Ok(Some(json!({
        "$object": "FuellingGuidance",
        "attrs": {
            "duration_sec": duration,
            "carbs_g_per_hour": carbs_per_hour,
            "fluid_ml_per_hour": fluid_per_hour.json(),
            "total_carbs_g": total_carbs.json(),
            "total_fluid_ml": total_fluid.json(),
            "note": note,
        },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guidance(secs: i64, intensity: &str, weight: Option<f64>, heat: bool) -> Value {
        compute_fuelling_guidance(Some(Num::Int(secs)), Some(intensity.into()), weight, heat)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn too_short_or_missing_is_none() {
        assert_eq!(
            compute_fuelling_guidance(Some(Num::Int(3599)), None, None, false),
            Ok(None)
        );
        assert_eq!(compute_fuelling_guidance(None, None, None, false), Ok(None));
    }

    #[test]
    fn round_is_half_to_even() {
        assert_eq!(py_round(0.5), Ok(PyInt("0".into())));
        assert_eq!(py_round(1.5), Ok(PyInt("2".into())));
        assert_eq!(py_round(2.5), Ok(PyInt("2".into())));
    }

    #[test]
    fn nan_and_infinity_raise() {
        assert!(py_round(f64::NAN).unwrap_err().starts_with("ValueError"));
        assert!(
            py_round(f64::INFINITY)
                .unwrap_err()
                .starts_with("OverflowError")
        );
    }

    #[test]
    fn big_ints_are_exact() {
        // 1e21 is an exact float; times 25 must not lose digits.
        assert_eq!(
            py_round(1e21).unwrap().mul_small(25).0,
            "25000000000000000000000"
        );
        assert_eq!(
            PyInt("123456789012345678901234567890".into())
                .mul_small(25)
                .0,
            "3086419725308641972530864197250"
        );
    }

    #[test]
    fn durations_format_like_python() {
        assert_eq!(format_duration(5400.0).as_deref(), Ok("1h30m"));
        assert_eq!(format_duration(7200.0).as_deref(), Ok("2h"));
        assert_eq!(format_duration(3629.0).as_deref(), Ok("1h"));
        assert_eq!(divmod_60("3600"), ("60".to_string(), 0));
        assert_eq!(divmod_60("59"), ("0".to_string(), 59));
    }

    #[test]
    fn race_intensity_adds_carbs() {
        let v = guidance(7200, "race", Some(70.0), false);
        assert_eq!(v["attrs"]["carbs_g_per_hour"], 75);
        assert_eq!(v["attrs"]["duration_sec"], 7200);
    }

    #[test]
    fn heat_adds_fluid_and_a_note() {
        let v = guidance(7200, "long", Some(70.0), true);
        assert_eq!(v["attrs"]["fluid_ml_per_hour"], 525);
        assert!(
            v["attrs"]["note"]
                .as_str()
                .unwrap()
                .ends_with("extra fluid")
        );
    }
}
