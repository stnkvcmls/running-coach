//! `generate_pacing_strategy` (`app/pacing.py:109`), copied from the finished reference port
//! `rust/pacing-rs/src/port.rs` with plain floats instead of the bridge's value types.

use crate::routes::plan::pyparse::round_n;
use crate::routes::plan::weather::heat_pace_adjustment;

const MILE_IN_METERS: f64 = 1609.344;

#[derive(Clone, Debug, PartialEq)]
pub struct Split {
    pub number: i64,
    pub distance_m: f64,
    pub cumulative_distance_m: f64,
    pub target_pace_min_km: f64,
    pub split_time_sec: f64,
    pub cumulative_time_sec: f64,
}

#[derive(Debug)]
pub struct Plan {
    pub target_time_sec: f64,
    pub target_pace_min_km: f64,
    pub splits: Vec<Split>,
    pub conditions_penalty_pct: Option<f64>,
    pub adjusted_target_time_sec: Option<f64>,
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

fn split_time(pace_min_km: f64, dist_m: f64) -> f64 {
    dist_m / 1000.0 * pace_min_km * 60.0
}

fn pace_for(negative_split: bool, overall_pace: f64, i: i64, n: i64) -> f64 {
    if negative_split {
        overall_pace * if i < n.div_euclid(2) { 1.02 } else { 0.98 }
    } else {
        overall_pace
    }
}

fn build_splits(distance_m: f64, split_dist_m: f64, negative_split: bool, overall_pace: f64) -> Vec<Split> {
    let n_full = py_floordiv(distance_m, split_dist_m) as i64;
    let remainder_m = distance_m - n_full as f64 * split_dist_m;
    let n_total = n_full + i64::from(remainder_m > 0.5);
    let mut splits = Vec::new();
    let (mut cumulative_time, mut cumulative_dist) = (0.0_f64, 0.0_f64);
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
    splits
}

/// `_apply_conditions_factor`: scale each split's pace and time, recomputing the running time.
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

impl Plan {
    /// Starlette dumps JSON with `allow_nan=False`: a plan holding inf/NaN becomes a 500.
    pub fn is_finite(&self) -> bool {
        let head = [self.target_time_sec, self.target_pace_min_km];
        head.iter().chain(self.conditions_penalty_pct.iter()).chain(self.adjusted_target_time_sec.iter()).all(|v| v.is_finite())
            && self.splits.iter().all(|s| {
                [s.distance_m, s.cumulative_distance_m, s.target_pace_min_km, s.split_time_sec, s.cumulative_time_sec]
                    .iter()
                    .all(|v| v.is_finite())
            })
    }
}

/// `generate_pacing_strategy`; `Err` is the `ValueError` the route lets escape as a 500.
pub fn generate(
    distance_m: f64,
    target_time_sec: f64,
    negative_split: bool,
    mile: bool,
    expected_temp_c: Option<f64>,
    expected_dew_point_c: Option<f64>,
) -> Result<Plan, &'static str> {
    if distance_m <= 0.0 || target_time_sec <= 0.0 {
        return Err("distance_m and target_time_sec must be positive");
    }
    let split_dist_m = if mile { MILE_IN_METERS } else { 1000.0 };
    let overall_pace = (target_time_sec / distance_m) * 1000.0 / 60.0;
    let mut splits = build_splits(distance_m, split_dist_m, negative_split, overall_pace);
    let (mut penalty, mut adjusted) = (None, None);
    if expected_temp_c.is_some() || expected_dew_point_c.is_some() {
        let (factor, pct) = heat_pace_adjustment(expected_temp_c, expected_dew_point_c);
        splits = apply_conditions_factor(splits, factor);
        penalty = Some(pct);
        adjusted = Some(round_n(target_time_sec * factor, 1));
    }
    Ok(Plan {
        target_time_sec,
        target_pace_min_km: round_n(overall_pace, 3),
        splits,
        conditions_penalty_pct: penalty,
        adjusted_target_time_sec: adjusted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floordiv_follows_cpython() {
        assert_eq!(py_floordiv(5000.0, 1000.0), 5.0);
        assert_eq!(py_floordiv(42195.0, 1609.344), 26.0);
    }

    #[test]
    fn even_5k_has_five_equal_splits() {
        let p = generate(5000.0, 1200.0, false, false, None, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p.splits.len(), 5);
        assert_eq!(p.target_pace_min_km, 4.0);
        assert_eq!(p.splits[4].cumulative_time_sec, 1200.0);
    }

    #[test]
    fn marathon_has_a_remainder_split() {
        let p = generate(42195.0, 12600.0, false, false, None, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p.splits.len(), 43);
        assert_eq!(p.splits[42].distance_m, 195.0);
    }

    #[test]
    fn negative_split_is_slower_then_faster() {
        let p = generate(10000.0, 3000.0, true, false, None, None).unwrap_or_else(|e| panic!("{e}"));
        assert!(p.splits[0].target_pace_min_km > p.splits[9].target_pace_min_km);
    }

    #[test]
    fn mile_splits_and_heat_factor() {
        let p = generate(10000.0, 2400.0, false, true, Some(30.0), Some(20.0)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(p.splits.len(), 7); // 6 full miles + 343.4 m
        assert_eq!(p.conditions_penalty_pct, Some(14.0));
        assert_eq!(p.adjusted_target_time_sec, Some(2736.0));
    }

    #[test]
    fn rejects_non_positive() {
        assert!(generate(0.0, 1.0, false, false, None, None).is_err());
        assert!(generate(1.0, -1.0, false, false, None, None).is_err());
    }
}
