//! lanarchyx-hub: the café hub service on the counter PC (Linux).
//!
//! It stands in for the Python wake helper: it polls KungOS for Turn on commands and sends
//! Wake-on-LAN, and once a minute reports its LAN address, SSH key, Newt and LAN cache
//! health. With SSH access switched on for the café on the portal, every PC lets this hub's
//! key in from this hub's address (app 0.2.69+).
//!
//!   lanarchyx-hub install [--api-base URL] [--new-token] [--cache]   (root; token read from stdin)
//!   lanarchyx-hub cache setup [--on-system-disk]          (root) build the LAN cache
//!   lanarchyx-hub cache check                             (root) test it
//!   lanarchyx-hub uninstall [--keep-key]                  (root)
//!   lanarchyx-hub run [--config PATH]                     (what systemd starts)
//!   lanarchyx-hub status                                  last state, from the running service
//!   lanarchyx-hub wake <MAC>                              send one Turn on by hand
//!   lanarchyx-hub report                                  print the report without sending it
//!   lanarchyx-hub network                                 (root) check the café network once
//!   lanarchyx-hub speedtest                               internet speed from here

mod api;
mod cache;
mod config;
mod dns;
mod failsafe;
mod health;
mod install;
mod lantest;
mod netwatch;
mod package;
mod panel;
mod rawnet;
mod speed;
mod status;
mod update;

use lanarchyx_common::wol;

use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use api::{Api, ApiError};
use config::{Config, CONFIG_PATH};
use status::Track;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_POLL: Duration = Duration::from_secs(3);
const DEFAULT_REPORT: Duration = Duration::from_secs(60);
const AFTER_ERROR: Duration = Duration::from_secs(15);
const AFTER_REFUSED: Duration = Duration::from_secs(300);

fn usage() -> &'static str {
    "lanarchyx-hub (LanARCHYX café hub for KungOS)\n\
     \n\
     usage:\n\
     \x20 sudo lanarchyx-hub install [--api-base URL] [--new-token] [--cache]\n\
     \x20 sudo lanarchyx-hub cache setup [--on-system-disk]\n\
     \x20 sudo lanarchyx-hub cache check\n\
     \x20 sudo lanarchyx-hub uninstall [--keep-key]\n\
     \x20 lanarchyx-hub status\n\
     \x20 sudo lanarchyx-hub report\n\
     \x20 lanarchyx-hub wake <MAC>\n\
     \x20 sudo lanarchyx-hub network\n\
     \x20 lanarchyx-hub speedtest\n\
     \x20 lanarchyx-hub run [--config PATH]\n\
     \x20 lanarchyx-hub --version"
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let value = |name: &str| {
        args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
    };
    let config_path = value("--config").unwrap_or_else(|| CONFIG_PATH.to_string());
    let result = match args.first().map(String::as_str) {
        Some("--version") | Some("-V") => {
            println!("lanarchyx-hub {VERSION}");
            Ok(())
        }
        Some("install") => install::install(install::InstallArgs {
            api_base: value("--api-base"),
            new_token: flag("--new-token"),
            cache: flag("--cache"),
        }),
        Some("uninstall") => install::uninstall(flag("--keep-key")),
        Some("cache") => match args.get(1).map(String::as_str) {
            Some("setup") => cache::setup(&config_path, flag("--on-system-disk")),
            Some("check") => cache::check(&config_path),
            _ => Err("use: cache setup, or cache check".into()),
        },
        Some("run") => run(&config_path),
        // For the update service and packaging/release.py, not for people.
        Some("apply-update") => update::apply(),
        Some("write-units") => install::write_units(),
        Some("check-package") => match args.get(1) {
            Some(path) => package::check_file(path),
            None => Err("check-package needs a file".into()),
        },
        Some("status") => status::print(),
        Some("report") => print_report(&config_path),
        Some("network") => netwatch::print_once(),
        Some("speedtest") => speed::print(),
        Some("wake") => match args.get(1) {
            Some(mac) => health_wake(mac),
            None => Err("wake needs a MAC address".into()),
        },
        _ => {
            println!("{}", usage());
            return if args.is_empty() || flag("--help") || flag("-h") { ExitCode::SUCCESS } else { ExitCode::from(2) };
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lanarchyx-hub: {e}");
            ExitCode::FAILURE
        }
    }
}

fn health_wake(mac: &str) -> Result<(), String> {
    let n = wol::send(mac)?;
    println!("sent Turn on to {mac} ({n} packets)");
    Ok(())
}

fn print_report(config_path: &str) -> Result<(), String> {
    let cfg = Config::load(Path::new(config_path))?;
    let note = if cfg.cache_failsafe { failsafe::cache_problem(&cfg).unwrap_or_default() } else { String::new() };
    let report = health::report(&cfg, &mut health::CacheSizer::new(), &note)?;
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    Ok(())
}

/// One line in the journal (systemd adds the time).
fn log(msg: impl AsRef<str>) {
    println!("{}", msg.as_ref());
}

