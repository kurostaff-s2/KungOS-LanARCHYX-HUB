//! Cache failsafe: when the LAN cache cannot serve, stop its DNS so the café PCs fall back
//! to the router's DNS and download straight from the internet.
//!
//! LanCache's DNS tells the PCs to fetch game downloads from this box. If the cache storage
//! dies (HDD gone, SSD cache gone, volume not mounted, filesystem read-only) or the cache
//! container is down while that DNS keeps answering, every game download fails. Stopping
//! the DNS container makes the PCs' first DNS server go silent, so Windows moves to the
//! second one (the router; set on the router's DHCP), and games update directly.
//!
//! The hub only starts the DNS again if the hub itself stopped it (marker file), so a DNS
//! stopped by hand stays stopped.

use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::health::service_running;

/// The hub stopped the cache DNS while this file exists.
pub const MARKER: &str = "/var/lib/lanarchyx-hub/failsafe-dns-stopped";
pub const EVERY: Duration = Duration::from_secs(20);
/// Bad checks in a row before the DNS is stopped (rides out a container restart).
const BAD_BEFORE_STOP: u32 = 2;
/// Good checks in a row before the DNS is started again.
const GOOD_BEFORE_START: u32 = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    None,
    StopDns,
    StartDns,
}

/// What to do, from the streaks and the DNS state. Pure, so it is tested on its own.
pub fn decide(bad_streak: u32, good_streak: u32, we_stopped: bool, dns_running: Option<bool>) -> Action {
    match dns_running {
        None => Action::None, // no LanCache DNS on this box: nothing to guard
        Some(true) if bad_streak >= BAD_BEFORE_STOP => Action::StopDns,
        Some(false) if we_stopped && good_streak >= GOOD_BEFORE_START => Action::StartDns,
        _ => Action::None,
    }
}

/// Is `path` a mount point (on another device than its parent)?
pub fn is_mount(path: &Path) -> bool {
    let (Ok(me), Some(parent)) = (fs::metadata(path), path.parent()) else { return false };
    fs::metadata(parent).map(|p| p.dev() != me.dev()).unwrap_or(false)
}

/// Write, sync and remove a small file: catches a read-only or failing filesystem.
fn can_write(dir: &Path) -> Result<(), String> {
    let probe = dir.join(".lanarchyx-hub-probe");
    let res = (|| {
        let mut f = fs::File::create(&probe)?;
        f.write_all(b"ok")?;
        f.sync_all()
    })();
    let _ = fs::remove_file(&probe);
    res.map_err(|e| e.to_string())
}

/// Why the cache cannot serve, or None when it can.
pub fn cache_problem(cfg: &Config) -> Option<String> {
    let mount = Path::new(&cfg.cache_mount);
    if !cfg.cache_mount.is_empty() && !is_mount(mount) {
        return Some(format!("cache storage not mounted at {}", cfg.cache_mount));
    }
    let dir = Path::new(&cfg.cache_dir);
    if !dir.is_dir() {
        return Some(format!("cache folder {} missing", cfg.cache_dir));
    }
    if let Err(e) = can_write(dir) {
        return Some(format!("cache storage cannot be written ({e})"));
    }
    match service_running(&cfg.cache_container) {
        Some(true) => None,
        Some(false) => Some("cache container stopped".into()),
        None => Some("cache container not installed".into()),
    }
}

