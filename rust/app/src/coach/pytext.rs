//! Python text helpers the AI paths need: `repr()`/`str()` of JSON-shaped values (the SDKs print
//! error bodies with them: `Error code: 429 - {'type': 'error', ...}`), `str.strip`, `round(x, 2)`.

use serde_json::Value;

use crate::routes::activities::pyval::repr_float;

/// `str(x)` of a value `json.loads` made: strings print bare, everything else as its `repr`.
pub fn str_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => repr_value(other),
    }
}

/// `repr(x)` of a value `json.loads` made (dict, list, str, int, float, bool, None).
pub fn repr_value(v: &Value) -> String {
    let mut out = String::new();
    write_repr(v, &mut out);
    out
}

fn write_repr(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("None"),
        Value::Bool(b) => out.push_str(if *b { "True" } else { "False" }),
        Value::Number(n) => match (n.is_f64(), n.as_f64()) {
            (true, Some(f)) => out.push_str(&repr_float(f)),
            _ => out.push_str(&n.to_string()),
        },
        Value::String(s) => out.push_str(&repr_str(s)),
        Value::Array(items) => {
            out.push('[');
            for (i, x) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_repr(x, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, x)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&repr_str(k));
                out.push_str(": ");
                write_repr(x, out);
            }
            out.push('}');
        }
    }
}

/// Code points `str.isprintable` rejects that Rust can name without a Unicode table: controls,
/// the separators (Zs/Zl/Zp) and the common format characters (Cf). Unassigned and private-use
/// code points are not recognised (a known approximation: they print as themselves here).
fn printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false;
    }
    !matches!(c as u32,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E
        | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0xE0001 | 0xE0020..=0xE007F
        | 0xD800..=0xDFFF | 0xE000..=0xF8FF | 0xF0000..=0x10FFFF)
}

/// `repr(str)` (CPython `unicode_repr`).
pub fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if printable(c) => out.push(c),
            c if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c if (c as u32) < 0x10000 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push(quote);
    out
}

/// `str.strip()`: Python's whitespace also covers the separators U+001C..U+001F.
pub fn strip(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// `round(x, 2)` on a float: the correctly rounded decimal, ties to even (RULES.md).
pub fn round2(x: f64) -> f64 {
    format!("{x:.2}").parse().unwrap_or(x)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn repr_matches_python() {
        let v = json!({"type": "error", "error": {"type": "api_error", "message": "it's \"x\""}, "n": [1, 2.5, null, true], "f": 1e16});
        assert_eq!(
            repr_value(&v),
            "{'type': 'error', 'error': {'type': 'api_error', 'message': 'it\\'s \"x\"'}, 'n': [1, 2.5, None, True], 'f': 1e+16}"
        );
        assert_eq!(repr_str("it's"), "\"it's\"");
        assert_eq!(repr_str("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(repr_str("tab\there\n\u{7f}é\u{200b}\u{1F600}"), "'tab\\there\\n\\x7fé\\u200b\u{1F600}'");
    }

    #[test]
    fn strip_and_round() {
        assert_eq!(strip(" \t**Summary:** x \u{1f}\n"), "**Summary:** x");
        assert_eq!(round2(10.0), 10.0);
        assert_eq!(round2(2.675), 2.67);
        assert_eq!(round2(0.125), 0.12);
        assert_eq!(round2(12.3456), 12.35);
    }
}
