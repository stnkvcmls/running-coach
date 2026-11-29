//! The Rust port of `app/utils.py`.
//!
//! `calculate_age` and `local_today` (dates, the clock) stay in Python. Python semantics kept
//! here: `json.loads` accepts NaN/Infinity, keeps ints exactly and lets the last duplicate key
//! win; `round(x, 2)` is half-to-even; `round(x)` of a float is an exact int; NaN comparisons are
//! false; `isinstance(x, (int, float))` is true for bools; junk argument types fail the way the
//! original's own operations do (`.get` on a non-dict, `len()` of a non-sequence, ...). Tuples,
//! sets and bytes (rare in decoded JSON) are treated as dicts, which only changes junk errors.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};
use std::collections::HashMap;

const GRADE_CLAMP: f64 = 0.30;
const GRADE_WINDOW_M: f64 = 20.0;
const FLAT_COST: f64 = 3.6;
/// CPython's nesting limit for the JSON scanner in the recording environment.
const MAX_DEPTH: usize = 2998;
const SERIES: [(&str, &str, &str, &str); 11] = [
    ("heart_rate", "directHeartRate", "Heart Rate", "bpm"),
    ("elevation", "directElevation", "Elevation", "m"),
    ("pace", "directSpeed", "Pace", "min/km"),
    ("cadence", "directRunCadence", "Cadence", "spm"),
    ("power", "directPower", "Power", "W"),
    ("gct", "directGroundContactTime", "GCT", "ms"),
    ("vert_osc", "directVerticalOscillation", "Vert. Osc.", "cm"),
    ("vert_ratio", "directVerticalRatio", "Vert. Ratio", "%"),
    ("stride", "directStrideLength", "Stride", "m"),
    ("perf_cond", "directPerformanceCondition", "Perf. Cond.", ""),
    ("stamina", "directCurrentStamina", "Stamina", "%"),
];
static EMPTY: Value = Value::Array(Vec::new());

// ---- Python value helpers -------------------------------------------------------------------

/// A float as the JSON the bridge decodes back to a Python float (NaN, inf and -0 are markers).
fn fnum(x: f64) -> Value {
    if x.is_nan() {
        json!({"$num": "NaN"})
    } else if x.is_infinite() {
        json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }}) // recorded-literal: the bridge's marker text for non-finite floats
    } else if x == 0.0 && x.is_sign_negative() {
        json!({"$num": "-0"})
    } else {
        json!(x)
    }
}

/// A Python int from its decimal digits: an int beyond i64 travels as `{"$int": digits}`.
fn int_value(digits: String) -> Value {
    digits
        .parse::<i64>()
        .map_or_else(|_| json!({"$int": digits}), |i| json!(i))
}

/// The payload of a `{"$num": ..}` / `{"$int": ..}` marker (a non-finite float / a huge int).
fn marker(v: &Value) -> Option<(&str, &str)> {
    let Value::Object(o) = v else { return None };
    let (k, x) = o.iter().next().filter(|_| o.len() == 1)?;
    Some((k.as_str(), x.as_str()?)).filter(|(k, _)| matches!(*k, "$num" | "$int"))
}

fn is_dict(v: &Value) -> bool {
    v.is_object() && marker(v).is_none()
}

/// `isinstance(v, (int, float))` and the value as a float; `None` for everything else.
fn num(v: &Value) -> Option<f64> {
    match (v, marker(v)) {
        (Value::Number(n), _) => n.as_f64(),
        (Value::Bool(b), _) => Some(f64::from(u8::from(*b))),
        (_, Some(("$num", "Infinity"))) => Some(f64::INFINITY), // recorded-literal: bridge marker text
        (_, Some(("$num", "-Infinity"))) => Some(f64::NEG_INFINITY), // recorded-literal: bridge marker text
        (_, Some(("$num", "-0"))) => Some(-0.0),
        (_, Some(("$num", _))) => Some(f64::NAN),
        (_, Some((_, digits))) => digits.parse().ok(),
        _ => None,
    }
}

