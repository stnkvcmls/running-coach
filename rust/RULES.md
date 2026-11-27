# Port rules

Behavior the port must keep exactly, learned from corrections. Every agent prompt rust-anything writes includes these rules. Edit them by hand, or add one with `rust-anything rules --add`.

- Python round() is banker's rounding (half to even); use f64::round_ties_even, never f64::round, wherever the original calls round().
- A function that returns a Python dataclass returns {"$object": "<Class>", "attrs": {...}}, and an int beyond 2^53-1 travels as {"$int": "<digits>"}; ints Python keeps exactly beyond i64 need exact digit arithmetic, not f64 or i64.
- A parameter that the source treats as optional-by-default (default value or None) is Option<T> in port.rs, because the harness passes None for an omitted argument; the signature text in port.rs is copied verbatim into lib.rs, so write serde_json::Value fully qualified.
- Python min/max/clamp with NaN: max(a, min(b, x)) lands on the bound because NaN comparisons are false; port as explicit if comparisons, never f64::min/max/clamp.
- Python x**5 is powf, not powi; round(x, n) is format!("{x:.n$}") parsed back (ties to even, NaN/inf pass through); round(int, n) stays an int.
- list.sort(key=...) with NaN keys depends on timsort; use a stable sort when no NaN is present and never feed Rust sort_by an inconsistent ordering (it can panic).
- A Python dict with int keys is returned as {"$dict": [[k, v], ...]} (empty as {}); isinstance(x,(int,float)) is true for bools, and non-finite floats arrive as {"$num": ...}, so numeric checks on a serde_json::Value must handle both; int-ness of passthrough cells must be preserved.
- Generator limitation: an Option<Vec<T>> parameter with a default makes lib.rs fail to compile; type it Option<serde_json::Value> in port.rs and convert inside (see streams-rs durations_arg). An explicit None cannot be told from an omitted argument.
- Parameters the source only truth-tests or iterates (lists, dicts, configs) must be typed serde_json::Value in port.rs, not Vec<Value>: the recorded cases pass junk (dicts, bools, strings) and the original does not fail at the call boundary. Check truthiness first, then iterate like Python does (dict keys, string characters, TypeError 'X' object is not iterable).
- A gate 'literals' failure on a CPython error text the source never spells out (e.g. 'KeyError: slice(-4, None, None)') is fixed with a '// recorded-literal: CPython's own error text' comment, not by changing the message.
