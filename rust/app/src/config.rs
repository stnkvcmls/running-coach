//! Settings, read from the environment the way `app/config.py` (pydantic-settings) does.
//!
//! Not replicated: the `.env` file the Python app also reads (the deployed image sets real
//! environment variables; record/replay set them explicitly).

use std::path::PathBuf;

use serde_json::{Map, Value, json};

#[derive(Clone, Debug)]
pub struct Settings {
    pub db_path: String,
    pub ai_model: String,
    /// `{provider: [models]}` in the order the original lists them.
    pub available_models: Map<String, Value>,
    pub auth_enabled: bool,
    /// `BIND_HOST` (default `127.0.0.1`): what the startup security guard checks (`startup::check_security_config`). The
    /// original reads it as the address uvicorn was told to bind (`--host`); the Docker image sets `0.0.0.0`.
    pub bind_host: String,
    /// `ALLOW_INSECURE_BIND`: downgrade the guard's refusal to a warning.
    pub allow_insecure_bind: bool,
    pub dev_user_email: String,
    pub garmin_email: String,
    /// `GARMIN_PASSWORD`: the env fallback of a user with no stored encrypted password (`_user_credentials`).
    pub garmin_password: String,
    /// `GARMIN_TOKEN_DIR`: root of the per-user token dirs `{root}/{user_id}/` (kept by the sidecar).
    pub garmin_token_dir: String,
    /// `DAILY_SYNC_WINDOW_DAYS`: days (today and the previous ones) the daily sync refreshes.
    pub daily_sync_window_days: i64,
    /// `ACTIVITY_POLL_MINUTES` (5): the activity-sync interval. `CALENDAR_SYNC_HOURS` (6): the calendar-sync interval.
    /// `DAILY_SYNC_HOUR` (7): the hour of the daily-sync cron in `TIMEZONE`.
    pub activity_poll_minutes: i64,
    pub calendar_sync_hours: i64,
    pub daily_sync_hour: i64,
    /// `AUTO_ANALYZE_ACTIVITIES`: enqueue AI analysis for newly synced recent runs.
    pub auto_analyze_activities: bool,
    /// `VAPID_PUBLIC_KEY` / `VAPID_PRIVATE_KEY`: Web Push is configured when both are set (Rust cannot push yet).
    pub vapid_public_key: String,
    pub vapid_private_key: String,
    /// `VAPID_SUBJECT`: the `sub` claim of the VAPID JWT (`app/config.py`).
    pub vapid_subject: String,
    pub timezone: String,
    pub anthropic_api_key: String,
    pub gemini_api_key: String,
    /// `ANTHROPIC_BASE_URL` (the Anthropic SDK reads the same variable); tests point it at `rust/tools/ai_stub.py`.
    pub anthropic_base_url: String,
    /// `GOOGLE_GEMINI_BASE_URL` (the google-genai SDK reads the same variable).
    pub gemini_base_url: String,
    /// `CF_ACCESS_TEAM_DOMAIN`, a bare host such as `myteam.cloudflareaccess.com` (the JWKS lives at
    /// `https://{domain}/cdn-cgi/access/certs`).
    pub cf_access_team_domain: String,
    /// `CF_ACCESS_AUD`: the AUD tag of the Cloudflare Access application every JWT must carry.
    pub cf_access_aud: String,
    /// `ENCRYPTION_KEY`: the Fernet key protecting the Garmin passwords (`crypto.rs`).
    #[allow(dead_code)] // read by the Garmin credential routes (`crypto.rs` takes it as a parameter)
    pub encryption_key: String,
    /// TEST ONLY, `RC_CF_JWKS_URL`: fetch the JWKS from this URL instead of Cloudflare. The Python side of the
    /// harness honours the same variable (`rust/tools/run_original.py`). Empty in every real deployment.
    pub cf_jwks_url_override: String,
    /// `STATIC_DIR`: the directory behind `/static` and the service worker (`app/main.py`: `<repo root>/static`).
    /// The default is `<cwd>/static`: the app runs from the repo root, `/app` in Docker.
    pub static_dir: PathBuf,
    /// `FRONTEND_DIST`: the React build (`index.html` for the SPA, `assets/` behind `/assets`); default
    /// `<cwd>/frontend/dist`.
    pub frontend_dist: PathBuf,
    /// Is `/assets` mounted? The original mounts it only when `<frontend_dist>/assets` exists AT STARTUP; decided once
    /// here, like there.
    pub assets_mounted: bool,
    /// `PORT` (default 8000, the port the Python image's uvicorn listens on).
    pub port: u16,
    /// `GARMIN_SIDECAR_URL`: an externally run Garmin sidecar; empty = this process starts and supervises its own.
    pub sidecar_url: String,
    /// `GARMIN_SIDECAR_SECRET`: the shared secret of the sidecar's HTTP interface (`X-Sidecar-Secret`).
    pub sidecar_secret: String,
    /// `RC_SIDECAR_PYTHON`: the Python executable that runs the sidecar (see [`sidecar_python`]).
    pub sidecar_python: PathBuf,
    /// `GARMIN_SIDECAR_SCRIPT`: the sidecar script (see [`sidecar_script`]).
    pub sidecar_script: PathBuf,
}

