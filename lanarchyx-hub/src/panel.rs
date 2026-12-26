//! Answers the counter window (`lanarchyx_common::panel`). Requests are never logged: one of
//! them carries a PIN.

use lanarchyx_common::panel::{read_line, write_line, Answer, Ask, SOCKET_PATH};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::api::{Api, ApiError};
use crate::netwatch::Watch;

const PC_TEST_WITHIN: Duration = Duration::from_secs(90);

/// The server's words without its code: the window shows them to staff.
fn words(e: ApiError) -> String {
    match e {
        ApiError::Http(404, m) if m.is_empty() => "KungOS does not know this yet: the server needs its update first".into(),
        ApiError::Http(_, m) if !m.is_empty() => match m.rfind(" (") {
            Some(at) if m.ends_with(')') => m[..at].to_string(),
            _ => m,
        },
        ApiError::Transport(_) => "KungOS cannot be reached".into(),
        other => other.to_string(),
    }
}

/// Wait for the PC's answer to its network test.
fn finished(row: &Value) -> Option<Result<Value, String>> {
    match row["status"].as_str().unwrap_or("") {
        "delivered" => Some(Ok(row["result"].clone())),
        "failed" => Some(Err(row["result"]["error"].as_str().unwrap_or("The PC could not run the test").to_string())),
        "expired" => Some(Err("The PC did not pick the test up".into())),
        _ => None,
    }
}

fn net_test(api: &Api, station_code: &str) -> Result<Value, String> {
    let mut row = api.start_net_test(station_code).map_err(words)?;
    let id = row["command_id"].as_i64().ok_or("KungOS gave no test number")?;
    let end = Instant::now() + PC_TEST_WITHIN;
    loop {
        if let Some(r) = finished(&row) {
            return r;
        }
        if Instant::now() >= end {
            return Err("The PC did not answer in 90 seconds".into());
        }
        std::thread::sleep(Duration::from_secs(2));
        // A missed look is not the end of the test.
        row = api.net_test(id).unwrap_or(row);
    }
}

fn answer(api: &Api, watch: &Watch, ask: Ask) -> Result<Value, String> {
    match ask {
        Ask::Admins => api.admins().map_err(words),
        Ask::PcSsh { station_code, enable, admin_identity_id, pin } => {
            let r = api.pc_ssh(&station_code, enable, &admin_identity_id, &pin).map_err(words)?;
            crate::log(format!("SSH to {station_code} switched {} from the counter window by {admin_identity_id}",
                               if enable { "on" } else { "off" }));
            watch.ask_report();
            Ok(r)
        }
        Ask::SpeedTest => {
            let n = watch.speed_test()?;
            watch.ask_report();
            Ok(json!(n))
        }
        Ask::NetTest { station_code } => net_test(api, &station_code),
        Ask::Check => {
            watch.check(true);
            watch.ask_report();
            Ok(json!(watch.network()))
        }
    }
}

fn serve(s: UnixStream, api: &Api, watch: &Watch) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let Ok(line) = read_line(&s) else { return };
    let r = match serde_json::from_str::<Ask>(&line) {
        Ok(ask) => answer(api, watch, ask),
        // Not the parser's words: they can quote the request.
        Err(_) => Err("The hub service does not know this request: update it".into()),
    };
    let _ = write_line(&s, &Answer::from(r));
}

pub fn start(api: Api, watch: Arc<Watch>) {
    let path = Path::new(SOCKET_PATH);
    if !path.parent().is_some_and(Path::is_dir) {
        return; // outside systemd, like the status file
    }
    let _ = fs::remove_file(path);
    let listener = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(e) => return crate::log(format!("counter window requests off: {SOCKET_PATH}: {e}")),
    };
    // The window runs as the counter user.
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o666));
    std::thread::spawn(move || {
        for s in listener.incoming().flatten() {
            let (api, watch) = (api.clone(), watch.clone());
            std::thread::spawn(move || serve(s, &api, &watch));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staff_see_words_not_codes() {
        assert_eq!(words(ApiError::Http(403, "Wrong PIN (INVALID_PIN)".into())), "Wrong PIN");
        assert_eq!(words(ApiError::Http(400, "T1 runs app 0.2.77 (old); update (AGENT_TOO_OLD)".into())), "T1 runs app 0.2.77 (old); update");
        assert!(words(ApiError::Http(404, String::new())).contains("update first"));
    }

    #[test]
    fn a_test_ends_on_an_answer() {
        assert_eq!(finished(&json!({"status": "acked"})), None);
        assert_eq!(finished(&json!({"status": "delivered", "result": {"a": 1}})), Some(Ok(json!({"a": 1}))));
        assert_eq!(finished(&json!({"status": "failed", "result": {"error": "no cable"}})), Some(Err("no cable".into())));
    }

    #[test]
    fn requests_travel_as_one_line() {
        let a = Ask::PcSsh { station_code: "STN015".into(), enable: true, admin_identity_id: "A".into(), pin: "1".into() };
        let text = serde_json::to_string(&a).unwrap();
        assert!(text.contains(r#""op":"pc_ssh""#));
        assert!(serde_json::from_str::<Ask>(&text).unwrap() == a);
        assert!(serde_json::from_str::<Ask>(r#"{"op":"check"}"#).unwrap() == Ask::Check);
    }
}
