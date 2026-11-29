//! The AI coach (`app/coach/*.py`): prompt context, provider calls, chat, jobs, plans.
//!
//! Interface skeleton (phase 2): each submodule is owned by one port. Signatures below are the
//! contract the others code against; change one only together with its callers.

pub mod chat;
pub mod context;
pub mod jobs;
pub mod providers;
pub mod pytext;
pub mod plans;
