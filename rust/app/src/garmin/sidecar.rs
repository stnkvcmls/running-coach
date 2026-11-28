//! The Garmin sidecar: supervisor and typed client (contract: `rust/GARMIN.md` section 3).
//!
//! Started lazily on first use (a front door that never touches Garmin, such as the replay run, pays nothing),
//! respawned when it died, killed at shutdown. `GARMIN_SIDECAR_URL` points at an external sidecar instead.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{GarminError, Res};

const ROOT: &str = match option_env!("RUST_ANYTHING_REPO") {
    Some(root) => root,
    None => concat!(env!("CARGO_MANIFEST_DIR"), "/../.."),
};
/// The interpreter `original.rs` also uses (the project virtualenv of the main checkout).
const DEFAULT_PYTHON: &str = "C:/Private/Source/running-coach/.venv2/Scripts/python.exe";

struct Running {
    base: String,
    child: Option<Child>,
}

pub struct Sidecar {
    http: reqwest::Client,
    external: Option<String>,
    secret: String,
    running: Mutex<Option<Running>>,
}

fn python() -> PathBuf {
    if let Some(p) = std::env::var_os("RC_SIDECAR_PYTHON") {
        return PathBuf::from(p);
    }
    if let Some(venv) = std::env::var_os("RC_VENV") {
        let venv = PathBuf::from(venv);
        for rel in ["Scripts/python.exe", "bin/python"] {
            if venv.join(rel).exists() {
                return venv.join(rel);
            }
        }
    }
    PathBuf::from(DEFAULT_PYTHON)
}

fn script() -> PathBuf {
    Path::new(ROOT).join("rust/sidecar/garmin_sidecar.py")
}

impl Sidecar {
    pub fn new() -> Self {
        let external = std::env::var("GARMIN_SIDECAR_URL").ok().filter(|u| !u.is_empty());
        Self {
            http: reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(180)).build().unwrap_or_default(),
            external: external.map(|u| u.trim_end_matches('/').to_string()),
            secret: std::env::var("GARMIN_SIDECAR_SECRET").unwrap_or_default(),
            running: Mutex::new(None),
        }
    }

    /// Stops the child (front door shutdown).
    pub fn stop(&self) {
        if let Ok(mut slot) = self.running.try_lock()
            && let Some(mut running) = slot.take()
            && let Some(mut child) = running.child.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    async fn base(&self) -> Result<String, GarminError> {
        if let Some(url) = &self.external {
            return Ok(url.clone());
        }
        let mut slot = self.running.lock().await;
        if let Some(running) = slot.as_mut()
            && let Some(child) = running.child.as_mut()
        {
            match child.try_wait() {
                Ok(None) => return Ok(running.base.clone()),
                _ => *slot = None, // died: respawn below (its in-memory state is gone, callers re-ensure clients)
            }
        }
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .map_err(|e| GarminError::Sidecar(format!("no free port: {e}")))?;
        let mut cmd = Command::new(python());
        cmd.arg(script())
            .current_dir(ROOT)
            .env("GARMIN_SIDECAR_PORT", port.to_string())
            .stdin(Stdio::null());
        if !self.secret.is_empty() {
            cmd.env("GARMIN_SIDECAR_SECRET", &self.secret);
        }
        let child = cmd.spawn().map_err(|e| GarminError::Sidecar(format!("starting the sidecar: {e}")))?;
        let base = format!("http://127.0.0.1:{port}");
        *slot = Some(Running { base: base.clone(), child: Some(child) });
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                break;
            }
            let died = slot.as_mut().and_then(|r| r.child.as_mut()).is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))));
            if died || Instant::now() > deadline {
                *slot = None;
                return Err(GarminError::Sidecar("the sidecar did not start".into()));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(base)
    }

    async fn request(&self, post: bool, path: &str, body: &Value) -> Res<Value> {
        let base = self.base().await?;
        let url = format!("{base}{path}");
        let mut req = if post {
            self.http.post(&url).header("content-type", "application/json").body(serde_json::to_vec(body).unwrap_or_default())
        } else {
            self.http.get(&url)
        };
        if !self.secret.is_empty() {
            req = req.header("X-Sidecar-Secret", &self.secret);
        }
        let answer = req.send().await.map_err(|e| GarminError::Sidecar(format!("sidecar unreachable: {e}")))?;
        let status = answer.status();
        let raw = answer.bytes().await.map_err(|e| GarminError::Sidecar(format!("sidecar answered {status} without a body: {e}")))?;
        let doc: Value = serde_json::from_slice(&raw)
            .map_err(|e| GarminError::Sidecar(format!("sidecar answered {status} with an unreadable body: {e}")))?;
        if !status.is_success() {
            let why = doc.pointer("/error/message").and_then(Value::as_str).unwrap_or("?");
            return Err(GarminError::Sidecar(format!("sidecar answered {status}: {why}")).into());
        }
        if doc.get("ok").and_then(Value::as_bool) == Some(false) {
            let ty = doc.pointer("/error/type").and_then(Value::as_str).unwrap_or("Exception");
            let message = doc.pointer("/error/message").and_then(Value::as_str).unwrap_or("");
            return Err(GarminError::from_report(ty, message).into());
        }
        Ok(doc.get("result").cloned().unwrap_or(Value::Null))
    }

    /// `_get_client_for`: a live client for `user_id` (reused when cached) logged in with the token dir.
    pub async fn ensure_client(&self, user_id: i64, email: &str, password: &str, token_dir: &str) -> Res<Value> {
        let body = json!({"user_id": user_id, "email": email, "password": password, "token_dir": token_dir});
        self.request(true, "/v1/client", &body).await
    }

    pub async fn call(&self, user_id: i64, method: &str, args: Vec<Value>, kwargs: Value) -> Res<Value> {
        let body = json!({"user_id": user_id, "method": method, "args": args, "kwargs": kwargs});
        self.request(true, "/v1/call", &body).await
    }

    /// `connect_garmin_start`'s Garmin half; `"connected"` or `"mfa_required"`.
    pub async fn connect_start(&self, user_id: i64, email: &str, password: &str, token_dir: &str) -> Res<String> {
        let body = json!({"user_id": user_id, "email": email, "password": password, "token_dir": token_dir});
        let r = self.request(true, "/v1/connect/start", &body).await?;
        Ok(r.get("status").and_then(Value::as_str).unwrap_or("connected").to_string())
    }

    /// `(status, email, password)`: the credentials the first step stashed, to store once the login completed.
    pub async fn connect_mfa(&self, user_id: i64, code: &str, token_dir: &str) -> Res<(String, String, String)> {
        let body = json!({"user_id": user_id, "code": code, "token_dir": token_dir});
        let r = self.request(true, "/v1/connect/mfa", &body).await?;
        let text = |k: &str, d: &str| r.get(k).and_then(Value::as_str).unwrap_or(d).to_string();
        Ok((text("status", "connected"), text("email", ""), text("password", "")))
    }

    pub async fn mfa_pending(&self, user_id: i64) -> Res<bool> {
        let r = self.request(false, &format!("/v1/connect/pending?user_id={user_id}"), &Value::Null).await?;
        Ok(r.get("mfa_pending").and_then(Value::as_bool).unwrap_or(false))
    }

    /// `disconnect_garmin`: forget the cached client and the pending MFA login.
    pub async fn drop_client(&self, user_id: i64) -> Res<()> {
        self.request(true, "/v1/client/drop", &json!({"user_id": user_id})).await.map(|_| ())
    }
}