/// Python's `type(v).__name__` for a decoded argument.
fn type_name(v: &Value) -> &'static str {
    match (v, marker(v)) {
        (Value::Null, _) => "NoneType",
        (Value::Bool(_), _) => "bool",
        (Value::Number(n), _) if n.is_f64() => "float",
        (Value::Number(_), _) | (_, Some(("$int", _))) => "int",
        (_, Some(_)) => "float",
        (Value::String(_), _) => "str",
        (Value::Array(_), _) => "list",
        _ => "dict",
    }
}

/// `TypeError: <msg>`, with the type of `v` in place of `{}`.
fn type_err(msg: &str, v: &Value) -> String {
    format!("TypeError: {}", msg.replace("{}", type_name(v)))
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) if marker(v).is_none() => !o.is_empty(),
        _ => num(v) != Some(0.0),
    }
}

/// `round(x, 2)`: correctly rounded, ties to even (Rust's exact formatting does the same).
fn round2(x: f64) -> f64 {
    if x.is_finite() {
        format!("{x:.2}").parse().unwrap_or(x)
    } else {
        x
    }
}

/// `iter(v)` as a list of items: list items, string characters, dict keys.
fn elems(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Array(a) => Some(a.clone()),
        Value::String(s) => Some(s.chars().map(|c| json!(c.to_string())).collect()),
        Value::Object(o) if is_dict(v) => Some(o.keys().map(|k| json!(k)).collect()),
        _ => None,
    }
}

/// `d.get(key)`: `Ok(None)` for a missing key, `AttributeError` when `d` is not a dict.
fn dict_get<'a>(d: &'a Value, key: &str) -> Result<Option<&'a Value>, String> {
    match d {
        Value::Object(o) if is_dict(d) => Ok(o.get(key)),
        _ => Err(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            type_name(d)
        )),
    }
}

/// `arr[idx] if idx < len(arr) else None`, with Python's errors for odd indexes.
fn cell(arr: &Value, idx: &Value) -> Result<Option<Value>, String> {
    let owned;
    let items: &[Value] = match arr {
        Value::Array(a) => a,
        _ => {
            owned = elems(arr).ok_or_else(|| type_err("object of type '{}' has no len()", arr))?;
            &owned
        }
    };
    let len = items.len() as f64;
    let f = num(idx)
        .ok_or_else(|| type_err("'<' not supported between instances of '{}' and 'int'", idx))?;
    if type_name(idx) == "float" && f < len {
        // the comparison passes for a float below `len`, the subscript then rejects it
        return Err("TypeError: list indices must be integers or slices, not float".to_string());
    }
    if f >= len || f.is_nan() {
        return Ok(None);
    }
    let pos = if f >= 0.0 {
        f as usize
    } else {
        items.len().wrapping_sub((-f) as usize)
    };
    let item = items
        .get(pos)
        .ok_or("IndexError: list index out of range")?;
    Ok(Some(item.clone()))
}

// ---- activity details -----------------------------------------------------------------------

type Loaded<'a> = Option<(HashMap<String, Value>, &'a Value)>;

/// The shared head of `parse_activity_charts` / `parse_activity_route`: the metric columns by
/// Garmin key and the raw rows; `None` where the source returns early (not a dict, or no
/// descriptors / metrics).
fn load(laps: &Value) -> Result<Loaded<'_>, String> {
    if !is_dict(laps) {
        return Ok(None);
    }
    let (Some(descriptors), Some(metrics)) = (
        dict_get(laps, "metricDescriptors")?,
        dict_get(laps, "activityDetailMetrics")?,
    ) else {
        return Ok(None);
    };
    if !truthy(descriptors) || !truthy(metrics) {
        return Ok(None);
    }
    let mut cols = HashMap::new();
    let items =
        elems(descriptors).ok_or_else(|| type_err("'{}' object is not iterable", descriptors))?;
    for d in items {
        let idx = dict_get(&d, "metricsIndex");
        if let (Some(Value::String(k)), Some(idx)) =
            (dict_get(&d, "key")?, idx?.filter(|i| !i.is_null()))
        {
            cols.insert(k.clone(), idx.clone());
        }
    }
    Ok(Some((cols, metrics)))
}

