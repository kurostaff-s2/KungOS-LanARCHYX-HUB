//! Watches the café network from the hub and says what is wrong in staff words: the hub's own
//! cable, router, internet and DNS; two network ports cabled together (a loop); a second router
//! handing out addresses; two machines on one address; PCs that are on the network but not
//! reaching KungOS. It only looks: nothing here changes the network.

use lanarchyx_common::net::{Issue, Level, Network, Probe};
use lanarchyx_common::status::{now, HubPc};
use lanarchyx_common::wol::parse_mac;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::net::Ipv4Addr;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::rawnet::{self, mac_text, Mac};
use crate::{cache, dns, health, speed};

const EVERY: Duration = Duration::from_secs(30);
/// Asking who hands out addresses bothers the router, so less often.
const DHCP_EVERY: Duration = Duration::from_secs(300);
const INTERNET: [Ipv4Addr; 2] = [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(8, 8, 8, 8)];
const LOSS_PCT: f64 = 20.0;
const SLOW_MS: f64 = 150.0;
const DROPS_AN_HOUR: u64 = 2;
/// Checks in a row before it is said: a PC needs up to three minutes after a start to report.
const PC_SILENT_CHECKS: u32 = 10;

// ---- what was seen

#[derive(Debug, Clone, Default)]
struct Facts {
    own_ip: Option<Ipv4Addr>,
    router_ip: Option<Ipv4Addr>,
    link_up: bool,
    link_mbps: Option<u64>,
    link_drops: u64,
    router: Probe,
    internet: Probe,
    dns_ok: bool,
    looped: bool,
    who_has: BTreeMap<Ipv4Addr, BTreeSet<Mac>>,
    dhcp: BTreeSet<Ipv4Addr>,
    pcs: Vec<HubPc>,
}

fn sys(iface: &str, name: &str) -> Option<String> {
    fs::read_to_string(format!("/sys/class/net/{iface}/{name}")).ok().map(|s| s.trim().to_string())
}

/// The card behind the default route with the lowest metric (/proc/net/route).
fn iface_from(table: &str) -> Option<String> {
    table
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (*f.get(1)? == "00000000" && *f.get(7)? == "00000000" && *f.get(2)? != "00000000")
                .then(|| Some((f.get(6)?.parse::<u32>().ok()?, f[0].to_string())))?
        })
        .min()
        .map(|(_, name)| name)
}

fn read_ping(text: &str) -> (Option<f64>, Option<f64>) {
    let loss = text
        .split(',')
        .find(|p| p.contains("packet loss"))
        .and_then(|p| p.split_whitespace().next()?.trim_end_matches('%').parse().ok());
    let ms = text
        .lines()
        .find(|l| l.starts_with("rtt "))
        .and_then(|l| l.split(" = ").nth(1)?.split('/').nth(1)?.parse().ok());
    (ms, loss)
}

fn ping(to: Ipv4Addr) -> Probe {
    let out = Command::new("ping")
        .args(["-n", "-q", "-c", "10", "-i", "0.2", "-W", "1", &to.to_string()])
        .env("LC_ALL", "C")
        .output();
    let (ms, loss_pct) = match out {
        Ok(o) => read_ping(&String::from_utf8_lossy(&o.stdout)),
        Err(_) => (None, None),
    };
    Probe { address: to.to_string(), ms, loss_pct }
}

// ---- what it means

struct Found {
    issue: Issue,
    checks: u32,
}

fn found(code: &str, level: Level, checks: u32, text: impl Into<String>) -> Found {
    Found { issue: Issue { code: code.into(), level, text: text.into(), ..Default::default() }, checks }
}

fn pc_name(pc: &HubPc) -> &str {
    if pc.name.is_empty() { &pc.station_code } else { &pc.name }
}