fn run(config_path: &str) -> Result<(), String> {
    let cfg = Config::load(Path::new(config_path))?;
    let api = Api::new(&cfg);
    let mut st = status::new_status();
    let mut sizer = health::CacheSizer::new();
    let mut addresses = cache::AddressKeeper::new();
    let mut guard = failsafe::Failsafe::new();
    let mut poll_every = DEFAULT_POLL;
    let mut report_every = DEFAULT_REPORT;
    let mut next_report = Instant::now();
    let mut last_summary = String::new();
    let mut last_report_error = String::new();
    let updater = update::Updater::new();
    let watch = netwatch::Watch::start();
    lantest::start();
    panel::start(api.clone(), watch.clone());

    log(format!("started {VERSION}, server {}", cfg.api_base));

    loop {
        if let Some(line) = addresses.tick(&cfg) {
            log(line);
        }
        if let Some(line) = guard.tick(&cfg, addresses.problem.as_deref()) {
            log(line);
        }
        let asked = watch.take_report_now();
        let network = watch.network();
        if network != st.network {
            for line in netwatch::changes(&st.network.issues, &network.issues) {
                log(line);
            }
            st.network = network;
            st.save();
        }
        if asked || Instant::now() >= next_report {
            next_report = Instant::now() + report_every;
            let outcome = match health::report(&cfg, &mut sizer, &guard.note) {
                Err(e) => Err(format!("hub report not built: {e}")),
                Ok(mut r) => {
                    r["network"] = serde_json::to_value(&st.network).unwrap_or_default();
                    if let Some(o) = updater.outcome() {
                        r["update"] = serde_json::to_value(&o).unwrap_or_default();
                    }
                    api.hub_report(&r).map(|a| (r, a)).map_err(|e| format!("hub report failed: {e}"))
                }
            };
            match outcome {
                Ok((report, answer)) => {
                    if let Some(s) = answer.report_seconds.filter(|s| (15..=600).contains(s)) {
                        report_every = Duration::from_secs(s);
                    }
                    let summary = summary(&answer);
                    if summary != last_summary {
                        log(format!("hub: {summary}"));
                        last_summary = summary;
                    }
                    last_report_error.clear();
                    watch.set_pcs(&answer.pcs);
                    watch.set_lines(&answer.line_issues);
                    updater.consider(&api, answer.update.as_ref());
                    st.reported(report, answer);
                }
                Err(msg) => {
                    if msg != last_report_error {
                        log(&msg);
                        last_report_error = msg.clone();
                    }
                    st.error(msg);
                    // Without KungOS nobody knows how the lines are now.
                    watch.set_lines(&[]);
                }
            }
            st.save();
        }

        match api.poll() {
            Ok(answer) => {
                if let Some(s) = answer.poll_seconds.filter(|s| (1..=60).contains(s)) {
                    poll_every = Duration::from_secs(s);
                }
                st.polled(&answer);
                for cmd in &answer.commands {
                    let who = if cmd.target_station_code.is_empty() { "?" } else { &cmd.target_station_code };
                    let sent = wol::send(&cmd.mac_address);
                    match &sent {
                        Ok(_) => log(format!("sent Turn on to {who} ({}), command {}", cmd.mac_address, cmd.id)),
                        Err(e) => log(format!("Turn on to {who} failed: {e}")),
                    }
                    st.woke(cmd, sent.as_ref().err().map(String::as_str));
                    if let Err(e) = api.wake_sent(cmd.id, sent.as_ref().err().map(String::as_str)) {
                        log(format!("could not tell the server about command {}: {e}", cmd.id));
                    }
                }
                if !answer.commands.is_empty() {
                    st.save();
                }
                std::thread::sleep(poll_every);
            }
            Err(ApiError::Unauthorized) => {
                log("token refused (helper removed on the portal?); trying again in 5 minutes");
                st.error("token refused: the helper was removed on the portal, or the token is wrong".into());
                st.save();
                std::thread::sleep(AFTER_REFUSED);
            }
            Err(e) => {
                log(format!("poll failed: {e}"));
                st.error(format!("cannot reach KungOS: {e}"));
                st.save();
                std::thread::sleep(AFTER_ERROR);
            }
        }
    }
}

fn summary(a: &api::HubAnswer) -> String {
    let picked = a.pcs.iter().filter(|p| p.ssh_wanted == Some(true)).count();
    if !a.ssh_access_on && picked > 0 {
        let on = a.pcs.iter().filter(|p| p.ssh_wanted == Some(true) && p.state == "on").count();
        return format!("SSH access on for {picked} picked PC{}, {on} hold the key", if picked == 1 { "" } else { "s" });
    }
    if !a.ssh_access_on {
        return "SSH access off".into();
    }
    let on = a.pcs.iter().filter(|p| p.state == "on").count();
    format!("SSH access on, {on} of {} PCs hold the key", a.pcs.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_pcs_holding_the_key() {
        let mut a = api::HubAnswer::default();
        assert_eq!(summary(&a), "SSH access off");
        a.ssh_access_on = true;
        a.pcs = vec![
            api::HubPc { state: "on".into(), ..Default::default() },
            api::HubPc { state: "off".into(), ..Default::default() },
        ];
        assert_eq!(summary(&a), "SSH access on, 1 of 2 PCs hold the key");
        a.ssh_access_on = false;
        a.pcs[0].ssh_wanted = Some(true);
        assert_eq!(summary(&a), "SSH access on for 1 picked PC, 1 hold the key");
    }
}
