# Glossary
Terms, meaning, name in Rust. Add as units bring new terms.

| Term | Meaning | Rust |
| --- | --- | --- |
| front door | axum app owning the entry point, proxying unported routes to Python | `rust/app` |
| sidecar | Python process holding garminconnect only | `garmin-sidecar` (interface TBD) |
| unit | a rust-anything port crate | `rust/<name>-rs` |
