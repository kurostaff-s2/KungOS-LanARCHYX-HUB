//! What the hub reports each minute: its LAN address, its SSH key, Newt, the LAN cache and
//! the host. Field names match `cafe_hub.clean_status` on the server.

use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, UdpSocket};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::config::Config;

/// The address this machine uses on the café network: the source of its default route.
/// No packet is sent; connecting a UDP socket only looks the route up.
pub fn lan_ip() -> Result<String, String> {
    let s = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    s.connect("192.0.2.1:9").map_err(|e| format!("no default route: {e}"))?;
    match s.local_addr().map_err(|e| e.to_string())?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Ok(ip.to_string()),
        other => Err(format!("no IPv4 address on the default route ({other})")),
    }
}

pub fn public_key(key_path: &str) -> Result<String, String> {
    let path = format!("{key_path}.pub");
    fs::read_to_string(&path)
        .map(|s| s.trim().to_string())
        .map_err(|e| format!("{path}: {e} (run `lanarchyx-hub install` to make the hub key)"))
}

/// Make the hub's SSH key if it is missing (ssh-keygen, ed25519, no passphrase, root only).
pub fn ensure_key(key_path: &str) -> Result<bool, String> {
    use std::os::unix::fs::PermissionsExt;
    let key = Path::new(key_path);
    let dir = key.parent().unwrap_or(Path::new("/"));
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let made = !key.exists();
    if made {
        let out = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "kungos-cafe-hub", "-f", key_path])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("ssh-keygen: {e} (install OpenSSH: pacman -S openssh)"))?;
        if !out.status.success() {
            return Err(format!("ssh-keygen failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    fs::set_permissions(key, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    Ok(made)
}

/// Some(true/false) for a container (docker, then podman) or systemd unit by that name;
/// None when neither knows it.
pub fn service_running(name: &str) -> Option<bool> {
    for tool in ["docker", "podman"] {
        let out = Command::new(tool)
            .args(["inspect", "-f", "{{.State.Running}}", name])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(out) = out {
            if out.status.success() {
                return Some(String::from_utf8_lossy(&out.stdout).trim() == "true");
            }
        }
    }
    // `is-active` says "inactive" for a unit that does not exist, so ask for the load state too.
    let out = Command::new("systemctl")
        .args(["show", "--property=LoadState,ActiveState", name])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    unit_state(&String::from_utf8_lossy(&out.stdout))
}

fn unit_state(show: &str) -> Option<bool> {
    let field = |k: &str| show.lines().find_map(|l| l.strip_prefix(k)).map(str::trim);
    match (field("LoadState=")?, field("ActiveState=")?) {
        ("not-found", _) | ("masked", _) => None,
        (_, active) => Some(active == "active"),
    }
}

pub fn disk_free(path: &str) -> Option<u64> {
    let st = nix::sys::statvfs::statvfs(path).ok()?;
    Some(st.blocks_available() as u64 * st.fragment_size() as u64)
}

fn dir_size(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.blocks() * 512; // space used on disk, as du counts it
            }
        }
    }
    total
}

/// Share of cache traffic served from the cache, by bytes, over the last part of the
/// lancache access log. Its format ends with "$upstream_cache_status" "$host" "$http_range",
/// with the body size after the status code. None when the log has no HIT or MISS lines.
pub fn hit_rate_from_log(text: &str) -> Option<f64> {
    let (mut hit, mut miss) = (0u64, 0u64);
    for line in text.lines() {
        let quoted: Vec<&str> = line.split('"').collect();
        // [.., request, " status bytes ", referer, " ", ua, " ", cache_status, " ", host, ...]
        if quoted.len() < 8 {
            continue;
        }
        let bytes = quoted[2].split_whitespace().nth(1).and_then(|b| b.parse::<u64>().ok()).unwrap_or(0);
        let status = quoted.iter().skip(3).step_by(2).find(|s| matches!(**s, "HIT" | "MISS"));
        match status {
            Some(&"HIT") => hit += bytes,
            Some(&"MISS") => miss += bytes,
            _ => {}
        }
    }
    let total = hit + miss;
    (total > 0).then(|| ((hit as f64 / total as f64) * 1000.0).round() / 1000.0)
}

fn log_tail(path: &str, max: u64) -> Option<String> {
    let mut f = fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(max))).ok()?;
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    // drop the first, probably partial, line when we started mid-file
    Some(if len > max { text.split_once('\n').map(|(_, r)| r.to_string()).unwrap_or_default() } else { text })
}

pub fn os_name() -> String {
    fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|t| {
            t.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME=").map(|v| v.trim_matches('"').to_string()))
        })
        .unwrap_or_else(|| "Linux".into())
}

fn uptime_seconds() -> Option<u64> {
    let t = fs::read_to_string("/proc/uptime").ok()?;
    t.split_whitespace().next()?.parse::<f64>().ok().map(|s| s as u64)
}

