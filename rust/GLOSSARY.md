# Glossary
Terms, meaning, name in Rust. Add as units bring new terms.

| Term | Meaning | Rust |
| --- | --- | --- |
| front door | (history) axum app owning the entry point, proxying unported routes to Python; since the lift (ADR-016) it is the whole server and proxies nothing | `rust/app` |
| sidecar | Python process holding garminconnect only | `garmin-sidecar` (interface TBD) |
| unit | a rust-anything port crate | `rust/<name>-rs` |
| PyInt | non-negative Python int kept as exact decimal digits, for results beyond i64 | `nutrition-rs/src/port.rs::PyInt` |
| `$object` shape | how a port returns a Python dataclass: `{"$object": "<Class>", "attrs": {...}}` | return value of ported fns |
| `$int` shape | an int beyond 2^53-1 in a JSON result: `{"$int": "<digits>"}` | `PyInt::json` |
