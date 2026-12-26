//! The service's last state in `/run/lanarchyx-hub/status.json`, readable by everyone on
//! the hub (no token in it). `lanarchyx-hub` writes it; `lanarchyx-hub status` and the
//! counter window read it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const STATUS_PATH: &str = "/run/lanarchyx-hub/status.json";
pub const KEEP_WAKES: usize = 20;

/// One café PC as the server lists it in the hub report's answer.
#[derive(Debug, Clone, Deserialize, Serialize, Default, PartialEq)]
#[serde(default)]
pub struct HubPc {
    pub station_code: String,
    pub name: String,
    pub ipv4: Option<String>,
    /// For Turn on from the counter window; servers before 2026-12-10 leave it out.
    pub mac_address: Option<String>,
    pub online: Option<bool>,
    /// The PC against the SSH access switch: on, off, sending, failed, old_key, still_on.
    pub state: String,
    /// SSH from the hub is switched on for this PC (or the café). Servers before 2026-12-26 leave
    /// this and the fields below out.
    pub ssh_wanted: Option<bool>,
    pub error: String,
    /// Two of its network ports are on the café network.
    pub two_lan_ports: bool,
    pub agent_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Wake {
    pub at: u64,
    pub station_code: String,
    pub mac_address: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Status {
    pub version: String,
    pub pid: u32,
    pub started_at: u64,
    pub updated_at: u64,
    pub cafe_code: String,
    pub helper: String,
    /// When the server last answered a poll or report.
    pub server_ok_at: Option<u64>,
    pub last_error: Option<String>,
    pub last_error_at: Option<u64>,
    pub ssh_access_on: bool,
    pub key_fingerprint: String,
    pub pcs: Vec<HubPc>,
    pub report: Option<Value>,
    pub report_at: Option<u64>,
    pub wakes: Vec<Wake>,
    pub network: crate::net::Network,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// "12 s ago", "4 min ago", "3 h ago", "never".
pub fn ago(t: Option<u64>) -> String {
    ago_at(t, now())
}

pub fn ago_at(t: Option<u64>, now: u64) -> String {
    match t {
        None => "never".into(),
        Some(t) => {
            let s = now.saturating_sub(t);
            match s {
                0..=89 => format!("{s} s ago"),
                90..=5399 => format!("{} min ago", s / 60),
                _ => format!("{} h ago", s / 3600),
            }
        }
    }
}

impl Status {
    pub fn load(path: &Path) -> Result<Status, String> {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Write in one step (temporary file, then rename) so a reader never sees half a file.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let tmp = path.with_extension("json.new");
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ago_reads_naturally() {
        assert_eq!(ago_at(None, 100), "never");
        assert_eq!(ago_at(Some(90), 100), "10 s ago");
        assert_eq!(ago_at(Some(0), 600), "10 min ago");
        assert_eq!(ago_at(Some(0), 7200), "2 h ago");
    }

    #[test]
    fn reads_a_file_from_an_older_service() {
        // No mac_address on PCs, no wakes: still reads.
        let st: Status = serde_json::from_str(r#"{"version":"0.1.0","pcs":[{"station_code":"STN001","state":"on"}]}"#).unwrap();
        assert_eq!(st.pcs[0].mac_address, None);
        assert!(st.wakes.is_empty());
    }

    #[test]
    fn save_and_load_round_trip() {
        let path = std::env::temp_dir().join(format!("lanarchyx-status-{}.json", std::process::id()));
        let st = Status { cafe_code: "DNMH001".into(), ..Default::default() };
        st.save_to(&path).unwrap();
        assert_eq!(Status::load(&path).unwrap().cafe_code, "DNMH001");
        std::fs::remove_file(&path).unwrap();
    }
}
