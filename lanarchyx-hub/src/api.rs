//! Calls to KungOS as the café's wake helper (header `X-Wake-Helper-Token`).
//!
//! Server side: KungOS-dj `domains/cafe_arcade/views_wake_helper.py` and `cafe_hub.py`.
//!   GET  /api/v1/cafe/wake-helper/poll?version=        Turn on commands waiting at the café
//!   POST /api/v1/cafe/wake-helper/commands/<id>/sent   {status, error?}
//!   POST /api/v1/cafe/wake-helper/hub                  the minute report
//!   GET  /api/v1/cafe/wake-helper/update/<version>     a newer build of this hub (update.rs)
//!   GET  /api/v1/cafe/wake-helper/admins               who may switch SSH from the counter window
//!   POST /api/v1/cafe/wake-helper/pc-ssh               SSH to one PC, with an admin's staff PIN
//!   POST /api/v1/cafe/wake-helper/net-test             one PC tests its network; GET .../<id> answers
//! Answers come in the envelope {status, data, meta}.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

use lanarchyx_common::net::Issue;

use crate::config::Config;
pub use lanarchyx_common::status::HubPc;

pub const USER_AGENT: &str = concat!("lanarchyx-hub/", env!("CARGO_PKG_VERSION"));

#[derive(Debug)]
pub enum ApiError {
    /// 401: the token was refused (helper removed on the portal).
    Unauthorized,
    Http(u16, String),
    Transport(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::Unauthorized => write!(f, "token refused (helper removed on the portal?)"),
            ApiError::Http(code, msg) if msg.is_empty() => write!(f, "HTTP {code}"),
            ApiError::Http(code, msg) => write!(f, "HTTP {code}: {msg}"),
            ApiError::Transport(msg) => write!(f, "{msg}"),
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct WakeCommand {
    pub id: i64,
    pub mac_address: String,
    #[serde(default)]
    pub ipv4: String,
    #[serde(default)]
    pub target_station_code: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct PollAnswer {
    #[serde(default)]
    pub cafe_code: String,
    #[serde(default)]
    pub helper: String,
    #[serde(default)]
    pub poll_seconds: Option<u64>,
    #[serde(default)]
    pub commands: Vec<WakeCommand>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct HubAnswer {
    #[serde(default)]
    pub cafe_code: String,
    #[serde(default)]
    pub helper: String,
    #[serde(default)]
    pub ssh_access_on: bool,
    #[serde(default)]
    pub key_fingerprint: String,
    #[serde(default)]
    pub report_seconds: Option<u64>,
    #[serde(default)]
    pub pcs: Vec<HubPc>,
    /// Packet loss on the café's internet lines as KungOS reads it from the firewall. The hub's own
    /// internet can go out on another line than the PCs', so it cannot see this itself. Servers
    /// before 2026-12-27 leave it out.
    #[serde(default)]
    pub line_issues: Vec<Issue>,
    /// A newer build of this program (`update.rs`). Servers before 2026-12-27 leave it out.
    #[serde(default)]
    pub update: Option<crate::update::Offer>,
}

#[derive(Clone)]
pub struct Api {
    base: String,
    token: String,
    agent: ureq::Agent,
}

impl Api {
    pub fn new(cfg: &Config) -> Api {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(20))
            .user_agent(USER_AGENT)
            .build();
        Api { base: cfg.api_base.clone(), token: cfg.token.clone(), agent }
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, ApiError> {
        let req = self
            .agent
            .request(method, &format!("{}{}", self.base, path))
            .set("X-Wake-Helper-Token", &self.token);
        let res = match body {
            Some(b) => req.send_json(b),
            None => req.call(),
        };
        match res {
            Ok(resp) => {
                let v: Value = resp.into_json().map_err(|e| ApiError::Transport(format!("bad answer: {e}")))?;
                Ok(v.get("data").cloned().unwrap_or(Value::Null))
            }
            Err(ureq::Error::Status(401, _)) => Err(ApiError::Unauthorized),
            Err(ureq::Error::Status(code, resp)) => {
                let msg = resp
                    .into_json::<Value>()
                    .ok()
                    .and_then(|v| error_message(&v))
                    .unwrap_or_default();
                Err(ApiError::Http(code, msg))
            }
            Err(ureq::Error::Transport(t)) => Err(ApiError::Transport(t.to_string())),
        }
    }

    pub fn poll(&self) -> Result<PollAnswer, ApiError> {
        let path = format!("/api/v1/cafe/wake-helper/poll?version={}", env!("CARGO_PKG_VERSION"));
        let data = self.call("GET", &path, None)?;
        serde_json::from_value(data).map_err(|e| ApiError::Transport(format!("bad poll answer: {e}")))
    }

    pub fn wake_sent(&self, id: i64, error: Option<&str>) -> Result<(), ApiError> {
        let body = match error {
            None => serde_json::json!({"status": "sent"}),
            Some(e) => serde_json::json!({"status": "failed", "error": e}),
        };
        self.call("POST", &format!("/api/v1/cafe/wake-helper/commands/{id}/sent"), Some(&body))
            .map(|_| ())
    }

    pub fn admins(&self) -> Result<Value, ApiError> {
        self.call("GET", "/api/v1/cafe/wake-helper/admins", None)
    }

    pub fn pc_ssh(&self, station_code: &str, enable: bool, admin: &str, pin: &str) -> Result<Value, ApiError> {
        let body = serde_json::json!({
            "station_code": station_code, "enable": enable, "admin_identity_id": admin, "pin": pin,
        });
        self.call("POST", "/api/v1/cafe/wake-helper/pc-ssh", Some(&body))
    }

    pub fn start_net_test(&self, station_code: &str) -> Result<Value, ApiError> {
        let body = serde_json::json!({ "station_code": station_code });
        self.call("POST", "/api/v1/cafe/wake-helper/net-test", Some(&body))
    }

    pub fn net_test(&self, id: i64) -> Result<Value, ApiError> {
        self.call("GET", &format!("/api/v1/cafe/wake-helper/net-test/{id}"), None)
    }

    /// The promoted build, as it comes in. Its own, longer time limit: the package is tens of MB.
    pub fn update_file(&self, version: &str) -> Result<Box<dyn std::io::Read + Send + Sync>, ApiError> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(20))
            .timeout(Duration::from_secs(900))
            .user_agent(USER_AGENT)
            .build();
        match agent
            .get(&format!("{}/api/v1/cafe/wake-helper/update/{version}", self.base))
            .set("X-Wake-Helper-Token", &self.token)
            .call()
        {
            Ok(r) => Ok(r.into_reader()),
            Err(ureq::Error::Status(401, _)) => Err(ApiError::Unauthorized),
            Err(ureq::Error::Status(code, _)) => Err(ApiError::Http(code, String::new())),
            Err(ureq::Error::Transport(t)) => Err(ApiError::Transport(t.to_string())),
        }
    }

    pub fn hub_report(&self, report: &Value) -> Result<HubAnswer, ApiError> {
        let data = self.call("POST", "/api/v1/cafe/wake-helper/hub", Some(report))?;
        serde_json::from_value(data).map_err(|e| ApiError::Transport(format!("bad hub answer: {e}")))
    }
}

/// The message out of an error envelope, wherever this server version put it.
fn error_message(v: &Value) -> Option<String> {
    let e = v.get("error").unwrap_or(v);
    for key in ["message", "detail"] {
        if let Some(s) = e.get(key).and_then(Value::as_str) {
            let code = e.get("code").and_then(Value::as_str).unwrap_or("");
            return Some(if code.is_empty() { s.to_string() } else { format!("{s} ({code})") });
        }
    }
    e.as_str().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_line_alerts_and_an_older_server_without_them() {
        let a: HubAnswer = serde_json::from_value(serde_json::json!({"line_issues": [{
            "code": "line_act", "level": "warn", "text": "The ACT internet line loses 4% of packets.",
            "station_code": "", "since": 1798298003}]})).unwrap();
        assert_eq!((a.line_issues[0].code.as_str(), a.line_issues[0].since), ("line_act", 1798298003));
        let old: HubAnswer = serde_json::from_value(serde_json::json!({"cafe_code": "DNMH001"})).unwrap();
        assert!(old.line_issues.is_empty());
    }

    #[test]
    fn reads_a_poll_answer() {
        let data = serde_json::json!({
            "cafe_code": "DNMH001", "helper": "Counter", "poll_seconds": 3,
            "commands": [{"id": 7, "mac_address": "00:E0:4C:1C:FC:DA", "ipv4": "",
                          "target_station_code": "STN004", "issued_at": "2026-12-10T10:00:00Z"}]
        });
        let a: PollAnswer = serde_json::from_value(data).unwrap();
        assert_eq!(a.poll_seconds, Some(3));
        assert_eq!(a.commands[0].target_station_code, "STN004");
    }

    #[test]
    fn reads_a_hub_answer_with_missing_pc_fields() {
        let data = serde_json::json!({
            "ssh_access_on": true, "key_fingerprint": "SHA256:x", "report_seconds": 60,
            "pcs": [{"station_code": "STN001", "name": "L1", "ipv4": null, "online": false, "state": "off"}]
        });
        let a: HubAnswer = serde_json::from_value(data).unwrap();
        assert!(a.ssh_access_on);
        assert_eq!(a.pcs[0].ipv4, None);
    }

    #[test]
    fn error_message_reads_the_envelope() {
        let v = serde_json::json!({"status": "error", "error": {"code": "HUB_KEY_INVALID", "message": "bad key"}});
        assert_eq!(error_message(&v).unwrap(), "bad key (HUB_KEY_INVALID)");
    }
}