fn container(verb: &str, name: &str) -> Result<(), String> {
    let mut last = String::new();
    for tool in ["docker", "podman"] {
        match Command::new(tool).args([verb, name]).stdin(Stdio::null()).output() {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => last = String::from_utf8_lossy(&out.stderr).trim().to_string(),
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("{verb} {name}: {last}"))
}

pub fn set_marker(on: bool) {
    if on {
        if let Some(dir) = Path::new(MARKER).parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(MARKER, b"");
    } else {
        let _ = fs::remove_file(MARKER);
    }
}

pub struct Failsafe {
    next: Instant,
    bad: u32,
    good: u32,
    /// Text for the report's cache error; empty when all is well.
    pub note: String,
}

impl Failsafe {
    pub fn new() -> Failsafe {
        Failsafe { next: Instant::now(), bad: 0, good: 0, note: String::new() }
    }

    /// Run a check when one is due. Returns a line for the journal when something changed.
    /// `address_problem`: the cache would send PCs to a wrong address, as bad as a dead one.
    pub fn tick(&mut self, cfg: &Config, address_problem: Option<&str>) -> Option<String> {
        if !cfg.cache_failsafe || Instant::now() < self.next {
            return None;
        }
        self.next = Instant::now() + EVERY;
        let problem = cache_problem(cfg).or_else(|| address_problem.map(str::to_string));
        if problem.is_some() {
            self.bad += 1;
            self.good = 0;
        } else {
            self.good += 1;
            self.bad = 0;
        }
        let we_stopped = Path::new(MARKER).exists();
        let dns = service_running(&cfg.dns_container);
        let mut line = None;
        match decide(self.bad, self.good, we_stopped, dns) {
            Action::StopDns => match container("stop", &cfg.dns_container) {
                Ok(()) => {
                    set_marker(true);
                    line = Some(format!(
                        "failsafe: {}; stopped {} so the PCs use the router DNS",
                        problem.as_deref().unwrap_or("cache down"),
                        cfg.dns_container
                    ));
                }
                Err(e) => line = Some(format!("failsafe: could not stop the cache DNS: {e}")),
            },
            Action::StartDns => match container("start", &cfg.dns_container) {
                Ok(()) => {
                    set_marker(false);
                    line = Some(format!("failsafe: cache healthy again; started {}", cfg.dns_container));
                }
                Err(e) => line = Some(format!("failsafe: could not start the cache DNS: {e}")),
            },
            Action::None => {}
        }
        // The note goes out in the report (portal Hub tab, panel, `status`).
        let we_stopped = Path::new(MARKER).exists();
        let dns_now = service_running(&cfg.dns_container);
        self.note = match (&problem, dns_now, we_stopped) {
            (_, None, _) => problem.clone().unwrap_or_default(),
            (Some(p), Some(false), true) => format!("{p}; cache DNS stopped by the hub, PCs download directly"),
            (Some(p), Some(true), _) => format!("{p}; stopping the cache DNS"),
            (Some(p), Some(false), false) => format!("{p}; cache DNS stopped"),
            (None, Some(false), true) => "cache healthy; starting the cache DNS again".into(),
            (None, Some(false), false) => format!("cache DNS ({}) stopped: PCs are not using the cache", cfg.dns_container),
            (None, Some(true), _) => String::new(),
        };
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_dns_only_after_two_bad_checks() {
        assert_eq!(decide(1, 0, false, Some(true)), Action::None);
        assert_eq!(decide(2, 0, false, Some(true)), Action::StopDns);
    }

    #[test]
    fn starts_dns_only_when_the_hub_stopped_it_and_after_three_good_checks() {
        assert_eq!(decide(0, 2, true, Some(false)), Action::None);
        assert_eq!(decide(0, 3, true, Some(false)), Action::StartDns);
        // stopped by hand: leave it
        assert_eq!(decide(0, 9, false, Some(false)), Action::None);
    }

    #[test]
    fn does_nothing_without_a_cache_dns() {
        assert_eq!(decide(5, 0, false, None), Action::None);
        assert_eq!(decide(0, 5, true, None), Action::None);
    }

    #[test]
    fn proc_is_a_mount_and_a_missing_path_is_not() {
        assert!(is_mount(Path::new("/proc")));
        assert!(!is_mount(Path::new("/definitely-not-here")));
    }

    #[test]
    fn write_probe_cleans_up() {
        let dir = std::env::temp_dir().join(format!("lanarchyx-fs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(can_write(&dir).is_ok());
        assert!(!dir.join(".lanarchyx-hub-probe").exists());
        assert!(can_write(&dir.join("missing")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