fn meaning(f: &Facts) -> Vec<Found> {
    use Level::{Bad, Warn};
    let mut out = Vec::new();
    // Known from KungOS, so said even with the network down.
    for pc in f.pcs.iter().filter(|p| p.two_lan_ports) {
        let mut x = found("two_lan_ports", Warn, 1, format!(
            "{} has two network cables on the café network. Unplug one: Turn on and games can use the wrong one.",
            pc_name(pc)));
        x.issue.station_code = pc.station_code.clone();
        out.push(x);
    }
    if !f.link_up {
        out.push(found("link_down", Bad, 1, "The hub's network cable is unplugged, or the switch is off."));
        return out;
    }
    if let Some(m) = f.link_mbps.filter(|m| (1..1000).contains(m)) {
        out.push(found("link_slow", Warn, 2, format!(
            "The hub's cable runs at {m} Mbit/s instead of 1000. Try another cable or switch port.")));
    }
    if f.link_drops >= DROPS_AN_HOUR {
        out.push(found("link_drops", Warn, 1, format!(
            "The hub's cable dropped {} times in the last hour. Push the plug in, or change the cable.", f.link_drops)));
    }
    if f.looped {
        out.push(found("loop", Bad, 1,
            "Network loop: a cable joins two ports of the same network. Unplug the last cable that was added \
             at the café switch or a wall socket. Everything online is slow or down until then."));
    }
    let others: Vec<String> =
        f.dhcp.iter().filter(|ip| Some(**ip) != f.router_ip).map(Ipv4Addr::to_string).collect();
    if !others.is_empty() && f.router_ip.is_some() {
        out.push(found("second_router", Bad, 1, format!(
            "A second router ({}) is plugged into the café network and hands out its own addresses. PCs that \
             take one lose the internet or KungOS. Unplug it, or use its WAN port.", others.join(", "))));
    }
    for (ip, macs) in &f.who_has {
        let own = Some(*ip) == f.own_ip;
        if macs.len() + own as usize > 1 {
            let whose = if own {
                "the hub's address".to_string()
            } else if Some(*ip) == f.router_ip {
                "the router's address".to_string()
            } else {
                f.pcs.iter().find(|p| p.ipv4.as_deref() == Some(&ip.to_string()))
                    .map(|p| format!("{}'s address", pc_name(p)))
                    .unwrap_or_else(|| "one address".into())
            };
            let cards: Vec<String> = macs.iter().map(mac_text).collect();
            out.push(found(&format!("same_address_{ip}"), Bad, 2, format!(
                "Two machines use {whose} ({ip}). Both drop off at random. Network cards: {}.", cards.join(", "))));
        }
    }
    let lost = |p: &Probe| p.loss_pct.unwrap_or(0.0);
    if lost(&f.router) >= 100.0 {
        out.push(found("router_down", Bad, 2, format!(
            "The router ({}) does not answer. The whole café is offline.", f.router.address)));
        return out;
    }
    if lost(&f.router) >= LOSS_PCT {
        out.push(found("lan_loss", Bad, 2, format!(
            "The café network loses {:.0}% of packets on the way to the router.", lost(&f.router))));
        return out;
    }
    if lost(&f.internet) >= 100.0 {
        out.push(found("internet_down", Bad, 2, "No internet. The router answers, but nothing beyond it does."));
        return out;
    }
    if lost(&f.internet) >= LOSS_PCT {
        out.push(found("internet_loss", Warn, 2, format!(
            "The internet line loses {:.0}% of packets. Games will lag.", lost(&f.internet))));
    } else if let Some(ms) = f.internet.ms.filter(|ms| *ms >= SLOW_MS) {
        out.push(found("internet_slow", Warn, 2, format!("The internet line is slow to answer: {ms:.0} ms.")));
    }
    if !f.dns_ok {
        out.push(found("dns_down", Bad, 2, "The router does not look up names. Websites and game launchers will not open."));
    }
    // Only with the internet up: without it no PC reaches KungOS, and the list is old.
    for pc in f.pcs.iter().filter(|p| p.online == Some(false)) {
        let Some(ip) = pc.ipv4.as_deref().and_then(|t| t.parse::<Ipv4Addr>().ok()) else { continue };
        let Some(mac) = pc.mac_address.as_deref().and_then(|m| parse_mac(m).ok()) else { continue };
        if f.who_has.get(&ip).is_some_and(|m| m.contains(&mac)) {
            let mut x = found("pc_silent", Warn, PC_SILENT_CHECKS, format!(
                "{} is on and on the network, but its café app does not reach KungOS. Restart the PC.", pc_name(pc)));
            x.issue.station_code = pc.station_code.clone();
            out.push(x);
        }
    }
    out
}

/// Holds an issue back until it was seen `checks` times in a row, and remembers since when.
#[derive(Default)]
struct Memory(HashMap<(String, String), (u32, u64)>);

impl Memory {
    fn settle(&mut self, seen: Vec<Found>, at: u64) -> Vec<Issue> {
        let mut next = HashMap::new();
        let mut out = Vec::new();
        for f in seen {
            let key = (f.issue.code.clone(), f.issue.station_code.clone());
            let (times, since) = self.0.get(&key).copied().unwrap_or((0, at));
            next.insert(key, (times + 1, since));
            if times + 1 >= f.checks {
                out.push(Issue { since, ..f.issue });
            }
        }
        self.0 = next;
        out.sort_by_key(|i| i.level);
        out
    }
}

