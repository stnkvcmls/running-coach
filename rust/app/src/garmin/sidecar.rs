//! The Garmin sidecar: supervisor and typed client (contract: `rust/GARMIN.md` section 3).
//!
//! Started lazily on first use (a process that never touches Garmin pays nothing), supervised (a sidecar that died is
//! started again by the next call, and the callers re-ensure their clients: its in-memory state is gone) and killed at
//! shutdown. The interpreter and the script come from the settings (`RC_SIDECAR_PYTHON`, `GARMIN_SIDECAR_SCRIPT`, see
//! `config.rs`); `GARMIN_SIDECAR_URL` points at an external sidecar instead, which this process then neither starts nor stops.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{GarminError, Res};
use crate::config::Settings;

struct Running {
    base: String,
    child: Child,
}

pub struct Sidecar {
    http: reqwest::Client,
    external: Option<String>,
    secret: String,
    python: PathBuf,
    script: PathBuf,
    /// Serialises starting (one caller spawns, the others wait for its answer).
    starting: Mutex<()>,
    /// The child. A plain mutex that is never held across an await, so `stop` can always take it, even while a start
    /// is waiting for the sidecar to listen.
    running: std::sync::Mutex<Option<Running>>,
    /// Set by `stop`: after shutdown nothing starts a new child.
    stopped: std::sync::atomic::AtomicBool,
}

impl Sidecar {
    pub fn new(settings: &Settings) -> Self {
        let external = Some(settings.sidecar_url.clone()).filter(|u| !u.is_empty());
        Self {
            http: reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(180)).build().unwrap_or_default(),
            external,
            secret: settings.sidecar_secret.clone(),
            python: settings.sidecar_python.clone(),
            script: settings.sidecar_script.clone(),
            starting: Mutex::new(()),
            running: std::sync::Mutex::new(None),
            stopped: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Stops the child (shutdown). An external sidecar is left alone.
    pub fn stop(&self) {
        self.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        self.kill();
    }

    fn kill(&self) {
        let running = self.running.lock().map(|mut slot| slot.take()).unwrap_or_default();
        if let Some(mut running) = running {
            let _ = running.child.kill();
            let _ = running.child.wait();
        }
    }

    /// The base URL of a live sidecar: the running child's, or a new one's.
    fn alive(&self) -> Option<String> {
        let mut slot = self.running.lock().ok()?;
        match slot.as_mut().map(|r| r.child.try_wait()) {
            Some(Ok(None)) => slot.as_ref().map(|r| r.base.clone()),
            Some(_) => {
                // Died (or cannot be asked): reap it; the caller starts a new one.
                if let Some(mut dead) = slot.take() {
                    let _ = dead.child.wait();
                }
                None
            }
            None => None,
        }
    }

    async fn base(&self) -> Result<String, GarminError> {
        if let Some(url) = &self.external {
            return Ok(url.clone());
        }
        let _starting = self.starting.lock().await;
        if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(GarminError::Sidecar("the sidecar was stopped (shutting down)".into()));
        }
        if let Some(base) = self.alive() {
            return Ok(base);
        }
        let port = TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .map_err(|e| GarminError::Sidecar(format!("no free port: {e}")))?;
        let mut cmd = Command::new(&self.python);
        cmd.arg(&self.script).env("GARMIN_SIDECAR_PORT", port.to_string()).stdin(Stdio::null());
        if !self.secret.is_empty() {
            cmd.env("GARMIN_SIDECAR_SECRET", &self.secret);
        }
        let child = cmd.spawn().map_err(|e| {
            GarminError::Sidecar(format!(
                "starting the sidecar ({} {}): {e}; set RC_SIDECAR_PYTHON and GARMIN_SIDECAR_SCRIPT",
                self.python.display(),
                self.script.display()
            ))
        })?;
        let base = format!("http://127.0.0.1:{port}");
        if let Ok(mut slot) = self.running.lock() {
            *slot = Some(Running { base: base.clone(), child });
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                break;
            }
            if self.alive().is_none() || Instant::now() > deadline {
                self.kill();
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
