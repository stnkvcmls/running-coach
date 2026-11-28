//! The AI coach (`app/coach/*.py`): prompt context, provider calls, chat, jobs, plans.
//!
//! Interface skeleton (phase 2): each submodule is owned by one port. Signatures below are the
//! contract the others code against; change one only together with its callers.

pub mod context;
pub mod providers;