/// The hub's own checks and the internet line alerts from KungOS, worst first.
fn with_lines(mut n: Network, lines: &[Issue]) -> Network {
    n.issues.extend_from_slice(lines);
    n.issues.sort_by_key(|i| i.level);
    n
}

/// Lines for the journal: what is new and what is over.
pub fn changes(before: &[Issue], after: &[Issue]) -> Vec<String> {
    let same = |a: &Issue, b: &Issue| a.code == b.code && a.station_code == b.station_code;
    let new = after.iter().filter(|a| !before.iter().any(|b| same(a, b))).map(|i| format!("network: {}", i.text));
    let over = before.iter().filter(|b| !after.iter().any(|a| same(a, b))).map(|i| format!("network, over: {}", i.text));
    new.chain(over).collect()
}

// ---- the watcher

#[derive(Default)]
struct Looker {
    memory: Memory,
    dhcp: BTreeSet<Ipv4Addr>,
    dhcp_at: Option<Instant>,
    /// (when, the card's count of link changes)
    links: VecDeque<(Instant, u64)>,
}

impl Looker {
    fn drops(&mut self, changes: u64) -> u64 {
        let t = Instant::now();
        self.links.push_back((t, changes));
        while self.links.len() > 1 && t.duration_since(self.links[0].0) > Duration::from_secs(3600) {
            self.links.pop_front();
        }
        // Down and up again are two changes.
        changes.saturating_sub(self.links[0].1).div_ceil(2)
    }

    fn look(&mut self, pcs: Vec<HubPc>, all: bool) -> (Network, Vec<String>) {
        let mut trouble = Vec::new();
        let iface = fs::read_to_string("/proc/net/route").ok().and_then(|t| iface_from(&t));
        let own_ip = health::lan_ip().ok().and_then(|t| t.parse().ok());
        let mut f = Facts { own_ip, router_ip: cache::router(), pcs, ..Default::default() };
        if let Some(i) = &iface {
            f.link_up = sys(i, "carrier").as_deref() == Some("1");
            f.link_mbps = sys(i, "speed").and_then(|s| s.parse().ok());
            f.link_drops = sys(i, "carrier_changes").and_then(|s| s.parse().ok()).map(|n| self.drops(n)).unwrap_or(0);
        }
        if let (true, Some(router), Some(own), Some(i)) = (f.link_up, f.router_ip, f.own_ip, &iface) {
            let pings: Vec<_> =
                [router, INTERNET[0], INTERNET[1]].map(|ip| std::thread::spawn(move || ping(ip))).into_iter().collect();
            if let Some(mac) = sys(i, "address").and_then(|m| parse_mac(&m).ok()) {
                let mut targets: Vec<Ipv4Addr> =
                    f.pcs.iter().filter_map(|p| p.ipv4.as_deref()?.parse().ok()).filter(|ip| *ip != own).collect();
                targets.push(router);
                targets.sort();
                targets.dedup();
                match rawnet::looped(i, &mac) {
                    Ok(v) => f.looped = v,
                    Err(e) => trouble.push(e),
                }
                match rawnet::who_has(i, &mac, own, &targets) {
                    Ok(v) => f.who_has = v,
                    Err(e) => trouble.push(e),
                }
                if all || self.dhcp_at.is_none_or(|t| t.elapsed() >= DHCP_EVERY) {
                    match rawnet::dhcp_servers(i, &mac) {
                        Ok(v) => self.dhcp = v,
                        Err(e) => trouble.push(e),
                    }
                    self.dhcp_at = Some(Instant::now());
                }
            }
            f.dhcp = self.dhcp.clone();
            f.dns_ok = dns::answers(router) || dns::answers(router);
            let mut p = pings.into_iter().map(|h| h.join().unwrap_or_default());
            f.router = p.next().unwrap_or_default();
            // One of the two not answering is that server's business, not the line's.
            f.internet = p.min_by(|a, b| a.loss_pct.unwrap_or(100.0).total_cmp(&b.loss_pct.unwrap_or(100.0))).unwrap_or_default();
        }
        let at = now();
        let issues = self.memory.settle(meaning(&f), at);
        let network = Network {
            checked_at: at,
            link_mbps: if f.link_up { f.link_mbps } else { Some(0) },
            router: Some(f.router),
            internet: Some(f.internet),
            speed: None,
            issues,
        };
        (network, trouble)
    }
}