fn hostname() -> String {
    nix::unistd::gethostname().ok().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The cache size takes a walk over the whole cache (millions of files on a full disk), so
/// it runs on its own thread at most every 15 minutes and the report uses the last result.
pub struct CacheSizer {
    last: Arc<Mutex<Option<u64>>>,
    started: Option<Instant>,
    running: Arc<Mutex<bool>>,
}

const SIZE_EVERY: Duration = Duration::from_secs(15 * 60);

impl CacheSizer {
    pub fn new() -> CacheSizer {
        CacheSizer { last: Arc::new(Mutex::new(None)), started: None, running: Arc::new(Mutex::new(false)) }
    }

    pub fn get(&mut self, dir: &str) -> Option<u64> {
        let due = self.started.is_none_or(|t| t.elapsed() >= SIZE_EVERY);
        if due && Path::new(dir).is_dir() && !*self.running.lock().unwrap() {
            self.started = Some(Instant::now());
            *self.running.lock().unwrap() = true;
            let (last, running, dir) = (self.last.clone(), self.running.clone(), dir.to_string());
            std::thread::spawn(move || {
                let size = dir_size(Path::new(&dir));
                *last.lock().unwrap() = Some(size);
                *running.lock().unwrap() = false;
            });
        }
        *self.last.lock().unwrap()
    }
}

/// `failsafe_note` (from the cache failsafe) replaces the cache error when it says more.
pub fn report(cfg: &Config, sizer: &mut CacheSizer, failsafe_note: &str) -> Result<Value, String> {
    let lan_ip = lan_ip()?;
    let key = public_key(&cfg.hub_key)?;

    let newt_running = service_running(&cfg.newt_container);
    let newt_error = match newt_running {
        None => "not installed".to_string(),
        Some(false) => "stopped".to_string(),
        Some(true) => String::new(),
    };

    let cache_running = service_running(&cfg.cache_container);
    let cache_dir_ok = Path::new(&cfg.cache_dir).is_dir();
    let cache_error = match (cache_running, cache_dir_ok) {
        (None, _) => "not installed".to_string(),
        (Some(false), _) => "stopped".to_string(),
        (Some(true), false) => format!("cache folder {} missing", cfg.cache_dir),
        _ => String::new(),
    };
    let cache_error = if failsafe_note.is_empty() { cache_error } else { failsafe_note.to_string() };
    let hit_rate = log_tail(&cfg.cache_log, 4 << 20).and_then(|t| hit_rate_from_log(&t));

    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "lan_ip": lan_ip,
        "ssh_public_key": key,
        "newt": {
            "running": newt_running,
            // Connected/site need Pangolin's side (not set up yet): left out, not guessed.
            "error": newt_error,
        },
        "cache": {
            "running": cache_running,
            "size_bytes": if cache_dir_ok { sizer.get(&cfg.cache_dir) } else { None },
            "disk_free_bytes": if cache_dir_ok { disk_free(&cfg.cache_dir) } else { None },
            "hit_rate": hit_rate,
            "error": cache_error,
        },
        "host": {
            "hostname": hostname(),
            "os": os_name(),
            "uptime_seconds": uptime_seconds(),
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIT: &str = r#"[steam] 192.168.1.20 / - - - [10/Dec/2026:10:00:00 +0530] "GET /depot/1/chunk/a HTTP/1.1" 200 3000 "-" "Valve/Steam HTTP Client 1.0" "HIT" "cache1-del1.steamcontent.com" "-""#;
    const MISS: &str = r#"[steam] 192.168.1.21 / - - - [10/Dec/2026:10:00:01 +0530] "GET /depot/1/chunk/b HTTP/1.1" 200 1000 "-" "Valve/Steam HTTP Client 1.0" "MISS" "cache1-del1.steamcontent.com" "-""#;

    #[test]
    fn unit_state_tells_missing_from_stopped() {
        assert_eq!(unit_state("LoadState=not-found\nActiveState=inactive\n"), None);
        assert_eq!(unit_state("LoadState=loaded\nActiveState=inactive\n"), Some(false));
        assert_eq!(unit_state("LoadState=loaded\nActiveState=active\n"), Some(true));
        assert_eq!(unit_state(""), None);
    }

    #[test]
    fn hit_rate_weighs_by_bytes() {
        let text = format!("{HIT}\n{MISS}\n");
        assert_eq!(hit_rate_from_log(&text), Some(0.75));
    }

    #[test]
    fn hit_rate_is_none_without_cache_lines() {
        assert_eq!(hit_rate_from_log("garbage\n\n"), None);
    }

    #[test]
    fn lan_ip_is_ipv4_when_there_is_a_route() {
        if let Ok(ip) = lan_ip() {
            assert!(ip.parse::<std::net::Ipv4Addr>().is_ok());
        }
    }

    #[test]
    fn dir_size_counts_files() {
        let dir = std::env::temp_dir().join(format!("lanarchyx-size-{}", std::process::id()));
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::write(dir.join("a/f"), vec![1u8; 10_000]).unwrap();
        assert!(dir_size(&dir) >= 10_000);
        fs::remove_dir_all(&dir).unwrap();
    }
}
