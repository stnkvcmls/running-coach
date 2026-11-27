# Port rules

Behavior the port must keep exactly, learned from corrections. Every agent prompt rust-anything writes includes these rules. Edit them by hand, or add one with `rust-anything rules --add`.

- Python round() is banker's rounding (half to even); use f64::round_ties_even, never f64::round, wherever the original calls round().
- A function that returns a Python dataclass returns {"$object": "<Class>", "attrs": {...}}, and an int beyond 2^53-1 travels as {"$int": "<digits>"}; ints Python keeps exactly beyond i64 need exact digit arithmetic, not f64 or i64.
- A parameter that the source treats as optional-by-default (default value or None) is Option<T> in port.rs, because the harness passes None for an omitted argument; the signature text in port.rs is copied verbatim into lib.rs, so write serde_json::Value fully qualified.
