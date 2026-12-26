//! The LAN cache's setup and its addresses.
//!
//! `lanarchyx-hub cache setup` builds LanCache on a new hub (Docker, port 53, settings,
//! containers, test). LanCache itself has two addresses in its settings: LANCACHE_IP, where
//! the PCs are sent for game downloads (this box), and UPSTREAM_DNS (the café router). Both
//! go wrong when the box moves to another network, and then every game download on a PC
//! using it fails. So the running service keeps them right (`AddressKeeper`).

use std::fs;
use std::io;
use std::net::{Ipv4Addr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::dns;
use crate::failsafe::{cache_problem, is_mount, set_marker};
use crate::health::{lan_ip, service_running};

const COMPOSE: &str = include_str!("../../packaging/lancache/docker-compose.yml");
const EVERY: Duration = Duration::from_secs(20);
/// The same wrong address this many checks in a row before the containers are changed.
const CHECKS_BEFORE_CHANGE: u32 = 3;
/// Service names in docker-compose.yml.
const SVC_DNS: &str = "dns";
const SVC_CACHE: &str = "monolithic";
/// A name LanCache answers with its own address (Steam looks for a cache under it).
const GAME_HOST: &str = "lancache.steamcontent.com";
const RESOLVED_CONF: &str = "/etc/systemd/resolved.conf.d/no-stub.conf";
const RESOLV_FULL: &str = "/run/systemd/resolve/resolv.conf";
const GIB: u64 = 1 << 30;

// ---- the network this box is on

/// The router: gateway of the default route with the lowest metric in /proc/net/route.
fn router_from(table: &str) -> Option<Ipv4Addr> {
    table
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let gateway = u32::from_str_radix(f.get(2)?, 16).ok()?;
            let metric: u32 = f.get(6)?.parse().ok()?;
            (f[1] == "00000000" && *f.get(7)? == "00000000" && gateway != 0)
                .then(|| (metric, Ipv4Addr::from(gateway.to_le_bytes())))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, ip)| ip)
}

pub fn router() -> Option<Ipv4Addr> {
    router_from(&fs::read_to_string("/proc/net/route").ok()?)
}

/// This box's address on the café network. A VPN's address (Tailscale 100.x) or a public one
/// is refused: the PCs could not use it.
fn cafe_ip() -> Result<Ipv4Addr, String> {
    let ip: Ipv4Addr = lan_ip()?.parse().map_err(|_| "no IPv4 address".to_string())?;
    if ip.is_private() { Ok(ip) } else { Err(format!("{ip} is not a café network address")) }
}

/// DNS servers this box was given (by the router's DHCP), in order.
fn given_dns() -> Vec<Ipv4Addr> {
    let text = fs::read_to_string(RESOLV_FULL).or_else(|_| fs::read_to_string("/etc/resolv.conf"));
    nameservers(&text.unwrap_or_default())
}

fn nameservers(text: &str) -> Vec<Ipv4Addr> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver")?.trim().parse::<Ipv4Addr>().ok())
        .filter(|ip| !ip.is_loopback())
        .collect()
}

