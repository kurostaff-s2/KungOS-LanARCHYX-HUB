//! What the window shows, worked out from the status file with no drawing in it, so it can
//! be tested on its own.

use lanarchyx_common::net::{Level, Probe};
use lanarchyx_common::status::{HubPc, Status, Wake};
use serde_json::Value;

/// The service writes its status at least once a minute (the hub report); older than this
/// and it has stopped or hung.
pub const STALE_AFTER_SECS: u64 = 150;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Good,
    Warn,
    Bad,
    Quiet,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Service {
    Running,
    /// File there but not written for a while, or its process is gone.
    NotUpdating(String),
    NotRunning(String),
}

impl Service {
    pub fn label(&self) -> (&'static str, Tone) {
        match self {
            Service::Running => ("Hub service running", Tone::Good),
            Service::NotUpdating(_) => ("Hub service not updating", Tone::Warn),
            Service::NotRunning(_) => ("Hub service not running", Tone::Bad),
        }
    }
}

pub fn service(status: Result<&Status, &str>, now: u64, pid_alive: impl Fn(u32) -> bool) -> Service {
    let st = match status {
        Err(_) => {
            return Service::NotRunning(
                "No status from the hub service. Check it with: systemctl status lanarchyx-hub".into(),
            )
        }
        Ok(st) => st,
    };
    if st.pid != 0 && !pid_alive(st.pid) {
        return Service::NotRunning(
            "The hub service has stopped. Start it with: sudo systemctl restart lanarchyx-hub".into(),
        );
    }
    let age = now.saturating_sub(st.updated_at);
    if age > STALE_AFTER_SECS {
        return Service::NotUpdating(format!(
            "The hub service last wrote its status {} min ago. Check: journalctl -u lanarchyx-hub",
            age / 60
        ));
    }
    Service::Running
}

/// A part of the hub (Newt, the LAN cache) from the report's `running` field. Running with
/// an error (cache storage gone, failsafe on) is a problem, not a green light.
pub fn part_state(report: Option<&Value>, key: &str) -> (&'static str, Tone) {
    let part = report.and_then(|r| r.get(key));
    let has_error = part_error(report, key).is_some();
    match part.and_then(|p| p.get("running")) {
        Some(Value::Bool(true)) if has_error => ("Problem", Tone::Warn),
        Some(Value::Bool(true)) => ("Running", Tone::Good),
        Some(Value::Bool(false)) => ("Stopped", Tone::Bad),
        _ => ("Not installed", Tone::Quiet),
    }
}

/// The part's error text from the report, if any.
pub fn part_error<'a>(report: Option<&'a Value>, key: &str) -> Option<&'a str> {
    report?.get(key)?.get("error")?.as_str().filter(|e| !e.is_empty())
}

pub fn bytes(n: u64) -> String {
    const GB: f64 = 1_000_000_000.0;
    let g = n as f64 / GB;
    if g >= 1000.0 {
        format!("{:.2} TB", g / 1000.0)
    } else if g >= 10.0 {
        format!("{g:.0} GB")
    } else {
        format!("{g:.1} GB")
    }
}

pub fn uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (d, h) {
        (0, 0) => format!("{m} min"),
        (0, _) => format!("{h} h {m} min"),
        _ => format!("{d} d {h} h"),
    }
}

/// The PC's place against the SSH access switch (the café's, or its own), in staff words.
pub fn key_state(pc: &HubPc, access_on: bool) -> (&'static str, Tone) {
    let wanted = pc.ssh_wanted.unwrap_or(access_on);
    match (pc.state.as_str(), wanted) {
        ("on", true) => ("SSH on", Tone::Good),
        ("sending", _) => ("Setting up", Tone::Warn),
        ("failed", _) => ("Setup failed", Tone::Bad),
        ("old_key", _) => ("Has an old hub key", Tone::Warn),
        ("still_on", _) => ("Key not removed yet", Tone::Warn),
        (_, true) if pc.online == Some(false) => ("On at next start", Tone::Warn),
        (_, true) => ("Not set up", Tone::Quiet),
        (_, false) => ("SSH off", Tone::Quiet),
    }
}

/// The button beside a PC's SSH state: Ok(true) turns SSH on, Ok(false) off, Err says why not.
pub fn ssh_switch(pc: &HubPc, cafe_on: bool) -> Result<bool, &'static str> {
    match pc.ssh_wanted {
        None => Err("KungOS needs its update before one PC can be switched here"),
        Some(_) if cafe_on => Err("SSH is on for every PC. An admin turns that off on the portal"),
        // A failed setup is tried again, not taken away.
        Some(true) if pc.state != "failed" => Ok(false),
        Some(_) => Ok(true),
    }
}

