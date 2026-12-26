//! Keeps the service's status file (`lanarchyx_common::status`) up to date, and prints it
//! for `lanarchyx-hub status`.

use serde_json::Value;
use std::path::Path;

use crate::api::{HubAnswer, PollAnswer, WakeCommand};
use lanarchyx_common::status::{ago, now, Status, Wake, KEEP_WAKES, STATUS_PATH};

pub fn new_status() -> Status {
    Status {
        version: env!("CARGO_PKG_VERSION").into(),
        pid: std::process::id(),
        started_at: now(),
        ..Default::default()
    }
}

pub trait Track {
    fn polled(&mut self, a: &PollAnswer);
    fn reported(&mut self, report: Value, a: HubAnswer);
    fn error(&mut self, msg: String);
    fn woke(&mut self, cmd: &WakeCommand, error: Option<&str>);
    fn save(&mut self);
    fn server_ok(&mut self);
}

impl Track for Status {
    fn server_ok(&mut self) {
        self.server_ok_at = Some(now());
        self.last_error = None;
        self.last_error_at = None;
    }

    fn polled(&mut self, a: &PollAnswer) {
        if !a.cafe_code.is_empty() {
            self.cafe_code = a.cafe_code.clone();
            self.helper = a.helper.clone();
        }
        // A good poll clears a poll error, not a report error from this same minute.
        if self.last_error.as_deref().is_some_and(|e| e.starts_with("hub report")) {
            self.server_ok_at = Some(now());
        } else {
            self.server_ok();
        }
    }

    fn reported(&mut self, report: Value, a: HubAnswer) {
        self.server_ok();
        if !a.cafe_code.is_empty() {
            self.cafe_code = a.cafe_code;
            self.helper = a.helper;
        }
        self.ssh_access_on = a.ssh_access_on;
        self.key_fingerprint = a.key_fingerprint;
        self.pcs = a.pcs;
        self.report = Some(report);
        self.report_at = Some(now());
    }

    fn error(&mut self, msg: String) {
        self.last_error = Some(msg);
        self.last_error_at = Some(now());
    }

    fn woke(&mut self, cmd: &WakeCommand, error: Option<&str>) {
        self.wakes.insert(0, Wake {
            at: now(),
            station_code: cmd.target_station_code.clone(),
            mac_address: cmd.mac_address.clone(),
            error: error.map(str::to_string),
        });
        self.wakes.truncate(KEEP_WAKES);
    }

    /// Outside systemd (no /run/lanarchyx-hub) this quietly does nothing.
    fn save(&mut self) {
        self.updated_at = now();
        let path = Path::new(STATUS_PATH);
        if path.parent().is_some_and(Path::is_dir) {
            let _ = self.save_to(path);
        }
    }
}

pub fn print() -> Result<(), String> {
    if !Path::new(STATUS_PATH).exists() {
        return Err("the service is not running (systemctl status lanarchyx-hub)".into());
    }
    let st = Status::load(Path::new(STATUS_PATH))?;
    println!("lanarchyx-hub {} (pid {})", st.version, st.pid);
    println!("Café:        {} {}", st.cafe_code, if st.helper.is_empty() { String::new() } else { format!("({})", st.helper) });
    println!("Server:      answered {}", ago(st.server_ok_at));
    if let Some(e) = &st.last_error {
        println!("Problem:     {e} ({})", ago(st.last_error_at));
    }
    println!("SSH access:  {}", if st.ssh_access_on { "on" } else { "off" });
    if !st.key_fingerprint.is_empty() {
        println!("Hub key:     {}", st.key_fingerprint);
    }
    if let Some(r) = &st.report {
        let part = |k: &str| -> String {
            let v = &r[k];
            match v["running"].as_bool() {
                Some(true) => "running".into(),
                Some(false) => "stopped".into(),
                None => "not installed".into(),
            }
        };
        println!("LAN address: {}", r["lan_ip"].as_str().unwrap_or("?"));
        println!("Newt:        {}", part("newt"));
        let mut cache = part("cache");
        if let Some(h) = r["cache"]["hit_rate"].as_f64() {
            cache += &format!(", {}% hits", (h * 100.0).round());
        }
        if let Some(f) = r["cache"]["disk_free_bytes"].as_u64() {
            cache += &format!(", {} GB free", f / 1_000_000_000);
        }
        if let Some(e) = r["cache"]["error"].as_str().filter(|e| !e.is_empty()) {
            cache += &format!(" ({e})");
        }
        println!("LAN cache:   {cache}");
        println!("Reported:    {}", ago(st.report_at));
        if let Some(state) = r["update"]["state"].as_str() {
            let error = r["update"]["error"].as_str().unwrap_or("");
            println!("Update:      {} {state}{}{error}", r["update"]["version"].as_str().unwrap_or("?"), if error.is_empty() { "" } else { ": " });
        }
    }
    if !st.pcs.is_empty() {
        println!("\nPCs ({}):", st.pcs.len());
        for p in &st.pcs {
            println!(
                "  {:<8} {:<16} {:<15} {:<7} {}",
                p.station_code,
                p.name,
                p.ipv4.as_deref().filter(|s| !s.is_empty()).unwrap_or("-"),
                match p.online { Some(true) => "online", Some(false) => "off", None => "?" },
                p.state
            );
        }
    }
    if !st.wakes.is_empty() {
        println!("\nLast Turn on:");
        for w in st.wakes.iter().take(5) {
            let how = w.error.as_deref().map(|e| format!("failed: {e}")).unwrap_or_else(|| "sent".into());
            println!("  {:<8} {} {} ({})", w.station_code, w.mac_address, how, ago(Some(w.at)));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_wakes_first() {
        let mut st = new_status();
        for i in 0..25 {
            let cmd = WakeCommand { id: i, mac_address: "00:11:22:33:44:55".into(), ipv4: String::new(), target_station_code: format!("STN{i:03}") };
            st.woke(&cmd, None);
        }
        assert_eq!(st.wakes.len(), KEEP_WAKES);
        assert_eq!(st.wakes[0].station_code, "STN024");
    }

    #[test]
    fn a_good_report_clears_the_error() {
        let mut st = new_status();
        st.error("cannot reach KungOS".into());
        st.reported(serde_json::json!({}), HubAnswer { ssh_access_on: true, ..Default::default() });
        assert!(st.last_error.is_none());
        assert!(st.ssh_access_on);
    }

    #[test]
    fn a_good_poll_keeps_a_report_error() {
        let mut st = new_status();
        st.error("hub report failed: HTTP 400".into());
        st.polled(&PollAnswer::default());
        assert!(st.last_error.is_some());
    }
}