/// The interpreter of the Garmin sidecar: `RC_SIDECAR_PYTHON`; else the virtualenv named by `RC_VENV` (a dev checkout:
/// `Scripts/python.exe` or `bin/python`); else `python3` on the `PATH` (`python` on Windows, which has no `python3`).
fn sidecar_python() -> PathBuf {
    if let Some(python) = env("RC_SIDECAR_PYTHON").filter(|v| !v.is_empty()) {
        return PathBuf::from(python);
    }
    if let Some(venv) = env("RC_VENV").filter(|v| !v.is_empty()).map(PathBuf::from) {
        // a virtualenv keeps its interpreter in `Scripts` on Windows and in `bin` elsewhere
        let python = if cfg!(windows) { venv.join("Scripts").join("python.exe") } else { venv.join("bin").join("python") };
        if python.is_file() {
            return python;
        }
    }
    PathBuf::from(if cfg!(windows) { "python" } else { "python3" })
}

/// The sidecar script: `GARMIN_SIDECAR_SCRIPT`; else `<cwd>/rust/sidecar/garmin_sidecar.py` (a checkout) when it exists;
/// else `/app/sidecar/garmin_sidecar.py` (the image) when it exists; else the checkout path (the error names it).
fn sidecar_script() -> PathBuf {
    if let Some(script) = env("GARMIN_SIDECAR_SCRIPT").filter(|v| !v.is_empty()) {
        return std::path::absolute(&script).unwrap_or_else(|_| PathBuf::from(script));
    }
    let checkout = default_dir("", &["rust", "sidecar", "garmin_sidecar.py"]);
    let image = PathBuf::from("/app/sidecar/garmin_sidecar.py");
    if !checkout.is_file() && image.is_file() { image } else { checkout }
}

/// `PORT`: a decimal port; garbage is an error (the old front door silently used its own default).
fn parse_port(raw: Option<String>) -> Result<u16, String> {
    match raw.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        None => Ok(8000),
        Some(v) => v.parse().map_err(|_| format!("PORT must be a number between 0 and 65535, got {v:?}")),
    }
}

fn default_dir(env_name: &str, default_tail: &[&str]) -> PathBuf {
    if let Some(dir) = env(env_name).filter(|v| !v.is_empty()) {
        return std::path::absolute(&dir).unwrap_or_else(|_| PathBuf::from(dir));
    }
    let mut dir = std::env::current_dir().unwrap_or_default();
    dir.extend(default_tail);
    dir
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// pydantic's bool parsing for env values.
fn parse_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_lowercase().as_str() {
        "1" | "true" | "t" | "yes" | "y" | "on" => Some(true),
        "0" | "false" | "f" | "no" | "n" | "off" => Some(false),
        _ => None,
    }
}

fn default_models() -> Map<String, Value> {
    let Value::Object(map) = json!({
        "claude": ["claude-opus-4-8", "claude-opus-4-7", "claude-sonnet-4-6", "claude-haiku-4-5-20251001"],
        "gemini": [
            "gemini-2.5-flash",
            "gemini-3-flash-preview",
            "gemini-3.1-flash-lite",
            "gemini-3.5-flash",
            "gemma-4-26b-a4b-it",
            "gemma-4-31b-it",
        ],
    }) else {
        return Map::new();
    };
    map
}