impl Default for Sidecar {
    fn default() -> Self {
        Self::new()
    }
}

/// The calls of one user's client, named like the `garminconnect` methods the app calls.
pub struct GarminClient<'a> {
    pub sidecar: &'a Sidecar,
    pub user_id: i64,
}

impl GarminClient<'_> {
    async fn call(&self, method: &str, args: Vec<Value>, kwargs: Value) -> Res<Value> {
        self.sidecar.call(self.user_id, method, args, kwargs).await
    }

    pub async fn get_full_name(&self) -> Res<Value> {
        self.call("get_full_name", vec![], json!({})).await
    }
    pub async fn get_activities(&self, start: i64, limit: i64) -> Res<Value> {
        self.call("get_activities", vec![json!(start), json!(limit)], json!({})).await
    }
    /// One of the per-activity endpoints taking only the activity id.
    pub async fn activity(&self, method: &str, activity_id: &Value) -> Res<Value> {
        self.call(method, vec![activity_id.clone()], json!({})).await
    }
    pub async fn get_activity_details(&self, activity_id: &Value) -> Res<Value> {
        self.call("get_activity_details", vec![activity_id.clone()], json!({"maxchart": 10000, "maxpoly": 10000})).await
    }
    /// A per-date endpoint (`get_stats`, `get_user_summary`, `get_heart_rates`, ...).
    pub async fn day(&self, method: &str, date: &str) -> Res<Value> {
        self.call(method, vec![json!(date)], json!({})).await
    }
    pub async fn get_body_composition(&self, start: &str, end: &str) -> Res<Value> {
        self.call("get_body_composition", vec![json!(start), json!(end)], json!({})).await
    }
    pub async fn get_user_profile(&self) -> Res<Value> {
        self.call("get_user_profile", vec![], json!({})).await
    }
    pub async fn connectapi(&self, path: &str) -> Res<Value> {
        self.call("connectapi", vec![json!(path)], json!({})).await
    }
    pub async fn upload_workout(&self, payload: &Value) -> Res<Value> {
        self.call("upload_workout", vec![payload.clone()], json!({})).await
    }
    pub async fn schedule_workout(&self, workout_id: &Value, date: &str) -> Res<Value> {
        self.call("schedule_workout", vec![workout_id.clone(), json!(date)], json!({})).await
    }
}