/// `metrics[::max(1, len(metrics) // per)]`.
fn sample(metrics: &Value, per: i64) -> Result<Vec<Value>, String> {
    let items =
        elems(metrics).ok_or_else(|| type_err("object of type '{}' has no len()", metrics))?;
    if per == 0 {
        return Err("ZeroDivisionError: integer division or modulo by zero".to_string());
    }
    let step = usize::try_from(i64::try_from(items.len()).unwrap_or(i64::MAX) / per)
        .map_or(1, |s| s.max(1));
    Ok(items.into_iter().step_by(step).collect())
}

/// One metric column over the sampled rows: `None` where the row lacks it.
fn column(rows: &[Value], idx: &Value) -> Result<Vec<Value>, String> {
    let at = |m| cell(dict_get(m, "metrics")?.unwrap_or(&EMPTY), idx);
    rows.iter()
        .map(|m| at(m).map(Option::unwrap_or_default))
        .collect()
}

/// A column that exists and holds at least one value (the source's `if any(v is not None ...)`).
fn series(
    cols: &HashMap<String, Value>,
    rows: &[Value],
    key: &str,
) -> Result<Option<Vec<Value>>, String> {
    let Some(idx) = cols.get(key) else {
        return Ok(None);
    };
    Ok(Some(column(rows, idx)?).filter(|c| c.iter().any(|v| !v.is_null())))
}

/// `round(1000 / (60 * v), 2) if v and v > 0 else None`: speed (m/s) to pace (min/km).
fn pace(v: &Value) -> Result<Value, String> {
    match num(v) {
        _ if !truthy(v) => Ok(Value::Null),
        Some(x) if x > 0.0 => Ok(fnum(round2(1000.0 / (60.0 * x)))),
        Some(_) => Ok(Value::Null),
        None => Err(type_err(
            "'>' not supported between instances of '{}' and 'int'",
            v,
        )),
    }
}

/// `round(v * 2) if v is not None else None`: Garmin's half-cadence to full cadence.
fn cadence(v: &Value) -> Result<Value, String> {
    let int = match (v, marker(v)) {
        (Value::Bool(b), _) => Some(i128::from(*b)),
        (Value::Number(n), _) => n.as_i64().map(i128::from),
        (_, Some(("$int", digits))) => digits.parse().ok(),
        _ => None,
    };
    if v.is_null() {
        return Ok(Value::Null);
    }
    if let Some(twice) = int.and_then(|i| i.checked_mul(2)) {
        return Ok(int_value(twice.to_string()));
    }
    let Some(x) = num(v).map(|x| x * 2.0) else {
        let msg = match type_name(v) {
            "dict" => "unsupported operand type(s) for *: '{}' and 'int'",
            _ => "type {} doesn't define __round__ method",
        };
        return Err(type_err(msg, v));
    };
    if x.is_nan() {
        return Err("ValueError: cannot convert float NaN to integer".to_string());
    }
    if x.is_infinite() {
        return Err("OverflowError: cannot convert float infinity to integer".to_string());
    }
    // `{:.0}` prints a float's exact integer value, however large (an int beyond i128 lands here)
    Ok(int_value(format!("{:.0}", x.round_ties_even())))
}

/// Port of `minetti_factor` (`app/streams.py:180`); NaN loses both clamps and lands on a bound.
fn minetti_factor(grade: f64) -> f64 {
    let pick = |keep: bool, a: f64, b: f64| if keep { a } else { b };
    let i = pick(grade < GRADE_CLAMP, grade, GRADE_CLAMP);
    let i = pick(i > -GRADE_CLAMP, i, -GRADE_CLAMP);
    let cost = 155.4 * i.powf(5.0) - 30.4 * i.powf(4.0) - 43.3 * i.powf(3.0)
        + 46.3 * i.powf(2.0)
        + 19.5 * i
        + 3.6;
    pick(cost / FLAT_COST > 0.1, cost / FLAT_COST, 0.1)
}

