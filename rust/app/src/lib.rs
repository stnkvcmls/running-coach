//! Library target used by the integration tests (`tests/*.rs`). The application is the
//! `run_original` binary (`main.rs`); this file only re-exposes the modules a test needs, by path,
//! so the binary's module tree stays untouched. `coach/context.rs` reaches shared code through
//! `crate::clock` and `crate::fmt`, which resolve in both crates.

pub mod clock;
pub mod fmt;

/// The coach prompt context port (`app/coach/context.py`).
#[path = "coach/context.rs"]
pub mod context;

/// Python `repr(float)`, the one copy (routes, prompts and the context port all use it).

pub mod pyfloat;

/// Lax int / query-string parsing, the shared copy (see `routes/pyval.rs`).
pub mod pyquery;
