//! `install` and `uninstall`: binary in /usr/local/bin, settings, hub key, systemd unit.
//! Takes a café over from the Python wake helper when one is installed.

use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;
use std::process::Command;

use crate::config::{self, Config, CONFIG_PATH, HUB_KEY};

pub const BIN_PATH: &str = "/usr/local/bin/lanarchyx-hub";
pub const UNIT_PATH: &str = "/etc/systemd/system/lanarchyx-hub.service";
const UPDATE_UNIT_PATH: &str = "/etc/systemd/system/lanarchyx-hub-update.service";
pub const UNIT_NAME: &str = "lanarchyx-hub";

const PY_HOME: &str = "/opt/kungos-wake-helper";
const PY_SCRIPT: &str = "/opt/kungos-wake-helper/kungos_wake_helper.py";
const PY_UNIT: &str = "/etc/systemd/system/kungos-wake-helper.service";

pub fn unit_text() -> String {
    format!(
        "[Unit]\n\
         Description=LanARCHYX café hub (KungOS)\n\
         Wants=network-online.target\n\
         After=network-online.target docker.service\n\
         \n\
         [Service]\n\
         ExecStart={BIN_PATH} run\n\
         Restart=always\n\
         RestartSec=10\n\
         RuntimeDirectory=lanarchyx-hub\n\
         RuntimeDirectoryMode=0755\n\
         StateDirectory=lanarchyx-hub\n\
         NoNewPrivileges=yes\n\
         PrivateTmp=yes\n\
         ProtectSystem=full\n\
         ProtectHome=read-only\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n"
    )
}

fn systemctl(args: &[&str], must: bool) -> Result<(), String> {
    let st = Command::new("systemctl").args(args).status().map_err(|e| format!("systemctl: {e}"))?;
    if must && !st.success() {
        return Err(format!("systemctl {} failed", args.join(" ")));
    }
    Ok(())
}

/// The service files of this version, also after an update (`update.rs`).
pub fn write_units() -> Result<(), String> {
    require_root()?;
    for (path, text) in [(UNIT_PATH, unit_text()), (UPDATE_UNIT_PATH, crate::update::unit_text())] {
        fs::write(path, text).map_err(|e| format!("{path}: {e}"))?;
    }
    systemctl(&["daemon-reload"], true)?;
    systemctl(&["enable", UNIT_NAME, crate::update::UNIT_NAME], true)
}

fn require_root() -> Result<(), String> {
    if !nix::unistd::geteuid().is_root() {
        return Err("run as root: sudo lanarchyx-hub ...".into());
    }
    Ok(())
}

fn ask_token() -> Result<String, String> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        print!("Wake helper token from the portal (PCs page > Hub and Turn on > Add helper): ");
        io::stdout().flush().ok();
    }
    let mut line = String::new();
    stdin.lock().read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(line.trim().to_string())
}

pub struct InstallArgs {
    pub api_base: Option<String>,
    /// Read the token from stdin (prompted on a terminal). Never from argv: it would sit in
    /// shell history and the process list.
    pub new_token: bool,
    /// Set the LAN cache up as well, in the same go.
    pub cache: bool,
}