/// Port of `grade_adjusted_speed` (`app/streams.py:195`) over raw cells (the three columns have
/// the length of the sampled rows, so the source's empty-list early return never applies).
/// A non-numeric elevation, distance or speed cell is an approximation: the source fails only
/// when its arithmetic reaches the cell, here it fails on sight.
fn gap_speed(speed: &[Value], elev: &[Value], dist: &[Value]) -> Result<Vec<Value>, String> {
    let n = |v: &Value| num(v).ok_or_else(|| type_err("unsupported operand type(s): '{}'", v));
    let mut out = speed.to_vec();
    let mut valid: Vec<(f64, f64)> = Vec::new();
    let mut reach = 0; // the source's `ptr + 1`
    for (i, (e, d)) in elev.iter().zip(dist).enumerate() {
        if e.is_null() || d.is_null() {
            continue;
        }
        let (ei, di) = (n(e)?, n(d)?);
        while valid.get(reach).is_some_and(|v| di - v.0 >= GRADE_WINDOW_M) {
            reach += 1;
        }
        let from = reach.checked_sub(1).and_then(|p| valid.get(p));
        if let (Some(s), Some(&(d0, e0))) = (speed.get(i).filter(|s| !s.is_null()), from)
            && di - d0 >= GRADE_WINDOW_M
        {
            out[i] = fnum(n(s)? * minetti_factor((ei - e0) / (di - d0)));
        }
        valid.push((di, ei));
    }
    Ok(out)
}

/// Port of `parse_activity_charts` (`app/utils.py:60`).
pub fn parse_activity_charts(laps_data: serde_json::Value) -> Result<serde_json::Value, String> {
    let Some((cols, metrics)) = load(&laps_data)? else {
        return Ok(json!({}));
    };
    let sampled = sample(metrics, 200)?;
    let mut charts = Vec::new();
    for (key, garmin, label, unit) in SERIES {
        if let Some(values) = series(&cols, &sampled, garmin)? {
            charts.push((key, label, unit, values));
        }
    }
    for (key, _, _, data) in &mut charts {
        let conv = |v: &Value| if *key == "pace" { pace(v) } else { cadence(v) };
        if matches!(*key, "pace" | "cadence") {
            *data = data.iter().map(conv).collect::<Result<_, _>>()?;
        }
    }
    let [s, e, d] = ["directSpeed", "directElevation", "sumDistance"].map(|k| cols.get(k));
    if let (Some(s), Some(e), Some(d)) = (s, e, d) {
        let gap = gap_speed(
            &column(&sampled, s)?,
            &column(&sampled, e)?,
            &column(&sampled, d)?,
        )?;
        let gap_pace = gap.iter().map(pace).collect::<Result<Vec<_>, _>>()?;
        if gap_pace.iter().any(|v| !v.is_null()) {
            charts.push(("gap_pace", "GAP", "min/km", gap_pace));
        }
    }
    let object = |(k, label, unit, data): (&str, &str, &str, Vec<Value>)| {
        (
            k.to_string(),
            json!({"label": label, "unit": unit, "data": data}),
        )
    };
    Ok(Value::Object(charts.into_iter().map(object).collect()))
}

/// Port of `parse_activity_route` (`app/utils.py:145`).
///
/// `points` defaults to `300` in the source.
pub fn parse_activity_route(
    laps_data: serde_json::Value,
    points: Option<i64>,
) -> Result<Option<serde_json::Value>, String> {
    let Some((cols, metrics)) = load(&laps_data)? else {
        return Ok(None);
    };
    let (Some(lat), Some(lng)) = (cols.get("directLatitude"), cols.get("directLongitude")) else {
        return Ok(None);
    };
    let sampled = sample(metrics, points.unwrap_or(300))?;
    let (lats, lngs) = (column(&sampled, lat)?, column(&sampled, lng)?);
    let both = |(a, b): (&Value, &Value)| {
        if num(a).is_some() && num(b).is_some() {
            json!([a, b])
        } else {
            Value::Null
        }
    };
    let route: Vec<Value> = lats.iter().zip(&lngs).map(both).collect();
    if route.iter().all(Value::is_null) {
        return Ok(None);
    }
    let pace_col = series(&cols, &sampled, "directSpeed")?
        .map(|s| s.iter().map(pace).collect::<Result<Vec<_>, _>>())
        .transpose()?;
    Ok(Some(json!({
        "points": route,
        "hr": series(&cols, &sampled, "directHeartRate")?,
        "pace": pace_col,
        "power": series(&cols, &sampled, "directPower")?,
        "elevation": series(&cols, &sampled, "directElevation")?,
    })))
}

// ---- safe_json_loads ------------------------------------------------------------------------