/// Ok when the PC can test its network now, else why not.
pub fn can_test(pc: &HubPc) -> Result<(), &'static str> {
    if pc.online == Some(true) { Ok(()) } else { Err("The PC is off") }
}

pub fn level_tone(level: Level) -> Tone {
    match level {
        Level::Bad => Tone::Bad,
        Level::Warn => Tone::Warn,
    }
}

/// "0.8 ms", with the loss when there is any, or "no answer".
pub fn probe(p: Option<&Probe>) -> (String, Tone) {
    let Some(p) = p.filter(|p| p.loss_pct.is_some()) else { return ("-".into(), Tone::Quiet) };
    let loss = p.loss_pct.unwrap_or(0.0);
    match p.ms {
        None => ("no answer".into(), Tone::Bad),
        Some(ms) if loss > 0.0 => (format!("{ms:.1} ms, {loss:.0}% lost"), Tone::Warn),
        Some(ms) => (format!("{ms:.1} ms"), Tone::Good),
    }
}

pub fn mbps(v: Option<f64>) -> String {
    v.map(|v| if v >= 10.0 { format!("{v:.0} Mbit/s") } else { format!("{v:.1} Mbit/s") }).unwrap_or_else(|| "no answer".into())
}

/// A PC's network test (iStation `net_test`) as lines: what is wrong first, then the numbers.
pub fn pc_test_lines(r: &Value) -> Vec<(String, Tone)> {
    let mut out: Vec<(String, Tone)> = r["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let tone = if f["level"] == "bad" { Tone::Bad } else { Tone::Warn };
            Some((f["text"].as_str()?.to_string(), tone))
        })
        .collect();
    if out.is_empty() {
        out.push(("No problems found".into(), Tone::Good));
    }
    for (name, part) in [("Internet", &r["internet"]), ("Cable to this hub", &r["hub"])] {
        if !part.is_object() {
            continue;
        }
        let ping = part["ping_ms"].as_f64().map(|ms| format!("{ms:.1} ms")).unwrap_or_else(|| "no answer".into());
        let loss = part["loss_pct"].as_f64().filter(|l| *l > 0.0).map(|l| format!(", {l:.0}% lost")).unwrap_or_default();
        out.push((
            format!("{name}: {} down, {} up, ping {ping}{loss}", mbps(part["down_mbps"].as_f64()), mbps(part["up_mbps"].as_f64())),
            Tone::Quiet,
        ));
    }
    for l in r["links"].as_array().into_iter().flatten().filter(|l| l["connected"] == true) {
        out.push((format!("Network port: {}, {} Mbit/s", l["adapter"].as_str().unwrap_or("?"), l["speed_mbps"]), Tone::Quiet));
    }
    out
}

pub fn power(pc: &HubPc) -> (&'static str, Tone) {
    match pc.online {
        Some(true) => ("On", Tone::Good),
        Some(false) => ("Off", Tone::Quiet),
        None => ("Unknown", Tone::Quiet),
    }
}

/// Ok(mac) when Power on can be pressed, else why not.
pub fn can_wake(pc: &HubPc) -> Result<String, &'static str> {
    let mac = pc.mac_address.as_deref().map(str::trim).unwrap_or("");
    if mac.is_empty() {
        return Err("KungOS has no network card address for this PC yet");
    }
    if pc.online == Some(true) {
        return Err("Already on");
    }
    Ok(mac.to_string())
}