pub fn install(args: InstallArgs) -> Result<(), String> {
    require_root()?;

    // Settings: keep what is there, else take over the Python helper, else ask.
    let existing = Config::load(Path::new(CONFIG_PATH)).ok();
    let python = fs::read_to_string(PY_SCRIPT).ok().and_then(|t| config::from_python_helper(&t));
    let mut cfg = match (args.new_token, existing, python.clone()) {
        (false, Some(c), _) => {
            println!("Keeping the settings in {CONFIG_PATH}.");
            c
        }
        (false, None, Some(c)) => {
            println!("Taking over the Python wake helper's server and token.");
            c
        }
        (_, old, _) => {
            let base = old.as_ref().map(|c| c.api_base.clone()).unwrap_or_else(|| config::DEFAULT_API_BASE.into());
            let mut c = Config::new(&base, &ask_token()?);
            if let Some(o) = old {
                c.newt_container = o.newt_container;
                c.cache_container = o.cache_container;
                c.cache_dir = o.cache_dir;
                c.cache_log = o.cache_log;
                c.hub_key = o.hub_key;
                c.cache_mount = o.cache_mount;
                c.dns_container = o.dns_container;
                c.cache_failsafe = o.cache_failsafe;
                c.cache_setup_dir = o.cache_setup_dir;
                c.cache_auto_address = o.cache_auto_address;
            }
            c
        }
    };
    if let Some(base) = args.api_base {
        cfg.api_base = base.trim().trim_end_matches('/').to_string();
    }
    cfg.check()?;
    cfg.save(Path::new(CONFIG_PATH)).map_err(|e| format!("{CONFIG_PATH}: {e}"))?;

    if crate::health::ensure_key(&cfg.hub_key)? {
        println!("Made the hub key {}.", cfg.hub_key);
    } else {
        println!("Keeping the hub key {}.", cfg.hub_key);
    }

    // Binary: copy ourselves into place unless we already run from there.
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if me != Path::new(BIN_PATH) {
        let tmp = format!("{BIN_PATH}.new");
        fs::copy(&me, &tmp).map_err(|e| format!("{tmp}: {e}"))?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
        fs::rename(&tmp, BIN_PATH).map_err(|e| format!("{BIN_PATH}: {e}"))?;
    }

    // Only one of the two may poll: both would send every Turn on twice.
    if Path::new(PY_UNIT).exists() {
        systemctl(&["disable", "--now", "kungos-wake-helper"], false)?;
        fs::remove_file(PY_UNIT).map_err(|e| format!("{PY_UNIT}: {e}"))?;
        fs::remove_dir_all(PY_HOME).ok(); // held the token in plain text
        println!("Stopped and removed the Python wake helper (the hub key stays).");
    }

    open_test_port();
    write_units()?;
    systemctl(&["restart", UNIT_NAME], true)?;

    println!("lanarchyx-hub is installed and running; the portal shows the hub within a minute.");
    println!("Hub key fingerprint: {}", fingerprint(&cfg.hub_key).unwrap_or_else(|| "(ssh-keygen -lf could not read it)".into()));
    println!("An admin can now switch SSH access on for this café on the portal (PCs > Hub and Turn on).");
    println!("Then, from here: sudo ssh -i {} <Windows admin user>@<PC address>", cfg.hub_key);
    if args.cache {
        println!("\nLAN cache:");
        crate::cache::setup(CONFIG_PATH, false)?;
    } else if !Path::new(&cfg.cache_setup_dir).join(".env").exists() {
        println!("LAN cache: not set up. With the cache drive mounted at {}: sudo lanarchyx-hub cache setup", cfg.cache_mount);
    }
    Ok(())
}

/// PCs test their cable against the hub on this port. Only the café network is let in, and only
/// when this box uses ufw; the service refuses other networks itself as well.
fn open_test_port() {
    let active = Command::new("ufw").arg("status").output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("Status: active"));
    let Some(net) = crate::health::lan_ip().ok().and_then(|ip| cafe_net(&ip)) else { return };
    if !active {
        return;
    }
    let port = crate::lantest::PORT.to_string();
    let ok = Command::new("ufw")
        .args(["allow", "proto", "tcp", "from", &net, "to", "any", "port", &port, "comment", "KungOS PC cable test"])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        println!("Could not open port {port} for {net}: PCs cannot test their cable to the hub.");
    }
}

fn cafe_net(ip: &str) -> Option<String> {
    let ip: std::net::Ipv4Addr = ip.parse().ok()?;
    let [a, b, c, _] = ip.octets();
    ip.is_private().then(|| format!("{a}.{b}.{c}.0/24"))
}

pub fn fingerprint(key: &str) -> Option<String> {
    let out = Command::new("ssh-keygen").args(["-lf", &format!("{key}.pub")]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace().nth(1).map(str::to_string)
}

pub fn uninstall(keep_key: bool) -> Result<(), String> {
    require_root()?;
    systemctl(&["disable", "--now", UNIT_NAME, crate::update::UNIT_NAME], false)?;
    fs::remove_dir_all(crate::update::DIR).ok();
    for path in [UNIT_PATH, UPDATE_UNIT_PATH, BIN_PATH] {
        if Path::new(path).exists() {
            fs::remove_file(path).map_err(|e| format!("{path}: {e}"))?;
        }
    }
    let key = Config::load(Path::new(CONFIG_PATH)).map(|c| c.hub_key).unwrap_or_else(|_| HUB_KEY.into());
    fs::remove_dir_all(Path::new(CONFIG_PATH).parent().unwrap()).ok();
    if !keep_key {
        fs::remove_dir_all(Path::new(&key).parent().unwrap()).ok();
    }
    systemctl(&["daemon-reload"], false)?;
    println!("lanarchyx-hub removed{}.", if keep_key { " (hub key kept)" } else { "" });
    println!("Remove the helper on the portal too, so its key comes off the PCs.");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_private_network_is_let_in() {
        assert_eq!(super::cafe_net("192.168.2.138").as_deref(), Some("192.168.2.0/24"));
        assert_eq!(super::cafe_net("100.106.251.47"), None);
    }

    #[test]
    fn unit_runs_the_installed_binary_with_a_runtime_dir() {
        let u = super::unit_text();
        assert!(u.contains("ExecStart=/usr/local/bin/lanarchyx-hub run"));
        assert!(u.contains("RuntimeDirectory=lanarchyx-hub"));
        assert!(u.contains("WantedBy=multi-user.target"));
    }
}
