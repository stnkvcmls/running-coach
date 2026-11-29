//! The Rust port of `app/pacing.py`.
//!
//! Race-day pacing: even or negative-split per-km/mile targets, optionally scaled by a heat
//! factor. `heat_pace_adjustment` lives in `app/weather.py` (not ported yet), so a private
//! copy is kept here.

#![forbid(unsafe_code)]

use crate::pynum::Num;
use serde_json::{Value, json};

const MILE_IN_METERS: f64 = 1609.344;
const NOT_POSITIVE: &str = "distance_m and target_time_sec must be positive";

/// A float as the bridge carries it: NaN, infinities and negative zero need the `$num` shape.
fn fl(x: f64) -> Value {
    if x.is_nan() {
        json!({"$num": "NaN"})
    } else if x == f64::INFINITY {
        json!({"$num": "Infinity"}) // recorded-literal: the bridge's wire encoding of a float
    } else if x == f64::NEG_INFINITY {
        json!({"$num": "-Infinity"}) // recorded-literal: the bridge's wire encoding of a float
    } else if x == 0.0 && x.is_sign_negative() {
        json!({"$num": "-0"})
    } else {
        json!(x)
    }
}

/// An int-or-float argument passed through to the result unchanged (an int stays an int).
fn num_json(n: Num) -> Value {
    match n {
        Num::Int(i) => json!(i),
        Num::Float(f) => fl(f),
    }
}

/// Python's `round(x, n)` for a float: exact decimal rounding, ties to even. Rust's exact float
/// formatting rounds the same way, so format and parse back.
fn round_n(x: f64, n: usize) -> f64 {
    if !x.is_finite() {
        return x;
    }
    format!("{x:.n$}").parse::<f64>().unwrap_or(x)
}

/// CPython's `float.__floordiv__` (`float_divmod`), including its correction step.
fn py_floordiv(a: f64, b: f64) -> f64 {
    let mut modv = a % b;
    let mut div = (a - modv) / b;
    if modv != 0.0 {
        if (b < 0.0) != (modv < 0.0) {
            modv += b;
            div -= 1.0;
        }
    } else {
        modv = 0.0_f64.copysign(b);
    }
    let _ = modv;
    if div != 0.0 {
        let mut floordiv = div.floor();
        if div - floordiv > 0.5 {
            floordiv += 1.0;
        }
        floordiv
    } else {
        0.0_f64.copysign(a / b)
    }
}

/// `int(x)` for a float: raises for NaN and infinity.
fn py_int(x: f64) -> Result<i64, String> {
    if x.is_nan() {
        return Err("ValueError: cannot convert float NaN to integer".to_string()); // recorded-literal: CPython's own error text
    }
    if x.is_infinite() {
        return Err("OverflowError: cannot convert float infinity to integer".to_string()); // recorded-literal: CPython's own error text
    }
    Ok(x.trunc() as i64)
}

/// `repr()` of a Python `str`, as used in `{strategy!r}`.
fn str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

struct Split {
    number: i64,
    distance_m: f64,
    cumulative_distance_m: f64,
    target_pace_min_km: f64,
    split_time_sec: f64,
    cumulative_time_sec: f64,
}

impl Split {
    fn json(&self) -> Value {
        json!({
            "$object": "PacingSplit",
            "attrs": {
                "split_number": self.number,
                "split_distance_m": fl(self.distance_m),
                "cumulative_distance_m": fl(self.cumulative_distance_m),
                "target_pace_min_km": fl(self.target_pace_min_km),
                "split_time_sec": fl(self.split_time_sec),
                "cumulative_time_sec": fl(self.cumulative_time_sec),
            },
        })
    }
}

/// `dist_m / 1000.0 * pace_min_km * 60.0`
fn split_time(pace_min_km: f64, dist_m: f64) -> f64 {
    dist_m / 1000.0 * pace_min_km * 60.0
}

/// `pace_fn(i, n)`: even pace, or 2% slower in the first half and 2% faster in the second.
fn pace_for(negative_split: bool, overall_pace: f64, i: i64, n: i64) -> f64 {
    if negative_split {
        overall_pace * if i < n.div_euclid(2) { 1.02 } else { 0.98 }
    } else {
        overall_pace
    }
}