/// The service's Turn on log and this window's own, newest first.
pub fn recent_wakes(service: &[Wake], here: &[Wake], max: usize) -> Vec<(Wake, &'static str)> {
    let mut all: Vec<(Wake, &'static str)> = service
        .iter()
        .map(|w| (w.clone(), "portal"))
        .chain(here.iter().map(|w| (w.clone(), "counter")))
        .collect();
    all.sort_by_key(|w| std::cmp::Reverse(w.0.at));
    all.truncate(max);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(updated_at: u64, pid: u32) -> Status {
        Status { updated_at, pid, ..Default::default() }
    }

    #[test]
    fn service_reads_running_stale_and_gone() {
        assert_eq!(service(Ok(&st(1000, 5)), 1060, |_| true), Service::Running);
        assert!(matches!(service(Ok(&st(1000, 5)), 1200, |_| true), Service::NotUpdating(_)));
        assert!(matches!(service(Ok(&st(1000, 5)), 1010, |_| false), Service::NotRunning(_)));
        assert!(matches!(service(Err("missing"), 0, |_| true), Service::NotRunning(_)));
    }

    #[test]
    fn parts_read_running_stopped_missing() {
        let r = serde_json::json!({"newt": {"running": true}, "cache": {"running": null}});
        assert_eq!(part_state(Some(&r), "newt").0, "Running");
        assert_eq!(part_state(Some(&r), "cache").0, "Not installed");
        assert_eq!(part_state(None, "newt").0, "Not installed");
    }

    #[test]
    fn running_with_an_error_is_a_problem() {
        let r = serde_json::json!({"cache": {"running": true, "error": "cache storage not mounted at /srv/lancache"}});
        assert_eq!(part_state(Some(&r), "cache"), ("Problem", Tone::Warn));
        assert_eq!(part_error(Some(&r), "cache"), Some("cache storage not mounted at /srv/lancache"));
        let ok = serde_json::json!({"cache": {"running": true, "error": ""}});
        assert_eq!(part_state(Some(&ok), "cache").0, "Running");
        assert_eq!(part_error(Some(&ok), "cache"), None);
    }

    #[test]
    fn sizes_and_uptime_read_naturally() {
        assert_eq!(bytes(1_500_000_000_000), "1.50 TB");
        assert_eq!(bytes(250_000_000_000), "250 GB");
        assert_eq!(bytes(2_340_000_000), "2.3 GB");
        assert_eq!(uptime(59 * 60), "59 min");
        assert_eq!(uptime(3 * 3600 + 120), "3 h 2 min");
        assert_eq!(uptime(2 * 86_400 + 5 * 3600), "2 d 5 h");
    }

    #[test]
    fn wake_needs_a_mac_and_a_pc_that_is_off() {
        let mut pc = HubPc { online: Some(false), ..Default::default() };
        assert!(can_wake(&pc).is_err());
        pc.mac_address = Some("00:11:22:33:44:55".into());
        assert_eq!(can_wake(&pc).unwrap(), "00:11:22:33:44:55");
        pc.online = Some(true);
        assert_eq!(can_wake(&pc), Err("Already on"));
    }

    #[test]
    fn key_state_follows_the_switch() {
        let mut pc = HubPc { state: "off".into(), ..Default::default() };
        assert_eq!(key_state(&pc, false).0, "SSH off");
        assert_eq!(key_state(&pc, true).0, "Not set up");
        pc.ssh_wanted = Some(true); // this PC alone
        pc.online = Some(false);
        assert_eq!(key_state(&pc, false).0, "On at next start");
        pc.state = "on".into();
        assert_eq!(key_state(&pc, false).0, "SSH on");
    }

    #[test]
    fn ssh_button_says_why_it_cannot_be_pressed() {
        let mut pc = HubPc { state: "off".into(), ..Default::default() };
        assert!(ssh_switch(&pc, false).unwrap_err().contains("update"));
        pc.ssh_wanted = Some(false);
        assert_eq!(ssh_switch(&pc, false), Ok(true));
        pc.ssh_wanted = Some(true);
        assert_eq!(ssh_switch(&pc, false), Ok(false));
        assert!(ssh_switch(&pc, true).is_err());
        pc.state = "failed".into();
        assert_eq!(ssh_switch(&pc, false), Ok(true));
    }

    #[test]
    fn pings_read_as_words() {
        let p = |ms, loss_pct| Probe { ms, loss_pct, ..Default::default() };
        assert_eq!(probe(None).0, "-");
        assert_eq!(probe(Some(&p(None, Some(100.0)))), ("no answer".into(), Tone::Bad));
        assert_eq!(probe(Some(&p(Some(0.84), Some(0.0)))), ("0.8 ms".into(), Tone::Good));
        assert_eq!(probe(Some(&p(Some(3.0), Some(10.0)))).0, "3.0 ms, 10% lost");
    }

    #[test]
    fn a_pc_test_leads_with_what_is_wrong() {
        let r = serde_json::json!({
            "findings": [{"level": "bad", "text": "The cable runs at 100 Mbit/s"}],
            "internet": {"down_mbps": 94.2, "up_mbps": 9.31, "ping_ms": 2.0, "loss_pct": 0},
            "hub": null, "links": [{"adapter": "Realtek", "connected": true, "speed_mbps": 100}, {"connected": false}],
        });
        let t: Vec<String> = pc_test_lines(&r).into_iter().map(|l| l.0).collect();
        assert_eq!(t, ["The cable runs at 100 Mbit/s", "Internet: 94 Mbit/s down, 9.3 Mbit/s up, ping 2.0 ms",
                       "Network port: Realtek, 100 Mbit/s"]);
        assert_eq!(pc_test_lines(&serde_json::json!({}))[0].0, "No problems found");
    }

    #[test]
    fn recent_wakes_merge_newest_first() {
        let w = |at, code: &str| Wake { at, station_code: code.into(), ..Default::default() };
        let got = recent_wakes(&[w(10, "A"), w(30, "C")], &[w(20, "B")], 2);
        assert_eq!(got.iter().map(|x| x.0.station_code.as_str()).collect::<Vec<_>>(), ["C", "B"]);
        assert_eq!(got[1].1, "counter");
    }
}
