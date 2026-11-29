//! Garmin: everything of `app/garmin_sync.py` except the `garminconnect` calls, which the Python sidecar makes
//! (`rust/GARMIN.md` is the design; `rust/sidecar/garmin_sidecar.py` the other half of the contract).
//!
//! The scheduler port calls the `pub` functions of `sync` and `account`; the routes of `routes/garmin.rs` call
//! the same ones.

// Several functions here are the entry points of the scheduler port (seed_bootstrap_user, backfills, cooldown
// helpers, ...) and have no caller in this crate yet.
#![allow(dead_code)]

pub mod account;
pub mod canary;
pub mod cooldown;
pub mod parse;
pub mod push;
pub mod pyval;
pub mod sidecar;
pub mod sync;
pub mod tail;
pub mod translator;

use crate::crypto::CryptoError;

/// An exception raised by the Garmin side, as the sidecar reports it (`error.type` + `str(exc)`).
#[derive(Clone, Debug, PartialEq)]
pub enum GarminError {
    /// `GarminConnectTooManyRequestsError`.
    TooManyRequests(String),
    /// `GarminConnectAuthenticationError`.
    Authentication(String),
    /// `GarminConnectConnectionError`.
    Connection(String),
    /// Any other class that escaped the library (`ValueError`, `RuntimeError`, `HTTPError`, ...).
    Other { ty: String, message: String },
    /// The sidecar itself was unreachable or broken (a generic `Exception` for every caller).
    Sidecar(String),
}

impl GarminError {
    pub fn from_report(ty: &str, message: &str) -> Self {
        let m = message.to_string();
        match ty {
            "GarminConnectTooManyRequestsError" => Self::TooManyRequests(m),
            "GarminConnectAuthenticationError" => Self::Authentication(m),
            "GarminConnectConnectionError" => Self::Connection(m),
            _ => Self::Other { ty: ty.to_string(), message: m },
        }
    }

    /// `str(exc)`.
    pub fn message(&self) -> &str {
        match self {
            Self::TooManyRequests(m) | Self::Authentication(m) | Self::Connection(m) | Self::Sidecar(m) => m,
            Self::Other { message, .. } => message,
        }
    }

    pub fn type_name(&self) -> &str {
        match self {
            Self::TooManyRequests(_) => "GarminConnectTooManyRequestsError",
            Self::Authentication(_) => "GarminConnectAuthenticationError",
            Self::Connection(_) => "GarminConnectConnectionError",
            Self::Other { ty, .. } => ty,
            Self::Sidecar(_) => "SidecarError",
        }
    }
}

/// Anything a Python `except Exception` in `garmin_sync.py` would see.
#[derive(Debug)]
pub enum Fault {
    Garmin(GarminError),
    /// A Python-level error the port reproduces by hand (`TypeError`, `AttributeError`, `ValueError`, ...).
    Py { ty: &'static str, msg: String },
    Db(String),
    /// `crypto.decrypt`/`encrypt` (`InvalidToken`, missing key).
    Crypto(CryptoError),
}

pub type Res<T> = Result<T, Fault>;

impl Fault {
    pub fn py(ty: &'static str, msg: impl Into<String>) -> Self {
        Self::Py { ty, msg: msg.into() }
    }

    /// `except GarminConnectTooManyRequestsError`.
    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::Garmin(GarminError::TooManyRequests(_)))
    }

    /// `str(exc)` as Python prints it.
    pub fn text(&self) -> String {
        match self {
            Self::Garmin(e) => e.message().to_string(),
            Self::Py { msg, .. } => msg.clone(),
            Self::Db(m) => m.clone(),
            Self::Crypto(e) => e.message().to_string(),
        }
    }

    pub fn type_name(&self) -> String {
        match self {
            Self::Garmin(e) => e.type_name().to_string(),
            Self::Py { ty, .. } => (*ty).to_string(),
            Self::Db(_) => "OperationalError".to_string(),
            Self::Crypto(CryptoError::InvalidToken) => "InvalidToken".to_string(),
            Self::Crypto(CryptoError::NotConfigured) => "RuntimeError".to_string(),
            Self::Crypto(_) => "ValueError".to_string(),
        }
    }
}

impl From<GarminError> for Fault {
    fn from(e: GarminError) -> Self {
        Self::Garmin(e)
    }
}

impl From<sqlx::Error> for Fault {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e.to_string())
    }
}

impl From<CryptoError> for Fault {
    fn from(e: CryptoError) -> Self {
        Self::Crypto(e)
    }
}