fn build_splits(
    distance_m: f64,
    split_dist_m: f64,
    negative_split: bool,
    overall_pace: f64,
) -> Result<Vec<Split>, String> {
    let n_full = py_int(py_floordiv(distance_m, split_dist_m))?;
    let remainder_m = distance_m - n_full as f64 * split_dist_m;
    let n_total = n_full + i64::from(remainder_m > 0.5);

    let mut splits = Vec::new();
    let mut cumulative_time = 0.0_f64;
    let mut cumulative_dist = 0.0_f64;

    for i in 0..n_full {
        let pace = pace_for(negative_split, overall_pace, i, n_total);
        let t = split_time(pace, split_dist_m);
        cumulative_time += t;
        cumulative_dist += split_dist_m;
        splits.push(Split {
            number: i + 1,
            distance_m: split_dist_m,
            cumulative_distance_m: round_n(cumulative_dist, 1),
            target_pace_min_km: round_n(pace, 3),
            split_time_sec: round_n(t, 1),
            cumulative_time_sec: round_n(cumulative_time, 1),
        });
    }

    if remainder_m > 0.5 {
        let pace = pace_for(negative_split, overall_pace, n_full, n_total);
        let t = split_time(pace, remainder_m);
        cumulative_time += t;
        cumulative_dist += remainder_m;
        splits.push(Split {
            number: n_full + 1,
            distance_m: round_n(remainder_m, 1),
            cumulative_distance_m: round_n(cumulative_dist, 1),
            target_pace_min_km: round_n(pace, 3),
            split_time_sec: round_n(t, 1),
            cumulative_time_sec: round_n(cumulative_time, 1),
        });
    }
    Ok(splits)
}

/// `max(0.0, x)`: `x` only when it is strictly greater (NaN gives 0.0).
fn max0(x: f64) -> f64 {
    if x > 0.0 { x } else { 0.0 }
}

/// `heat_pace_adjustment(temp_c, dew_point_c)` from `app/weather.py`: (factor, penalty_pct).
fn heat_pace_adjustment(temp_c: Option<Num>, dew_point_c: Option<Num>) -> (f64, f64) {
    let temp = temp_c.map_or(10.0, Num::f);
    let dp = dew_point_c.map_or(5.0, Num::f);
    let temp_penalty = max0((temp - 10.0) * 0.4);
    let dp_penalty = max0((dp - 10.0) * 0.6);
    let total_pct = temp_penalty + dp_penalty;
    (1.0 + total_pct / 100.0, total_pct)
}

/// Scale each split's pace and time by `factor`, recomputing the cumulative time.
fn apply_conditions_factor(splits: Vec<Split>, factor: f64) -> Vec<Split> {
    let mut cumulative_time = 0.0_f64;
    splits
        .into_iter()
        .map(|s| {
            let t = s.split_time_sec * factor;
            cumulative_time += t;
            Split {
                target_pace_min_km: round_n(s.target_pace_min_km * factor, 3),
                split_time_sec: round_n(t, 1),
                cumulative_time_sec: round_n(cumulative_time, 1),
                ..s
            }
        })
        .collect()
}