pub struct Watch {
    network: Mutex<Network>,
    pcs: Mutex<Vec<HubPc>>,
    /// From KungOS with each report's answer (codes `line_*`).
    lines: Mutex<Vec<Issue>>,
    looker: Mutex<Looker>,
    report_now: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Watch {
    pub fn start() -> Arc<Watch> {
        let w = Arc::new(Watch {
            network: Default::default(),
            pcs: Default::default(),
            lines: Default::default(),
            looker: Default::default(),
            report_now: AtomicBool::new(false),
        });
        let me = w.clone();
        std::thread::spawn(move || {
            let mut said = Vec::new();
            loop {
                let trouble = me.check(false);
                if trouble != said {
                    trouble.iter().for_each(|t| crate::log(format!("network check: {t}")));
                    said = trouble;
                }
                std::thread::sleep(EVERY);
            }
        });
        w
    }

    /// Look now. `all`: also who hands out addresses.
    pub fn check(&self, all: bool) -> Vec<String> {
        let mut looker = lock(&self.looker);
        let pcs = lock(&self.pcs).clone();
        let (mut fresh, trouble) = looker.look(pcs, all);
        let mut kept = lock(&self.network);
        fresh.speed = kept.speed.take();
        *kept = fresh;
        trouble
    }

    pub fn network(&self) -> Network {
        with_lines(lock(&self.network).clone(), &lock(&self.lines))
    }

    pub fn set_lines(&self, lines: &[Issue]) {
        *lock(&self.lines) = lines.to_vec();
    }

    pub fn set_pcs(&self, pcs: &[HubPc]) {
        *lock(&self.pcs) = pcs.to_vec();
    }

    pub fn speed_test(&self) -> Result<Network, String> {
        let s = speed::test()?;
        lock(&self.network).speed = Some(s);
        Ok(self.network())
    }

    /// Something changed that KungOS and the window should show at once.
    pub fn ask_report(&self) {
        self.report_now.store(true, SeqCst);
    }

    pub fn take_report_now(&self) -> bool {
        self.report_now.swap(false, SeqCst)
    }
}

pub fn print_once() -> Result<(), String> {
    if !nix::unistd::geteuid().is_root() {
        return Err("run as root: sudo lanarchyx-hub network".into());
    }
    // The running service's list of PCs, when there is one.
    let pcs = lanarchyx_common::status::Status::load(std::path::Path::new(lanarchyx_common::status::STATUS_PATH))
        .map(|s| s.pcs)
        .unwrap_or_default();
    let mut looker = Looker::default();
    looker.look(pcs.clone(), true);
    let (n, trouble) = looker.look(pcs, false);
    println!("{}", serde_json::to_string_pretty(&n).unwrap());
    trouble.iter().for_each(|t| println!("could not check: {t}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC_A: Mac = [0, 0xe0, 0x4c, 0x1c, 0xfc, 0xda];
    const MAC_B: Mac = [0x74, 0x56, 0x3c, 0xc7, 0x73, 0xf0];

    fn ip(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    #[test]
    fn line_alerts_from_kungos_join_the_hubs_own() {
        let issue = |code: &str, level| Issue { code: code.into(), level, text: code.into(), ..Default::default() };
        let n = Network { issues: vec![issue("link_slow", Level::Warn)], ..Default::default() };
        let codes = |n: Network| n.issues.into_iter().map(|i| i.code).collect::<Vec<_>>();
        assert_eq!(codes(with_lines(n.clone(), &[issue("line_act", Level::Bad)])), ["line_act", "link_slow"]);
        assert_eq!(codes(with_lines(n, &[])), ["link_slow"]);
    }

    fn good() -> Facts {
        let probe = |a: &str| Probe { address: a.into(), ms: Some(0.8), loss_pct: Some(0.0) };
        Facts {
            own_ip: Some(ip("192.168.2.138")),
            router_ip: Some(ip("192.168.2.1")),
            link_up: true,
            link_mbps: Some(1000),
            router: probe("192.168.2.1"),
            internet: probe("1.1.1.1"),
            dns_ok: true,
            who_has: BTreeMap::from([(ip("192.168.2.1"), BTreeSet::from([MAC_B]))]),
            dhcp: BTreeSet::from([ip("192.168.2.1")]),
            pcs: vec![HubPc {
                station_code: "STN015".into(),
                name: "T1".into(),
                ipv4: Some("192.168.2.204".into()),
                mac_address: Some(mac_text(&MAC_A)),
                online: Some(false),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn codes(f: &Facts) -> Vec<String> {
        meaning(f).into_iter().map(|x| x.issue.code).collect()
    }

    #[test]
    fn a_healthy_network_says_nothing() {
        assert!(codes(&good()).is_empty());
    }

    #[test]
    fn loop_second_router_and_shared_address() {
        let mut f = good();
        f.looped = true;
        f.dhcp.insert(ip("192.168.0.1"));
        f.who_has.insert(ip("192.168.2.204"), BTreeSet::from([MAC_A, MAC_B]));
        f.who_has.insert(ip("192.168.2.138"), BTreeSet::from([MAC_B])); // someone on the hub's address
        f.pcs[0].online = Some(true);
        let m = meaning(&f);
        let text = |code: &str| m.iter().find(|x| x.issue.code == code).unwrap().issue.text.clone();
        assert_eq!(codes(&f), ["loop", "second_router", "same_address_192.168.2.138", "same_address_192.168.2.204"]);
        assert!(text("second_router").contains("(192.168.0.1)"));
        assert!(text("same_address_192.168.2.204").contains("T1's address"));
    }

    #[test]
    fn one_cause_hides_what_follows_from_it() {
        let mut f = good();
        f.who_has.insert(ip("192.168.2.204"), BTreeSet::from([MAC_A]));
        f.dns_ok = false;
        assert_eq!(codes(&f), ["dns_down", "pc_silent"]);
        f.internet.loss_pct = Some(100.0);
        assert_eq!(codes(&f), ["internet_down"]);
        f.router.loss_pct = Some(100.0);
        assert_eq!(codes(&f), ["router_down"]);
        f.link_up = false;
        assert_eq!(codes(&f), ["link_down"]);
    }

    #[test]
    fn another_machine_on_an_off_pcs_address_is_not_that_pc() {
        let mut f = good();
        f.who_has.insert(ip("192.168.2.204"), BTreeSet::from([MAC_B]));
        assert!(codes(&f).is_empty());
    }

    #[test]
    fn slow_and_lossy_lines() {
        let mut f = good();
        f.link_mbps = Some(100);
        f.internet.loss_pct = Some(30.0);
        assert_eq!(codes(&f), ["link_slow", "internet_loss"]);
        f.internet = Probe { ms: Some(220.0), loss_pct: Some(0.0), ..Default::default() };
        assert_eq!(codes(&f), ["link_slow", "internet_slow"]);
    }

    #[test]
    fn an_issue_needs_its_checks_and_keeps_its_start() {
        let mut m = Memory::default();
        let bad = || vec![found("internet_down", Level::Bad, 2, "x")];
        assert!(m.settle(bad(), 100).is_empty());
        assert_eq!(m.settle(bad(), 130)[0].since, 100);
        assert_eq!(m.settle(bad(), 160)[0].since, 100);
        assert!(m.settle(vec![], 190).is_empty());
        assert!(m.settle(bad(), 220).is_empty(), "starts over");
    }

    #[test]
    fn worst_first_and_changes_are_logged_once() {
        let mut m = Memory::default();
        let a = m.settle(vec![found("w", Level::Warn, 1, "warn"), found("b", Level::Bad, 1, "bad")], 1);
        assert_eq!(a.iter().map(|i| i.code.as_str()).collect::<Vec<_>>(), ["b", "w"]);
        assert_eq!(changes(&[], &a), ["network: bad", "network: warn"]);
        assert!(changes(&a, &a).is_empty());
        assert_eq!(changes(&a, &a[..1]), ["network, over: warn"]);
    }

    #[test]
    fn reads_ping_and_the_route_table() {
        let t = "PING 1.1.1.1\n\n--- 1.1.1.1 ping statistics ---\n10 packets transmitted, 9 received, 10% packet loss, time 1812ms\nrtt min/avg/max/mdev = 0.700/0.838/1.440/0.170 ms\n";
        assert_eq!(read_ping(t), (Some(0.838), Some(10.0)));
        let dead = "10 packets transmitted, 0 received, +3 errors, 100% packet loss, time 9000ms\n";
        assert_eq!(read_ping(dead), (None, Some(100.0)));
        let r = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
                 wlan0\t00000000\t0102A8C0\t0003\t0\t0\t600\t00000000\n\
                 enp3s0\t00000000\t0102A8C0\t0003\t0\t0\t100\t00000000\n\
                 enp3s0\t0002A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\n";
        assert_eq!(iface_from(r).as_deref(), Some("enp3s0"));
    }

    #[test]
    fn link_drops_count_from_the_first_look() {
        let mut l = Looker::default();
        assert_eq!(l.drops(3), 0); // changes from before the service started
        assert_eq!(l.drops(7), 2);
    }
}
