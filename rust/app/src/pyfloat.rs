//! Python's `repr(float)`: the one copy the whole front door uses (JSON bodies echoed in 422 answers, `json.dumps`
//! of responses, prompt text, `str()` of values).
//!
//! The shortest digits that round-trip (Rust's `{:e}` gives the same digits as CPython's `repr`), written in fixed
//! notation for `1e-4 <= |x| < 1e16` and as `d.ddde+XX` / `de-XX` (at least two exponent digits) outside it. `-0.0`
//! keeps its sign; NaN and the infinities print as Python's `repr` does (`nan`, `inf`, `-inf`), though `json.dumps`
//! would write `NaN`/`Infinity` there, so callers that serialise JSON check finiteness first.
//!
//! The library target (`lib.rs`) includes this file by path, like `clock` and `fmt`, so it must stay dependency-free.

pub fn repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if x == 0.0 {
        return format!("{sign}0.0");
    }
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let body = if (-4..16).contains(&exp) {
        let decpt = exp + 1; // digits before the decimal point (<= 0: leading zeros after it)
        if decpt <= 0 {
            format!("0.{}{digits}", "0".repeat(decpt.unsigned_abs() as usize))
        } else if digits.len() as i32 <= decpt {
            format!("{digits}{}.0", "0".repeat((decpt - digits.len() as i32) as usize))
        } else {
            let (int, frac) = digits.split_at(decpt as usize);
            format!("{int}.{frac}")
        }
    } else {
        let (first, rest) = digits.split_at(1);
        let frac = if rest.is_empty() { String::new() } else { format!(".{rest}") };
        format!("{first}{frac}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
    };
    format!("{sign}{body}")
}

#[cfg(test)]
mod tests {
    use super::repr;

    #[test]
    fn matches_cpython() {
        for (x, want) in [
            (1.0, "1.0"),
            (0.5, "0.5"),
            (-2.5, "-2.5"),
            (68.0, "68.0"),
            (100.0, "100.0"),
            (0.1 + 0.2, "0.30000000000000004"),
            (9500.0, "9500.0"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (9_999_999_999_999_998.0, "9999999999999998.0"),
            (1.5e20, "1.5e+20"),
            (1e22, "1e+22"),
            (1e300, "1e+300"),
            (0.0001, "0.0001"),
            (0.00012, "0.00012"),
            (0.00001, "1e-05"),
            (1.23e-7, "1.23e-07"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (123456.789, "123456.789"),
            (f64::NAN, "nan"),
            (f64::INFINITY, "inf"),
            (f64::NEG_INFINITY, "-inf"),
        ] {
            assert_eq!(repr(x), want, "repr({x:e})");
        }
    }
}
