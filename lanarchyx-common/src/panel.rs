//! What the counter window may ask the hub service, over a socket on this machine: one JSON
//! line there, one JSON line back. The window runs as the counter user and holds no token.
//! Anyone at the counter can use the window, so switching SSH also carries an admin's staff
//! PIN, which KungOS checks. The service never logs a request.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

pub const SOCKET_PATH: &str = "/run/lanarchyx-hub/panel.sock";
/// The longest answer: a PC's network test, about 25 s, plus the wait for the PC to start.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(100);
const MAX_LINE: u64 = 64 * 1024;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Ask {
    /// Who may switch SSH here: `{admins: [{identity_id, name}]}`.
    Admins,
    PcSsh { station_code: String, enable: bool, admin_identity_id: String, pin: String },
    /// Internet speed from the hub.
    SpeedTest,
    /// One PC tests its own network.
    NetTest { station_code: String },
    /// Look at the network again now.
    Check,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct Answer {
    pub ok: bool,
    pub error: String,
    pub data: Value,
}

impl From<Result<Value, String>> for Answer {
    fn from(r: Result<Value, String>) -> Answer {
        match r {
            Ok(data) => Answer { ok: true, data, ..Default::default() },
            Err(error) => Answer { error, ..Default::default() },
        }
    }
}

pub fn read_line(s: &UnixStream) -> Result<String, String> {
    let mut line = String::new();
    BufReader::new(s.take(MAX_LINE)).read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(line)
}

pub fn write_line<T: Serialize>(mut s: &UnixStream, v: &T) -> Result<(), String> {
    let mut text = serde_json::to_string(v).map_err(|e| e.to_string())?;
    text.push('\n');
    s.write_all(text.as_bytes()).map_err(|e| e.to_string())
}

pub fn ask(path: &Path, what: &Ask) -> Result<Value, String> {
    let s = UnixStream::connect(path)
        .map_err(|_| "The hub service does not answer. It must be running, version 0.4.0 or later.".to_string())?;
    s.set_read_timeout(Some(ANSWER_WITHIN)).map_err(|e| e.to_string())?;
    write_line(&s, what)?;
    let line = read_line(&s).map_err(|_| "The hub service took too long to answer".to_string())?;
    let a: Answer = serde_json::from_str(&line).map_err(|_| "The hub service gave no answer".to_string())?;
    if a.ok { Ok(a.data) } else { Err(a.error) }
}
