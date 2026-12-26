//! The hub's network checks as the status file, the report to KungOS and the counter window
//! carry them. Field names match `cafe_hub.clean_network` on the server.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Default)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Bad,
    #[default]
    Warn,
}

/// One thing wrong on the café network, in staff words.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Issue {
    pub code: String,
    pub level: Level,
    pub text: String,
    pub station_code: String,
    pub since: u64,
}

/// Ten pings to one address.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Probe {
    pub address: String,
    pub ms: Option<f64>,
    pub loss_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Speed {
    pub at: u64,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    pub ping_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Network {
    pub checked_at: u64,
    /// The hub's own cable, Mbit/s; 0 with no link.
    pub link_mbps: Option<u64>,
    pub router: Option<Probe>,
    pub internet: Option<Probe>,
    pub speed: Option<Speed>,
    pub issues: Vec<Issue>,
}