impl Settings {
    pub fn from_env() -> Self {
        let available_models = env("AVAILABLE_MODELS")
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_else(default_models);
        let frontend_dist = default_dir("FRONTEND_DIST", &["frontend", "dist"]);
        let assets_mounted = frontend_dist.join("assets").is_dir();
        Self {
            static_dir: default_dir("STATIC_DIR", &["static"]),
            frontend_dist,
            assets_mounted,
            db_path: env("DB_PATH").unwrap_or_else(|| "/data/running_coach.db".to_string()),
            ai_model: env("AI_MODEL").unwrap_or_else(|| "claude-sonnet-4-6".to_string()),
            available_models,
            auth_enabled: env("AUTH_ENABLED").and_then(|v| parse_bool(&v)).unwrap_or(false),
            bind_host: env("BIND_HOST").unwrap_or_else(|| "127.0.0.1".to_string()),
            allow_insecure_bind: env("ALLOW_INSECURE_BIND").and_then(|v| parse_bool(&v)).unwrap_or(false),
            dev_user_email: env("DEV_USER_EMAIL").unwrap_or_default(),
            garmin_email: env("GARMIN_EMAIL").unwrap_or_default(),
            garmin_password: env("GARMIN_PASSWORD").unwrap_or_default(),
            garmin_token_dir: env("GARMIN_TOKEN_DIR").unwrap_or_else(|| "/data/garmin_tokens".to_string()),
            daily_sync_window_days: env("DAILY_SYNC_WINDOW_DAYS").and_then(|v| v.trim().parse().ok()).unwrap_or(3),
            activity_poll_minutes: env("ACTIVITY_POLL_MINUTES").and_then(|v| v.trim().parse().ok()).unwrap_or(5),
            calendar_sync_hours: env("CALENDAR_SYNC_HOURS").and_then(|v| v.trim().parse().ok()).unwrap_or(6),
            daily_sync_hour: env("DAILY_SYNC_HOUR").and_then(|v| v.trim().parse().ok()).unwrap_or(7),
            auto_analyze_activities: env("AUTO_ANALYZE_ACTIVITIES").and_then(|v| parse_bool(&v)).unwrap_or(true),
            vapid_public_key: env("VAPID_PUBLIC_KEY").unwrap_or_default(),
            vapid_private_key: env("VAPID_PRIVATE_KEY").unwrap_or_default(),
            vapid_subject: env("VAPID_SUBJECT").unwrap_or_else(|| "mailto:admin@example.com".to_string()),
            timezone: env("TIMEZONE").unwrap_or_else(|| "UTC".to_string()),
            anthropic_api_key: env("ANTHROPIC_API_KEY").unwrap_or_default(),
            gemini_api_key: env("GEMINI_API_KEY").unwrap_or_default(),
            anthropic_base_url: env("ANTHROPIC_BASE_URL")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "https://api.anthropic.com".to_string()),
            gemini_base_url: env("GOOGLE_GEMINI_BASE_URL")
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "https://generativelanguage.googleapis.com".to_string()),
            cf_access_team_domain: env("CF_ACCESS_TEAM_DOMAIN").unwrap_or_default(),
            cf_access_aud: env("CF_ACCESS_AUD").unwrap_or_default(),
            encryption_key: env("ENCRYPTION_KEY").unwrap_or_default(),
            cf_jwks_url_override: env("RC_CF_JWKS_URL").unwrap_or_default(),
            // An unusable PORT is reported by `main` (`port_error`); the field then holds the default.
            port: parse_port(env("PORT")).unwrap_or(8000),
            sidecar_url: env("GARMIN_SIDECAR_URL").unwrap_or_default().trim_end_matches('/').to_string(),
            sidecar_secret: env("GARMIN_SIDECAR_SECRET").unwrap_or_default(),
            sidecar_python: sidecar_python(),
            sidecar_script: sidecar_script(),
        }
    }

    /// `Err(text)` when `PORT` is set to something that is not a port.
    pub fn port_error() -> Result<(), String> {
        parse_port(env("PORT")).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bools_parse_like_pydantic() {
        assert_eq!(parse_bool("True"), Some(true));
        assert_eq!(parse_bool(" off "), Some(false));
        assert_eq!(parse_bool("maybe"), None);
    }

    #[test]
    fn the_port_defaults_to_the_python_images_8000() {
        assert_eq!(parse_port(None), Ok(8000));
        assert_eq!(parse_port(Some(" ".into())), Ok(8000));
        assert_eq!(parse_port(Some("9001".into())), Ok(9001));
        assert!(parse_port(Some("http".into())).is_err());
        assert!(parse_port(Some("70000".into())).is_err());
    }

    #[test]
    fn default_models_keep_provider_order() {
        let keys: Vec<_> = default_models().keys().cloned().collect();
        assert_eq!(keys, ["claude", "gemini"]);
    }
}