/// Servers the cache may ask, best first: the router, then what DHCP gave. Never this box:
/// once the router hands the hub out as DNS, the hub is given itself, and would ask itself.
fn upstream_candidates(own: Ipv4Addr, router: Option<Ipv4Addr>, given: &[Ipv4Addr]) -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = Vec::new();
    for ip in router.into_iter().chain(given.iter().copied()) {
        if ip != own && !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

fn find_upstream(own: Ipv4Addr) -> Option<Ipv4Addr> {
    upstream_candidates(own, router(), &given_dns()).into_iter().find(|ip| dns::answers(*ip))
}

// ---- LanCache's settings (.env)

/// A setting may hold several addresses ("a b" or "a;b").
fn addresses(value: &str) -> Vec<Ipv4Addr> {
    value.split([' ', ';', ',']).filter_map(|s| s.trim().parse().ok()).collect()
}

fn get(env: &str, key: &str) -> Option<String> {
    env.lines().find_map(|l| Some(l.trim().strip_prefix(key)?.strip_prefix('=')?.trim().to_string()))
}

/// `env` with `key` set; every other line, comments too, stays as it was.
fn set(env: &str, key: &str, value: &str) -> String {
    let mut found = false;
    let mut out: Vec<String> = env
        .lines()
        .map(|l| {
            if l.trim().strip_prefix(key).is_some_and(|r| r.starts_with('=')) {
                found = true;
                format!("{key}={value}")
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        out.push(format!("{key}={value}"));
    }
    out.join("\n") + "\n"
}

fn write_whole(path: &Path, text: &str) -> io::Result<()> {
    let tmp = path.with_file_name(format!(
        "{}.new",
        path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
    ));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)
}

/// Cache size limit in GiB: most of a drive of its own, or a good part of what is free when
/// the cache shares the system disk.
fn cache_gib(total: u64, free: u64, own_drive: bool) -> u64 {
    if own_drive { total / 100 * 93 / GIB } else { free / 100 * 70 / GIB }
}

fn new_env(ip: Ipv4Addr, upstream: Ipv4Addr, root: &Path, gib: u64, tz: &str) -> String {
    format!(
        "# LanCache settings, written by `lanarchyx-hub cache setup`.\n\
         # The hub keeps LANCACHE_IP (this box) and UPSTREAM_DNS (the router) right by itself;\n\
         # cache_auto_address = false in /etc/lanarchyx-hub/config.toml turns that off.\n\
         USE_GENERIC_CACHE=true\n\
         LANCACHE_IP={ip}\n\
         UPSTREAM_DNS={upstream}\n\
         CACHE_ROOT={}\n\
         CACHE_DISK_SIZE={gib}g\n\
         MIN_FREE_DISK=20g\n\
         CACHE_INDEX_SIZE=500m\n\
         CACHE_MAX_AGE=3650d\n\
         TZ={tz}\n",
        root.display()
    )
}

fn timezone() -> String {
    fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| p.to_string_lossy().split_once("zoneinfo/").map(|(_, z)| z.to_string()))
        .unwrap_or_else(|| "Asia/Kolkata".into())
}

// ---- containers

/// `docker compose` in the cache's folder, given up on after `secs`.
fn compose(dir: &Path, secs: u32, args: &[&str]) -> Result<(), String> {
    let out = Command::new("timeout")
        .arg(secs.to_string())
        .args(["docker", "compose", "--project-directory"])
        .arg(dir)
        .args(args)
        .env("HOME", "/var/lib/lanarchyx-hub") // systemd gives a root service no HOME
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("docker compose: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("timed out").trim();
    Err(format!("docker compose {}: {last}", args.join(" ")))
}

/// Bring the containers in line with the settings. A stopped DNS (by the failsafe or by
/// hand) is made again but stays stopped: the failsafe decides when it starts.
fn apply(cfg: &Config, dir: &Path) -> Result<(), String> {
    if service_running(&cfg.dns_container) == Some(false) {
        compose(dir, 120, &["up", "--no-start", "--pull", "never", SVC_DNS])?;
        compose(dir, 120, &["up", "-d", "--pull", "never", SVC_CACHE])
    } else {
        compose(dir, 120, &["up", "-d", "--pull", "never"])
    }
}

/// Settings as the container really has them (the file may have been edited since).
fn container_env(name: &str) -> Option<String> {
    inspect(name, "{{range .Config.Env}}{{println .}}{{end}}")
}

/// The container's address on Docker's network; None while it is stopped.
fn container_ip(name: &str) -> Option<Ipv4Addr> {
    let text = inspect(name, "{{range .NetworkSettings.Networks}}{{println .IPAddress}}{{end}}")?;
    text.lines().find_map(|l| l.trim().parse().ok())
}

fn inspect(name: &str, format: &str) -> Option<String> {
    let out = Command::new("docker")
        .args(["inspect", "-f", format, name])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

// ---- keeping the addresses right

/// What has to change, if anything.
#[derive(Debug, Clone, PartialEq, Default)]
struct Change {
    ip: Option<Ipv4Addr>,
    upstream: Option<Ipv4Addr>,
}

/// `answers` and `find` are the network, passed in so the rules are tested on their own.
/// A working upstream is left alone even when it is not the router: someone chose it.
fn change_needed(
    lancache_ip: &str,
    upstream: &str,
    own: Ipv4Addr,
    answers: impl Fn(Ipv4Addr) -> bool,
    find: impl Fn() -> Option<Ipv4Addr>,
) -> Change {
    let ip = (!addresses(lancache_ip).contains(&own)).then_some(own);
    let current = addresses(upstream);
    let fine = current.iter().any(|u| *u != own && answers(*u));
    // Nothing answers (internet down): keep the setting rather than guess.
    let upstream = if fine { None } else { find().filter(|u| !current.contains(u)) };
    Change { ip, upstream }
}

pub struct AddressKeeper {
    next: Instant,
    seen: Change,
    streak: u32,
    /// Set while the cache would send PCs to a wrong address: the failsafe treats it like a
    /// dead cache and stops the cache DNS until it is put right.
    pub problem: Option<String>,
}

impl AddressKeeper {
    pub fn new() -> AddressKeeper {
        AddressKeeper { next: Instant::now(), seen: Change::default(), streak: 0, problem: None }
    }

    /// Run a check when one is due. Returns a line for the journal when something changed.
    pub fn tick(&mut self, cfg: &Config) -> Option<String> {
        if !cfg.cache_auto_address || Instant::now() < self.next {
            return None;
        }
        self.next = Instant::now() + EVERY;
        let dir = PathBuf::from(&cfg.cache_setup_dir);
        let env_path = dir.join(".env");
        // No LanCache set up in our folder, or no network right now: nothing to compare.
        let (Ok(env), Some(used), Ok(own)) =
            (fs::read_to_string(&env_path), container_env(&cfg.dns_container), cafe_ip())
        else {
            self.streak = 0;
            self.problem = None;
            return None;
        };
        let used_ip = get(&used, "LANCACHE_IP").unwrap_or_default();
        let used_upstream = get(&used, "UPSTREAM_DNS").unwrap_or_default();
        let change = change_needed(&used_ip, &used_upstream, own, dns::answers, || find_upstream(own));
        self.problem = change.ip.map(|ip| format!("cache set up for {used_ip}, but this hub is {ip}"));
        if change == Change::default() {
            self.streak = 0;
            self.seen = change;
            return None;
        }
        self.streak = if change == self.seen { self.streak + 1 } else { 1 };
        self.seen = change.clone();
        if self.streak < CHECKS_BEFORE_CHANGE {
            return None;
        }
        self.streak = 0;
        let mut text = env;
        let mut what = Vec::new();
        if let Some(ip) = change.ip {
            text = set(&text, "LANCACHE_IP", &ip.to_string());
            what.push(format!("hub address {used_ip} -> {ip}"));
        }
        if let Some(up) = change.upstream {
            text = set(&text, "UPSTREAM_DNS", &up.to_string());
            what.push(format!("upstream DNS {used_upstream} -> {up}"));
        }
        let what = what.join(", ");
        let done = write_whole(&env_path, &text)
            .map_err(|e| format!("{}: {e}", env_path.display()))
            .and_then(|()| apply(cfg, &dir));
        Some(match done {
            Ok(()) => {
                self.problem = None;
                format!("cache: network changed, corrected {what}")
            }
            Err(e) => format!("cache: could not correct {what}: {e}"),
        })
    }
}

// ---- setup

fn run(cmd: &str, args: &[&str]) -> Result<(), String> {
    let st = Command::new(cmd).args(args).stdin(Stdio::null()).status().map_err(|e| format!("{cmd}: {e}"))?;
    if st.success() { Ok(()) } else { Err(format!("{cmd} {} failed", args.join(" "))) }
}

fn has_compose() -> bool {
    Command::new("docker")
        .args(["compose", "version"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn ensure_docker() -> Result<(), String> {
    if !has_compose() {
        if !Path::new("/usr/bin/apt-get").exists() {
            return Err("Docker with the compose plugin is missing; install it, then run this again".into());
        }
        println!("Installing Docker...");
        run("apt-get", &["update", "-q"])?;
        run("apt-get", &["install", "-y", "-q", "docker.io", "docker-compose-v2"])?;
    }
    run("systemctl", &["enable", "--now", "docker"])
}

/// Ubuntu's own resolver sits on port 53, which the cache DNS needs.
fn free_port_53() -> Result<(), String> {
    let active = Command::new("systemctl").args(["is-active", "-q", "systemd-resolved"]).status();
    if !active.is_ok_and(|s| s.success()) || Path::new(RESOLVED_CONF).exists() {
        return Ok(());
    }
    println!("Freeing port 53 for the cache DNS (systemd-resolved keeps working).");
    let conf = Path::new(RESOLVED_CONF);
    fs::create_dir_all(conf.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(conf, "[Resolve]\nDNSStubListener=no\n").map_err(|e| format!("{RESOLVED_CONF}: {e}"))?;
    let resolv = Path::new("/etc/resolv.conf");
    // Only the link to the stub breaks; a file someone wrote by hand stays.
    if fs::read_link(resolv).is_ok_and(|t| t.ends_with("stub-resolv.conf")) {
        let tmp = Path::new("/etc/resolv.conf.new");
        let _ = fs::remove_file(tmp);
        std::os::unix::fs::symlink(RESOLV_FULL, tmp)
            .and_then(|()| fs::rename(tmp, resolv))
            .map_err(|e| format!("/etc/resolv.conf: {e}"))?;
    }
    run("systemctl", &["restart", "systemd-resolved"])
}

fn ports_free(cfg: &Config) -> Result<(), String> {
    let taken = |what: &str| Err(format!("port {what} is used by another program on this box (see: sudo ss -lntup)"));
    if service_running(&cfg.dns_container) != Some(true)
        && (UdpSocket::bind("0.0.0.0:53").is_err() || TcpListener::bind("0.0.0.0:53").is_err())
    {
        return taken("53");
    }
    if service_running(&cfg.cache_container) != Some(true) {
        for port in [80, 443] {
            if TcpListener::bind(("0.0.0.0", port)).is_err() {
                return taken(&port.to_string());
            }
        }
    }
    Ok(())
}

pub fn setup(config_path: &str, on_system_disk: bool) -> Result<(), String> {
    if !nix::unistd::geteuid().is_root() {
        return Err("run as root: sudo lanarchyx-hub cache setup".into());
    }
    let mut cfg = Config::load(Path::new(config_path))
        .map_err(|e| format!("{e}\nInstall the hub first: sudo lanarchyx-hub install"))?;
    let own = cafe_ip()?;
    let root = Path::new(&cfg.cache_dir).parent().unwrap_or(Path::new("/srv/lancache")).to_path_buf();

    // Storage. Never formats or mounts a drive: that choice stays with a person.
    let saved = cfg.clone();
    if on_system_disk {
        cfg.cache_mount = String::new();
    } else if !cfg.cache_mount.is_empty() && !is_mount(Path::new(&cfg.cache_mount)) {
        return Err(format!(
            "no drive is mounted at {}. Format and mount the cache drive there (add it to /etc/fstab\n\
             with nofail), then run this again. To keep the cache on the system disk instead:\n\
             sudo lanarchyx-hub cache setup --on-system-disk",
            cfg.cache_mount
        ));
    }
    for sub in ["cache", "logs"] {
        fs::create_dir_all(root.join(sub)).map_err(|e| format!("{}: {e}", root.join(sub).display()))?;
    }

    ensure_docker()?;
    free_port_53()?;
    ports_free(&cfg)?;

    // Settings: a new file on a new hub; on an old one only the two addresses change.
    let dir = PathBuf::from(&cfg.cache_setup_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let env_path = dir.join(".env");
    let env = match fs::read_to_string(&env_path) {
        Ok(old) => {
            println!("Keeping the cache settings in {}.", env_path.display());
            let c = change_needed(
                &get(&old, "LANCACHE_IP").unwrap_or_default(),
                &get(&old, "UPSTREAM_DNS").unwrap_or_default(),
                own,
                dns::answers,
                || find_upstream(own),
            );
            let mut text = old;
            for (key, value) in [("LANCACHE_IP", c.ip), ("UPSTREAM_DNS", c.upstream)] {
                if let Some(v) = value {
                    println!("  {key} is now {v}");
                    text = set(&text, key, &v.to_string());
                }
            }
            text
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let upstream = find_upstream(own)
                .ok_or("neither the router nor the DNS servers it gave this box answer; is the internet up?")?;
            let st = nix::sys::statvfs::statvfs(&root).map_err(|e| format!("{}: {e}", root.display()))?;
            let unit = st.fragment_size() as u64;
            let gib = cache_gib(st.blocks() as u64 * unit, st.blocks_available() as u64 * unit, !on_system_disk);
            if gib < 50 {
                return Err(format!("only {gib} GB would be left for the cache at {}; it needs 50 GB or more", root.display()));
            }
            println!("Hub {own}, upstream DNS {upstream}, up to {gib} GB of games.");
            new_env(own, upstream, &root, gib, &timezone())
        }
        Err(e) => return Err(format!("{}: {e}", env_path.display())),
    };
    write_whole(&env_path, &env).map_err(|e| format!("{}: {e}", env_path.display()))?;
    let compose_path = dir.join("docker-compose.yml");
    if !compose_path.exists() {
        write_whole(&compose_path, COMPOSE).map_err(|e| format!("{}: {e}", compose_path.display()))?;
    }
    if cfg != saved {
        cfg.save(Path::new(config_path)).map_err(|e| format!("{config_path}: {e}"))?;
        run("systemctl", &["try-restart", "lanarchyx-hub"])?;
    }

    println!("Starting the cache (the first time downloads it, a few minutes)...");
    compose(&dir, 1800, &["up", "-d"])?;
    set_marker(false); // the DNS runs again, whoever stopped it

    let until = Instant::now() + Duration::from_secs(90);
    while Instant::now() < until && !(serves_games(&cfg, own).is_ok() && heartbeat(own).is_ok()) {
        std::thread::sleep(Duration::from_secs(3));
    }
    println!();
    check(config_path)
}

// ---- check

/// The cache DNS sends game downloads to this box. Asked at the container's own address: a
/// question to LANCACHE_IP comes from LANCACHE_IP here, and LanCache gives that one address
/// the real game servers (the cache has to fetch from them), so it would look broken.
fn serves_games(cfg: &Config, own: Ipv4Addr) -> Result<(), String> {
    let dns_ip = container_ip(&cfg.dns_container).ok_or("the cache DNS is not running")?;
    let got = dns::lookup(dns_ip, GAME_HOST)?;
    if got.contains(&own) { Ok(()) } else { Err(format!("game downloads are sent to {got:?}, not to this hub ({own})")) }
}

/// LanCache's own "I am here" page.
fn heartbeat(own: Ipv4Addr) -> Result<(), String> {
    let answer = ureq::get(&format!("http://{own}/lancache-heartbeat"))
        .timeout(Duration::from_secs(4))
        .call()
        .map_err(|e| format!("the cache does not answer: {e}"))?;
    answer.header("X-LanCache-Processed-By").map(|_| ()).ok_or("something else than the cache answers on port 80".into())
}

pub fn check(config_path: &str) -> Result<(), String> {
    let cfg = Config::load(Path::new(config_path))?;
    let own = cafe_ip()?;
    let upstream = container_env(&cfg.dns_container).and_then(|e| get(&e, "UPSTREAM_DNS")).unwrap_or_default();
    let tests: [(&str, Result<(), String>); 5] = [
        ("Storage and cache container", cache_problem(&cfg).map_or(Ok(()), Err)),
        ("Cache answers", heartbeat(own)),
        ("Game downloads go to this hub", serves_games(&cfg, own)),
        ("Cache DNS answers on the network", if dns::answers(own) { Ok(()) } else { Err("the cache DNS cannot look up internet names".into()) }),
        (
            "Upstream DNS",
            if addresses(&upstream).iter().any(|u| *u != own && dns::answers(*u)) {
                Ok(())
            } else {
                Err(format!("{:?} does not answer", upstream))
            },
        ),
    ];
    let mut bad = 0;
    for (name, result) in &tests {
        match result {
            Ok(()) => println!("ok       {name}"),
            Err(e) => {
                bad += 1;
                println!("PROBLEM  {name}: {e}");
            }
        }
    }
    let given = given_dns();
    let router = router().map(|r| r.to_string()).unwrap_or_else(|| "the router".into());
    match given.iter().position(|ip| *ip == own) {
        Some(0) if given.len() > 1 => println!("ok       The router hands out this hub as first DNS, with a second one behind it"),
        Some(0) => println!("TO DO    The router hands out only this hub as DNS. Add {router} as second DNS, so the PCs keep working when the hub is off"),
        _ => println!(
            "TO DO    The router does not hand out this hub as first DNS yet, so PCs do not use the cache.\n\
             \x20        On the router ({router}): reserve {own} for this box, then DHCP DNS 1 = {own}, DNS 2 = {router}"
        ),
    }
    if bad > 0 { Err(format!("{bad} of {} cache checks failed", tests.len())) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HUB: Ipv4Addr = Ipv4Addr::new(192, 168, 2, 138);
    const ROUTER: Ipv4Addr = Ipv4Addr::new(192, 168, 2, 1);

    #[test]
    fn router_is_the_default_route_with_the_lowest_metric() {
        let t = "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n\
                 wlan0 00000000 0101A8C0 0003 0 0 600 00000000 0 0 0\n\
                 eth0 00000000 0102A8C0 0003 0 0 100 00000000 0 0 0\n\
                 eth0 0002A8C0 00000000 0001 0 0 100 00FFFFFF 0 0 0\n";
        assert_eq!(router_from(t), Some(ROUTER));
        assert_eq!(router_from("Iface Destination\n"), None);
    }

    #[test]
    fn the_hub_never_asks_itself() {
        let given = nameservers("# x\nnameserver 192.168.2.138\nnameserver 192.168.2.1\nnameserver 127.0.0.53\nnameserver fe80::1\n");
        assert_eq!(given, vec![HUB, ROUTER]);
        assert_eq!(upstream_candidates(HUB, Some(ROUTER), &given), vec![ROUTER]);
        // Set to itself: replaced even though it "answers".
        let c = change_needed("192.168.2.138", "192.168.2.138", HUB, |_| true, || Some(ROUTER));
        assert_eq!(c, Change { ip: None, upstream: Some(ROUTER) });
    }

    #[test]
    fn office_addresses_are_corrected_at_the_cafe() {
        let c = change_needed("192.168.69.240", "192.168.69.1", HUB, |ip| ip == ROUTER, || Some(ROUTER));
        assert_eq!(c, Change { ip: Some(HUB), upstream: Some(ROUTER) });
    }

    #[test]
    fn right_or_chosen_addresses_are_left_alone() {
        let none = Change::default();
        assert_eq!(change_needed("192.168.2.138", "192.168.2.1", HUB, |_| true, || Some(ROUTER)), none);
        assert_eq!(change_needed("192.168.2.138", "1.1.1.1;8.8.8.8", HUB, |_| true, || Some(ROUTER)), none);
        // internet down: nothing answers, nothing changes
        assert_eq!(change_needed("192.168.2.138", "192.168.2.1", HUB, |_| false, || None), none);
    }

    #[test]
    fn set_changes_one_line_and_keeps_the_rest() {
        let env = "# LANCACHE_IP=old note\nLANCACHE_IP=192.168.69.240\nLANCACHE_IP_X=1\nTZ=Asia/Kolkata\n";
        let new = set(env, "LANCACHE_IP", "192.168.2.138");
        assert_eq!(new, "# LANCACHE_IP=old note\nLANCACHE_IP=192.168.2.138\nLANCACHE_IP_X=1\nTZ=Asia/Kolkata\n");
        assert_eq!(get(&new, "LANCACHE_IP").as_deref(), Some("192.168.2.138"));
        assert_eq!(set("A=1\n", "B", "2"), "A=1\nB=2\n");
    }

    #[test]
    fn cache_size_leaves_room() {
        // The first hub's 2 TB drive was set to 1700g by hand.
        assert_eq!(cache_gib(1_961_100_000_000, 1_961_100_000_000, true), 1698);
        assert_eq!(cache_gib(240 * GIB, 100 * GIB, false), 70);
    }

    #[test]
    fn a_new_env_has_every_setting_the_compose_file_needs() {
        let env = new_env(HUB, ROUTER, Path::new("/srv/lancache"), 1698, "Asia/Kolkata");
        let example = include_str!("../../packaging/lancache/env.example");
        for key in example.lines().filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once('=')).map(|(k, _)| k) {
            assert!(get(&env, key).is_some(), "{key} missing");
        }
        assert!(COMPOSE.contains(&format!("  {SVC_DNS}:\n")) && COMPOSE.contains(&format!("  {SVC_CACHE}:\n")));
    }
}