/// `Err(None)` is a `JSONDecodeError` (the source swallows it); `Err(Some(e))` another exception.
type R<T> = Result<T, Option<String>>;

/// `json.loads` over the not-yet-consumed rest of the text.
struct Parser<'a> {
    s: &'a str,
    depth: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        self.s = self.s.trim_start_matches([' ', '\t', '\n', '\r']);
    }

    fn eat(&mut self, lit: &str) -> bool {
        self.s.strip_prefix(lit).map(|r| self.s = r).is_some()
    }

    fn hex4(&mut self) -> Option<u32> {
        let h = self
            .s
            .get(..4)
            .filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()))?;
        self.s = &self.s[4..];
        u32::from_str_radix(h, 16).ok()
    }

    fn string(&mut self) -> R<String> {
        self.s = &self.s[1..];
        let mut out = String::new();
        loop {
            let end = self.s.find(['"', '\\']).ok_or(None)?;
            if self.s[..end].contains(|c: char| c < ' ') {
                return Err(None); // a raw control character
            }
            out.push_str(&self.s[..end]);
            let quote = self.s[end..].starts_with('"');
            self.s = &self.s[end + 1..];
            if quote {
                return Ok(out);
            }
            let e = self.s.chars().next().ok_or(None)?;
            self.s = &self.s[e.len_utf8()..];
            out.push(if e == 'u' {
                let hi = self.hex4().ok_or(None)?;
                let rest = self.s;
                let lo = (0xd800..0xdc00)
                    .contains(&hi)
                    .then(|| self.eat("\\u").then(|| self.hex4()))
                    .flatten()
                    .flatten();
                match lo.filter(|l| (0xdc00..0xe000).contains(l)) {
                    // A lone surrogate has no Rust `char`: U+FFFD stands in for it.
                    Some(lo) => char::from_u32(0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00)),
                    None => {
                        self.s = rest;
                        char::from_u32(hi)
                    }
                }
                .unwrap_or('\u{fffd}')
            } else {
                let at = "\"\\/bfnrt".find(e).ok_or(None)?;
                char::from(b"\"\\/\x08\x0c\n\r\t"[at])
            });
        }
    }

    /// `-?(0|[1-9]\d*)(\.\d+)?([eE][-+]?\d+)?`; whatever follows a partial match is left for the caller to reject.
    fn number(&mut self) -> R<Value> {
        let b = self.s.as_bytes();
        let digits = |from: usize| {
            b.get(from..)
                .map_or(0, |r| r.iter().take_while(|c| c.is_ascii_digit()).count())
        };
        let mut i = usize::from(b.first() == Some(&b'-'));
        let int_len = match b.get(i) {
            Some(b'0') => 1,
            Some(b'1'..=b'9') => digits(i),
            _ => return Err(None),
        };
        i += int_len;
        let mut float = false;
        if b.get(i) == Some(&b'.') && digits(i + 1) > 0 {
            i += 1 + digits(i + 1);
            float = true;
        }
        let sign = usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        if matches!(b.get(i), Some(b'e' | b'E')) && digits(i + 1 + sign) > 0 {
            i += 1 + sign + digits(i + 1 + sign);
            float = true;
        }
        let (text, rest) = self.s.split_at(i);
        self.s = rest;
        if float {
            Ok(fnum(text.parse().unwrap_or(f64::NAN)))
        } else if int_len > 4300 {
            // recorded-literal: CPython's own error text
            Err(Some(format!(
                "ValueError: Exceeds the limit (4300 digits) for integer string conversion: value has {int_len} digits; use sys.set_int_max_str_digits() to increase the limit"
            )))
        } else {
            Ok(int_value(text.to_string()))
        }
    }

    /// `[` or `{` through its closing bracket, calling `item` for each element.
    fn seq(&mut self, what: &str, close: &str, mut item: impl FnMut(&mut Self) -> R<()>) -> R<()> {
        self.depth += 1;
        if self.depth >= MAX_DEPTH {
            // recorded-literal: CPython's own error text
            return Err(Some(format!(
                "RecursionError: maximum recursion depth exceeded while decoding a JSON {what} from a unicode string"
            )));
        }
        self.s = &self.s[1..];
        self.ws();
        if !self.eat(close) {
            loop {
                item(self)?;
                self.ws();
                if self.eat(",") {
                    self.ws();
                } else if self.eat(close) {
                    break;
                } else {
                    return Err(None);
                }
            }
        }
        self.depth -= 1;
        Ok(())
    }

    fn value(&mut self) -> R<Value> {
        match self.s.bytes().next().ok_or(None)? {
            b'"' => self.string().map(Value::String),
            b'{' => {
                let mut map = Map::new();
                self.seq("object", "}", |p| {
                    if !p.s.starts_with('"') {
                        return Err(None);
                    }
                    let key = p.string()?;
                    p.ws();
                    p.s = p.s.strip_prefix(':').ok_or(None)?;
                    p.ws();
                    map.insert(key, p.value()?); // a duplicate key keeps its first position, last value
                    Ok(())
                })?;
                Ok(Value::Object(map))
            }
            b'[' => {
                let mut items = Vec::new();
                self.seq("array", "]", |p| p.value().map(|v| items.push(v)))?;
                Ok(Value::Array(items))
            }
            b'n' if self.eat("null") => Ok(Value::Null),
            b't' if self.eat("true") => Ok(json!(true)),
            b'f' if self.eat("false") => Ok(json!(false)),
            b'N' if self.eat("NaN") => Ok(fnum(f64::NAN)),
            b'I' if self.eat("Infinity") => Ok(fnum(f64::INFINITY)),
            b'-' if self.eat("-Infinity") => Ok(fnum(f64::NEG_INFINITY)),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(None),
        }
    }
}