/// Port of `generate_pacing_strategy` (`app/pacing.py:109`).
///
/// `strategy` defaults to `"even"` in the source.
///
/// `split_unit` defaults to `"km"` in the source.
///
/// `predicted_time_sec` defaults to `None` in the source.
///
/// `source` defaults to `"goal"` in the source.
///
/// `expected_temp_c` defaults to `None` in the source.
///
/// `expected_dew_point_c` defaults to `None` in the source.
#[expect(clippy::too_many_arguments, reason = "mirrors the original signature")]
pub fn generate_pacing_strategy(
    distance_m: Num,
    target_time_sec: Num,
    strategy: String,
    split_unit: String,
    predicted_time_sec: Option<Num>,
    source: String,
    expected_temp_c: Option<Num>,
    expected_dew_point_c: Option<Num>,
) -> Result<serde_json::Value, String> {
    let (distance, target) = (distance_m.f(), target_time_sec.f());
    if distance <= 0.0 || target <= 0.0 {
        return Err(format!("ValueError: {NOT_POSITIVE}"));
    }
    if strategy != "even" && strategy != "negative_split" {
        return Err(format!(
            "ValueError: Unsupported pacing strategy: {}",
            str_repr(&strategy)
        ));
    }

    let split_dist_m = if split_unit == "mile" {
        MILE_IN_METERS
    } else {
        1000.0
    };
    let overall_pace = (target / distance) * 1000.0 / 60.0;

    let mut splits = build_splits(
        distance,
        split_dist_m,
        strategy == "negative_split",
        overall_pace,
    )?;

    let mut penalty_pct = Value::Null;
    let mut adjusted_target = Value::Null;
    if expected_temp_c.is_some() || expected_dew_point_c.is_some() {
        let (factor, pct) = heat_pace_adjustment(expected_temp_c, expected_dew_point_c);
        splits = apply_conditions_factor(splits, factor);
        penalty_pct = fl(pct);
        adjusted_target = fl(round_n(target * factor, 1));
    }

    Ok(json!({
        "$object": "PacingPlan",
        "attrs": {
            "distance_m": num_json(distance_m),
            "target_time_sec": num_json(target_time_sec),
            "target_pace_min_km": fl(round_n(overall_pace, 3)),
            "strategy": strategy,
            "split_unit": split_unit,
            "split_distance_m": fl(split_dist_m),
            "splits": splits.iter().map(Split::json).collect::<Vec<_>>(),
            "predicted_time_sec": predicted_time_sec.map_or(Value::Null, num_json),
            "source": source,
            "conditions_temp_c": expected_temp_c.map_or(Value::Null, num_json),
            "conditions_dew_point_c": expected_dew_point_c.map_or(Value::Null, num_json),
            "conditions_penalty_pct": penalty_pct,
            "adjusted_target_time_sec": adjusted_target,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(d: i64, t: i64, strategy: &str, unit: &str) -> Value {
        generate_pacing_strategy(
            Num::Int(d),
            Num::Int(t),
            strategy.into(),
            unit.into(),
            None,
            "goal".into(),
            None,
            None,
        )
        .unwrap_or(Value::Null)
    }

    #[test]
    fn floordiv_follows_cpython() {
        assert_eq!(py_floordiv(5000.0, 1000.0), 5.0);
        assert_eq!(py_floordiv(42195.0, 1609.344), 26.0);
        assert_eq!(py_floordiv(-1.0, 1000.0), -1.0);
        assert!(py_floordiv(f64::INFINITY, 1000.0).is_nan());
    }

    #[test]
    fn round_n_is_exact_half_even() {
        assert_eq!(round_n(0.25, 1), 0.2);
        assert_eq!(round_n(0.35, 1), 0.3); // 0.35 is below the tie in binary
        assert_eq!(round_n(2.5, 0), 2.0);
        assert!(round_n(f64::NAN, 1).is_nan());
    }

    #[test]
    fn even_5k_has_five_equal_splits() {
        let p = plan(5000, 1200, "even", "km");
        let splits = p["attrs"]["splits"].as_array().map_or(0, Vec::len);
        assert_eq!(splits, 5);
        assert_eq!(p["attrs"]["target_pace_min_km"], 4.0);
        assert_eq!(p["attrs"]["distance_m"], 5000);
    }

    #[test]
    fn marathon_has_a_remainder_split() {
        let p = plan(42195, 12600, "even", "km");
        let splits = p["attrs"]["splits"].as_array().cloned().unwrap_or_default();
        assert_eq!(splits.len(), 43);
        assert_eq!(splits[42]["attrs"]["split_distance_m"], 195.0);
    }

    #[test]
    fn negative_split_is_slower_then_faster() {
        let p = plan(10000, 3000, "negative_split", "km");
        let s = p["attrs"]["splits"].as_array().cloned().unwrap_or_default();
        assert!(
            s[0]["attrs"]["target_pace_min_km"].as_f64()
                > s[9]["attrs"]["target_pace_min_km"].as_f64()
        );
    }

    #[test]
    fn validation_errors() {
        let err = |d: i64, t: i64, s: &str| {
            generate_pacing_strategy(
                Num::Int(d),
                Num::Int(t),
                s.into(),
                "km".into(),
                None,
                "goal".into(),
                None,
                None,
            )
        };
        assert_eq!(
            err(0, 1, "even"),
            Err("ValueError: distance_m and target_time_sec must be positive".to_string())
        );
        assert_eq!(
            err(1, 1, "it's"),
            Err("ValueError: Unsupported pacing strategy: \"it's\"".to_string())
        );
        assert_eq!(
            err(1, 1, "fast"),
            Err("ValueError: Unsupported pacing strategy: 'fast'".to_string())
        );
    }

    #[test]
    fn heat_factor_scales_the_plan() {
        let (factor, pct) = heat_pace_adjustment(Some(Num::Int(30)), Some(Num::Int(20)));
        assert_eq!(pct, 14.0); // (30-10)*0.4 + (20-10)*0.6
        assert!((factor - 1.14).abs() < 1e-12);
        assert_eq!(heat_pace_adjustment(None, None), (1.0, 0.0));
    }

    #[test]
    fn repr_quotes_like_python() {
        assert_eq!(str_repr("a"), "'a'");
        assert_eq!(str_repr("a'b"), "\"a'b\"");
        assert_eq!(str_repr("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(str_repr("x\ny"), "'x\\ny'");
    }
}