/// `json.loads(text)`, `Err(None)` where it raises `JSONDecodeError`.
fn loads(text: &str) -> R<Value> {
    let mut p = Parser { s: text, depth: 0 };
    p.ws(); // a leading BOM is not JSON whitespace, so `value` rejects it like `json.loads`
    let v = p.value()?;
    p.ws();
    if p.s.is_empty() { Ok(v) } else { Err(None) }
}

/// Port of `safe_json_loads` (`app/utils.py:50`).
pub fn safe_json_loads(raw: Option<String>) -> Result<serde_json::Value, String> {
    let Some(raw) = raw.filter(|r| !r.is_empty()) else {
        return Ok(Value::Null);
    };
    // Nesting is bounded by `MAX_DEPTH` but each level costs stack: long inputs get a big one.
    let big = std::thread::Builder::new().stack_size(64 << 20);
    let parsed = if raw.len() < 512 {
        loads(&raw)
    } else {
        std::thread::scope(|s| {
            big.spawn_scoped(s, || loads(&raw))
                .ok()
                .and_then(|h| h.join().ok())
        })
        .unwrap_or_else(|| loads(&raw))
    };
    parsed.or_else(|e| e.map_or(Ok(Value::Null), Err))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Value {
        safe_json_loads(Some(s.into())).unwrap_or(json!("raised"))
    }

    fn doc(keys: &[&str], rows: Value) -> Value {
        let desc = |(i, k)| json!({"key": k, "metricsIndex": i});
        let ds: Vec<Value> = keys.iter().enumerate().map(desc).collect();
        let row = |m: &Value| json!({"metrics": m});
        let rows: Vec<Value> = rows
            .as_array()
            .iter()
            .flat_map(|r| r.iter().map(row))
            .collect();
        json!({"metricDescriptors": ds, "activityDetailMetrics": rows})
    }

    #[test]
    fn json_matches_python() {
        let nums = json!([{"$num": "-Infinity"}, {"$num": "NaN"}, {"$num": "Infinity"}]);
        assert_eq!(text("[-Infinity, NaN, 1e999]"), nums);
        assert_eq!(text("[-0.0, -0]"), json!([{"$num": "-0"}, 0]));
        let big = "123456789012345678901234567890";
        assert_eq!(text(big), json!({"$int": big}));
        assert!(text("1.0").is_f64() && text("1").is_i64());
        let dup = text(r#"{"b": 1, "a": 2, "b": 3}"#);
        assert_eq!(dup.to_string(), r#"{"b":3,"a":2}"#);
        let escapes = format!(r#" ["{0}u00e9{0}ud83d{0}ude00"]"#, '\\');
        assert_eq!(text(&escapes), json!(["é😀"]));
        let bad = "|{'a': 1}|[1,]|{\"a\":1,}|01|1.|-|\u{feff}1|\"a\tb\"|[1] x";
        for case in bad.split('|') {
            assert_eq!(text(case), Value::Null, "{case:?}");
        }
        assert_eq!(safe_json_loads(None), Ok(Value::Null));
    }

    #[test]
    fn json_python_exceptions_propagate() {
        let long_int = safe_json_loads(Some("9".repeat(4301)));
        assert!(long_int.is_err_and(|e| e.starts_with("ValueError: Exceeds")));
        assert!(text(&"9".repeat(4300)).is_object());
        let deep = safe_json_loads(Some("[".repeat(MAX_DEPTH + 5)));
        assert!(deep.is_err_and(|e| e.starts_with("RecursionError")));
    }

    #[test]
    fn charts_convert_pace_cadence_and_reject_junk() {
        let rows = json!([[2.5, 85, null], [0, 90.5, null], [null, null, null]]);
        let keys = ["directSpeed", "directRunCadence", "directHeartRate"];
        let out = parse_activity_charts(doc(&keys, rows)).unwrap_or_default();
        assert_eq!(out["pace"]["data"], json!([6.67, null, null]));
        assert_eq!(out["cadence"]["data"], json!([170, 181, null]));
        assert!(out.get("heart_rate").is_none());
        assert_eq!(parse_activity_charts(json!([1])), Ok(json!({})));
        let junk = json!({"metricDescriptors": [1], "activityDetailMetrics": [1]});
        let err = parse_activity_charts(junk).err().unwrap_or_default();
        assert!(err.starts_with("AttributeError: 'int'"));
        let mut d = doc(&["directHeartRate"], json!([[1], [2]]));
        d["metricDescriptors"][0]["metricsIndex"] = json!(-3);
        let err = parse_activity_charts(d).err().unwrap_or_default();
        assert_eq!(err, "IndexError: list index out of range");
    }

    #[test]
    fn cadence_is_an_exact_half_even_int() {
        assert_eq!(cadence(&json!(0.25)), Ok(json!(0)));
        assert_eq!(cadence(&json!(0.75)), Ok(json!(2)));
        let big = json!({"$int": "10000000000000000000000000"});
        assert_eq!(
            cadence(&big),
            Ok(json!({"$int": "20000000000000000000000000"}))
        );
        assert!(cadence(&fnum(f64::NAN)).is_err_and(|e| e.starts_with("ValueError")));
        assert!(cadence(&json!("ab")).is_err_and(|e| e.contains("__round__")));
    }

    #[test]
    fn gap_pace_uses_a_twenty_metre_window() {
        let rows = json!([[3.0, 0.0, 0.0], [3.0, 0.5, 10.0], [3.0, 2.0, 20.0]]);
        let keys = ["directSpeed", "directElevation", "sumDistance"];
        let out = parse_activity_charts(doc(&keys, rows)).unwrap_or_default();
        let (gap, flat) = (&out["gap_pace"]["data"], &out["pace"]["data"]);
        assert_eq!((&gap[0], &gap[1]), (&flat[0], &flat[1]));
        assert_ne!(gap[2], flat[2]);
    }

    #[test]
    fn route_needs_gps_and_samples() {
        let keys = ["directLatitude", "directLongitude", "directSpeed"];
        let d = doc(&keys, json!([[40.0, -3.0, 2.5], [null, -3.1, 3.0]]));
        let route = |points| parse_activity_route(d.clone(), points);
        let out = route(None).unwrap_or_default().unwrap_or_default();
        assert_eq!(out["points"], json!([[40.0, -3.0], null]));
        assert_eq!(
            (&out["pace"], &out["hr"]),
            (&json!([6.67, 5.56]), &Value::Null)
        );
        assert!(route(Some(0)).is_err_and(|e| e.starts_with("ZeroDivisionError")));
        let one = route(Some(1)).unwrap_or_default().unwrap_or_default();
        assert_eq!(one["points"].as_array().map(Vec::len), Some(1));
        let no_gps = doc(&["directHeartRate"], json!([[1]]));
        assert_eq!(parse_activity_route(no_gps, None), Ok(None));
    }
}
