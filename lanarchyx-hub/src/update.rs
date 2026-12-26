//! The hub updates itself to the build an admin promoted on the portal.
//!
//! 1. The answer to the minute report offers a newer build (server: `hub_update.py`), and says when
//!    it may go in: in the quiet hours, or now.
//! 2. In a thread of its own (Turn on keeps working) the service downloads it, checks the size, the
//!    SHA-256, our signature and that the new program starts, keeps a copy of the running programs in
//!    `previous/`, writes `pending.json` and starts `lanarchyx-hub-update.service`.
//! 3. That service runs the **old** program from `previous/`: it puts the new ones in place, restarts the
//!    hub and waits for KungOS to answer it. If that does not happen, the old ones go back.
//!
//! systemd starts step 3 again at boot while `pending.json` is there, so a power cut in the middle ends
//! in a working hub too. The counter window sees its own file change and opens again by itself.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::api::Api;
use crate::package::{self, version_key, FILES};
use lanarchyx_common::status::{now, Status, STATUS_PATH};

pub const DIR: &str = "/var/lib/lanarchyx-hub/update";
pub const UNIT_NAME: &str = "lanarchyx-hub-update";
const BIN_DIR: &str = "/usr/local/bin";
const MAX_SIZE: u64 = 200 * 1024 * 1024;
/// A build that failed is tried once more, this much later; after that only when an admin asks.
const RETRY_AFTER: u64 = 20 * 3600;
const MAX_FAILURES: u32 = 2;
const STUCK_AFTER: u64 = 30 * 60;
/// How long the new hub gets to have its report answered. Long enough for a slow boot.
const PROVE_WITHIN: Duration = Duration::from_secs(300);
/// And then it must still be the same process this much later.
const STAY_UP: Duration = Duration::from_secs(20);

/// The server's offer, in the answer to the report.
#[derive(Debug, Clone, Deserialize, Serialize, Default, PartialEq)]
#[serde(default)]
pub struct Offer {
    pub version: String,
    pub size: u64,
    pub sha256: String,
    pub install_now: bool,
    pub asked_at: Option<u64>,
}

/// How the last update went: `result.json`, and `update` in the report.
#[derive(Debug, Clone, Deserialize, Serialize, Default, PartialEq)]
#[serde(default)]
pub struct Outcome {
    pub version: String,
    /// downloading, installing, done, failed
    pub state: String,
    pub error: String,
    pub at: u64,
    /// How often this version failed.
    pub failures: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default, PartialEq)]
struct Pending {
    version: String,
    from: String,
    at: u64,
}

/// Where things are; tests use their own folder.
#[derive(Clone)]
pub struct Places {
    pub dir: PathBuf,
    pub bin: PathBuf,
}

impl Default for Places {
    fn default() -> Self {
        Places { dir: DIR.into(), bin: BIN_DIR.into() }
    }
}

impl Places {
    fn new_dir(&self) -> PathBuf { self.dir.join("new") }
    fn previous(&self) -> PathBuf { self.dir.join("previous") }
    fn pending(&self) -> PathBuf { self.dir.join("pending.json") }
    fn result(&self) -> PathBuf { self.dir.join("result.json") }

    pub fn outcome(&self) -> Option<Outcome> {
        load(&self.result())
    }

    fn say(&self, o: &Outcome) {
        if let Err(e) = save(&self.result(), o) {
            eprintln!("update: {e}");
        }
    }

    fn failed(&self, version: &str, error: &str, counts: bool) {
        let before = self.outcome().filter(|o| o.version == version).map_or(0, |o| o.failures);
        self.say(&Outcome {
            version: version.into(),
            state: "failed".into(),
            error: error.into(),
            at: now(),
            failures: before + counts as u32,
        });
    }
}

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Whole or not at all, also through a power cut.
fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    let text = |e: std::io::Error| format!("{}: {e}", path.display());
    let tmp = PathBuf::from(format!("{}.new", path.display()));
    let mut f = fs::File::create(&tmp).map_err(text)?;
    f.write_all(data).map_err(text)?;
    f.set_permissions(fs::Permissions::from_mode(mode)).map_err(text)?;
    f.sync_all().map_err(text)?;
    drop(f);
    fs::rename(&tmp, path).map_err(text)?;
    if let Some(d) = path.parent().and_then(|p| fs::File::open(p).ok()) {
        d.sync_all().ok();
    }
    Ok(())
}

fn save<T: Serialize>(path: &Path, v: &T) -> Result<(), String> {
    write_file(path, &serde_json::to_vec(v).map_err(|e| e.to_string())?, 0o644)
}

/// Copies the programs that are in `from` to `to`. A hub without the counter window stays without it.
fn copy_programs(from: &Path, to: &Path, only_if_there: Option<&Path>) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for name in FILES {
        let src = from.join(name);
        if !src.exists() || only_if_there.is_some_and(|d| !d.join(name).exists()) {
            continue;
        }
        let data = fs::read(&src).map_err(|e| format!("{}: {e}", src.display()))?;
        write_file(&to.join(name), &data, 0o755)?;
    }
    Ok(())
}

/// Whether to take this offer now.
pub fn wanted(offer: &Offer, running: &str, last: Option<&Outcome>, now: u64) -> bool {
    let newer = matches!((version_key(&offer.version), version_key(running)), (Some(a), Some(b)) if a > b);
    if !newer || !offer.install_now || offer.size == 0 || offer.size > MAX_SIZE {
        return false;
    }
    match last.filter(|o| o.version == offer.version && o.state == "failed") {
        None => true,
        Some(o) if offer.asked_at.is_some_and(|t| t > o.at) => true,
        Some(o) => o.failures < MAX_FAILURES && now.saturating_sub(o.at) >= RETRY_AFTER,
    }
}

/// Checks a downloaded package against the offer and lays its programs out in `new/`.
fn unpack(places: &Places, offer: &Offer, data: &[u8], public_key: &[u8]) -> Result<(), String> {
    if package::sha256_hex(data) != offer.sha256 {
        return Err("the download is not the file KungOS offered".into());
    }
    let p = package::open(data, public_key)?;
    if p.version != offer.version {
        return Err(format!("the package is version {}, not {}", p.version, offer.version));
    }
    let dir = places.new_dir();
    fs::remove_dir_all(&dir).ok();
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for (name, file) in &p.files {
        write_file(&dir.join(name), file, 0o755)?;
    }
    let hub = dir.join(FILES[0]);
    let said = Command::new(&hub).arg("--version").output().map_err(|e| format!("the new hub does not start: {e}"))?;
    let said = String::from_utf8_lossy(&said.stdout).trim().to_string();
    if said != format!("lanarchyx-hub {}", offer.version) {
        return Err(format!("the new hub does not start properly (said {said:?})"));
    }
    Ok(())
}

pub struct Updater {
    places: Places,
    busy: Arc<AtomicBool>,
}

impl Updater {
    pub fn new() -> Updater {
        Updater { places: Places::default(), busy: Default::default() }
    }

    /// For the report: how the last update went.
    pub fn outcome(&self) -> Option<Outcome> {
        self.places.outcome()
    }

    /// Takes the offer when it is time. Never blocks: the work is in its own thread.
    pub fn consider(&self, api: &Api, offer: Option<&Offer>) {
        if let Some(p) = load::<Pending>(&self.places.pending()) {
            // Still there long after it should have ended: let the update service finish it, one way or the other.
            if now().saturating_sub(p.at) > STUCK_AFTER {
                systemctl(&["start", "--no-block", UNIT_NAME]).unwrap_or_else(|e| println!("update: {e}"));
            }
            return;
        }
        let Some(offer) = offer else { return };
        if !wanted(offer, crate::VERSION, self.outcome().as_ref(), now()) {
            return;
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (places, busy, api, offer) = (self.places.clone(), self.busy.clone(), api.clone(), offer.clone());
        std::thread::spawn(move || {
            println!("update: getting {}", offer.version);
            if let Err(e) = prepare(&places, &api, &offer) {
                println!("update: {} not installed: {e}", offer.version);
                fs::remove_file(places.pending()).ok();
                places.failed(&offer.version, &e, true);
            }
            busy.store(false, Ordering::SeqCst);
        });
    }
}

fn prepare(places: &Places, api: &Api, offer: &Offer) -> Result<(), String> {
    fs::create_dir_all(&places.dir).map_err(|e| format!("{}: {e}", places.dir.display()))?;
    let failures = places.outcome().filter(|o| o.version == offer.version).map_or(0, |o| o.failures);
    let say = |state: &str| places.say(&Outcome {
        version: offer.version.clone(), state: state.into(), at: now(), failures, ..Default::default()
    });
    say("downloading");
    let mut data = Vec::new();
    api.update_file(&offer.version)
        .map_err(|e| format!("download: {e}"))?
        .take(offer.size + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("download: {e}"))?;
    unpack(places, offer, &data, &package::PUBLIC_KEY)?;
    drop(data);
    fs::remove_dir_all(places.previous()).ok();
    copy_programs(&places.bin, &places.previous(), None)?;
    say("installing");
    save(&places.pending(), &Pending { version: offer.version.clone(), from: crate::VERSION.into(), at: now() })?;
    println!("update: installing {}", offer.version);
    systemctl(&["start", "--no-block", UNIT_NAME])
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    match Command::new("systemctl").args(args).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err(format!("systemctl {} failed", args.join(" "))),
        Err(e) => Err(format!("systemctl: {e}")),
    }
}

/// What installing needs from the machine; tests stand in for it.
trait Machine {
    /// Write the unit files of the hub program that is in place, and restart the hub.
    fn restart(&mut self) -> Result<(), String>;
    /// Ok once this version has had a report answered since `since`, and stays up.
    fn proves_itself(&mut self, version: &str, since: u64) -> Result<(), Trouble>;
}

#[derive(Debug, PartialEq)]
enum Trouble {
    /// The new hub is not running.
    Down(String),
    /// It runs, but KungOS does not answer it.
    NoAnswer,
}

struct ThisMachine;

impl Machine for ThisMachine {
    fn restart(&mut self) -> Result<(), String> {
        let hub = Path::new(BIN_DIR).join(FILES[0]);
        let ok = Command::new(&hub).arg("write-units").status().is_ok_and(|s| s.success());
        if !ok {
            return Err("the hub program could not write its service files".into());
        }
        systemctl(&["restart", crate::install::UNIT_NAME])
    }

    fn proves_itself(&mut self, version: &str, since: u64) -> Result<(), Trouble> {
        let read = || Status::load(Path::new(STATUS_PATH)).ok();
        let until = Instant::now() + PROVE_WITHIN;
        let mut last = None;
        while Instant::now() < until {
            std::thread::sleep(Duration::from_secs(2));
            last = read();
            let Some(pid) = last.as_ref().filter(|s| answered(s, version, since)).map(|s| s.pid) else { continue };
            std::thread::sleep(STAY_UP);
            if read().is_some_and(|s| s.pid == pid && answered(&s, version, since))
                && Path::new(&format!("/proc/{pid}")).exists()
            {
                return Ok(());
            }
        }
        match last {
            Some(s) if s.version == version && s.updated_at + 60 >= now()
                && Path::new(&format!("/proc/{}", s.pid)).exists() => Err(Trouble::NoAnswer),
            _ => Err(Trouble::Down(format!("{version} did not keep running"))),
        }
    }
}

fn answered(s: &Status, version: &str, since: u64) -> bool {
    s.version == version && s.started_at >= since && s.report_at.is_some_and(|t| t >= since)
}

/// `lanarchyx-hub apply-update`: what `lanarchyx-hub-update.service` runs, from `previous/`.
pub fn apply() -> Result<(), String> {
    apply_with(&Places::default(), &mut ThisMachine)
}

fn apply_with(places: &Places, machine: &mut dyn Machine) -> Result<(), String> {
    let Some(p) = load::<Pending>(&places.pending()) else {
        fs::remove_file(places.pending()).ok();
        return Ok(());
    };
    let since = now();
    let trouble = match copy_programs(&places.new_dir(), &places.bin, Some(&places.bin)).and_then(|_| machine.restart()) {
        Err(e) => Trouble::Down(e),
        Ok(()) => match machine.proves_itself(&p.version, since) {
            Ok(()) => {
                places.say(&Outcome { version: p.version.clone(), state: "done".into(), at: now(), ..Default::default() });
                fs::remove_file(places.pending()).ok();
                fs::remove_dir_all(places.new_dir()).ok();
                println!("update: {} works (was {})", p.version, p.from);
                return Ok(());
            }
            Err(t) => t,
        },
    };

    println!("update: {} does not work ({trouble:?}); going back to {}", p.version, p.from);
    copy_programs(&places.previous(), &places.bin, None)?;
    let since = now();
    machine.restart()?;
    // Settled: from here a restart of this machine must not try again.
    let (error, counts) = match trouble {
        Trouble::Down(e) => (e, true),
        // When the old hub gets no answer either, KungOS or the internet is away: not the build's fault.
        Trouble::NoAnswer => match machine.proves_itself(&p.from, since) {
            Ok(()) => (format!("KungOS did not answer {}", p.version), true),
            Err(_) => ("KungOS could not be reached, so the new version could not be checked".into(), false),
        },
    };
    places.failed(&p.version, &format!("{error}. The hub went back to {}.", p.from), counts);
    fs::remove_file(places.pending()).ok();
    fs::remove_dir_all(places.new_dir()).ok();
    Ok(())
}

pub fn unit_text() -> String {
    format!(
        "[Unit]\n\
         Description=Put a new LanARCHYX hub version in place, or the old one back\n\
         ConditionPathExists={DIR}/pending.json\n\
         Wants=network-online.target\n\
         After=network-online.target\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart={DIR}/previous/{} apply-update\n\
         TimeoutStartSec=1200\n\
         \n\
         [Install]\n\
         WantedBy=multi-user.target\n",
        FILES[0]
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::tests::{key, make};
    use ring::signature::KeyPair;
    use std::collections::BTreeMap;

    fn offer(version: &str) -> Offer {
        Offer { version: version.into(), size: 10, sha256: String::new(), install_now: true, asked_at: None }
    }

    #[test]
    fn takes_only_a_newer_build_when_it_is_time() {
        assert!(wanted(&offer("0.7.0"), "0.6.0", None, 0));
        for v in ["0.6.0", "0.5.9", "", "latest"] {
            assert!(!wanted(&offer(v), "0.6.0", None, 0), "{v}");
        }
        assert!(!wanted(&Offer { install_now: false, ..offer("0.7.0") }, "0.6.0", None, 0));
        assert!(!wanted(&Offer { size: MAX_SIZE + 1, ..offer("0.7.0") }, "0.6.0", None, 0));
    }

    #[test]
    fn a_failed_build_gets_one_more_try_unless_asked_for() {
        let failed = |failures| Outcome { version: "0.7.0".into(), state: "failed".into(), at: 1000, failures, ..Default::default() };
        let later = 1000 + RETRY_AFTER;
        assert!(!wanted(&offer("0.7.0"), "0.6.0", Some(&failed(1)), 2000));
        assert!(wanted(&offer("0.7.0"), "0.6.0", Some(&failed(1)), later));
        assert!(!wanted(&offer("0.7.0"), "0.6.0", Some(&failed(2)), later * 9));
        assert!(wanted(&offer("0.8.0"), "0.6.0", Some(&failed(2)), 2000));
        let asked = |t| Offer { asked_at: Some(t), ..offer("0.7.0") };
        assert!(wanted(&asked(1001), "0.6.0", Some(&failed(2)), 2000));
        assert!(!wanted(&asked(999), "0.6.0", Some(&failed(2)), 2000));
    }

    struct Fake {
        places: Places,
        /// Per version: what `proves_itself` answers.
        answers: BTreeMap<String, Result<(), Trouble>>,
        restarted_with: Vec<String>,
    }

    impl Machine for Fake {
        fn restart(&mut self) -> Result<(), String> {
            self.restarted_with.push(fs::read_to_string(self.places.bin.join(FILES[0])).unwrap());
            Ok(())
        }
        fn proves_itself(&mut self, version: &str, _: u64) -> Result<(), Trouble> {
            self.answers.remove(version).unwrap_or(Ok(()))
        }
    }

    fn script(version: &str) -> String {
        format!("#!/bin/sh\necho lanarchyx-hub {version}\n")
    }

    fn setup(name: &str) -> Fake {
        let root = std::env::temp_dir().join(format!("hub-update-{name}-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let places = Places { dir: root.join("state"), bin: root.join("bin") };
        fs::create_dir_all(&places.bin).unwrap();
        fs::write(places.bin.join(FILES[0]), "old hub").unwrap();
        fs::write(places.bin.join(FILES[1]), "old panel").unwrap();
        let data = make("0.7.0", script("0.7.0").as_bytes(), b"new panel");
        let o = Offer { sha256: package::sha256_hex(&data), ..offer("0.7.0") };
        unpack(&places, &o, &data, key().public_key().as_ref()).unwrap();
        copy_programs(&places.bin, &places.previous(), None).unwrap();
        save(&places.pending(), &Pending { version: "0.7.0".into(), from: "0.6.0".into(), at: 1 }).unwrap();
        Fake { places, answers: BTreeMap::new(), restarted_with: Vec::new() }
    }

    fn in_place(p: &Places) -> (String, String) {
        let read = |n| fs::read_to_string(p.bin.join(n)).unwrap();
        (read(FILES[0]), read(FILES[1]))
    }

    fn apply_fake(f: &mut Fake) -> Outcome {
        let places = f.places.clone();
        apply_with(&places, f).unwrap();
        assert!(!places.pending().exists());
        places.outcome().unwrap()
    }

    #[test]
    fn a_good_build_stays() {
        let mut f = setup("good");
        let o = apply_fake(&mut f);
        assert_eq!((o.state.as_str(), o.version.as_str()), ("done", "0.7.0"));
        assert_eq!(in_place(&f.places), (script("0.7.0"), "new panel".into()));
        let mode = fs::metadata(f.places.bin.join(FILES[0])).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    fn a_bad_build_goes_back() {
        let mut f = setup("bad");
        f.answers.insert("0.7.0".into(), Err(Trouble::Down("0.7.0 did not keep running".into())));
        let o = apply_fake(&mut f);
        assert_eq!((o.state.as_str(), o.failures), ("failed", 1));
        assert_eq!(o.error, "0.7.0 did not keep running. The hub went back to 0.6.0.");
        assert_eq!(in_place(&f.places), ("old hub".into(), "old panel".into()));
        assert_eq!(f.restarted_with, [script("0.7.0"), "old hub".into()]);
    }

    #[test]
    fn no_internet_is_not_the_builds_fault() {
        let mut f = setup("net");
        f.answers.insert("0.7.0".into(), Err(Trouble::NoAnswer));
        f.answers.insert("0.6.0".into(), Err(Trouble::NoAnswer));
        let o = apply_fake(&mut f);
        assert_eq!((o.state.as_str(), o.failures), ("failed", 0));
        assert_eq!(in_place(&f.places).0, "old hub");
        // the old hub is answered, the new one was not: that is the build
        let mut f = setup("net2");
        f.answers.insert("0.7.0".into(), Err(Trouble::NoAnswer));
        assert_eq!(apply_fake(&mut f).failures, 1);
    }

    #[test]
    fn a_power_cut_halfway_is_picked_up_again() {
        let mut f = setup("cut");
        // cut after the first of the two files
        fs::copy(f.places.new_dir().join(FILES[0]), f.places.bin.join(FILES[0])).unwrap();
        assert_eq!(apply_fake(&mut f).state, "done");
        assert_eq!(in_place(&f.places).1, "new panel");
        // nothing pending: nothing happens
        fs::write(f.places.bin.join(FILES[0]), "mine").unwrap();
        let places = f.places.clone();
        apply_with(&places, &mut f).unwrap();
        assert_eq!(in_place(&places).0, "mine");
    }

    #[test]
    fn a_hub_without_the_window_stays_without() {
        let mut f = setup("nopanel");
        fs::remove_file(f.places.bin.join(FILES[1])).unwrap();
        fs::remove_file(f.places.previous().join(FILES[1])).unwrap();
        apply_fake(&mut f);
        assert!(!f.places.bin.join(FILES[1]).exists());
    }

    #[test]
    fn a_wrong_download_is_not_unpacked() {
        let f = setup("wrong");
        let public = key().public_key().as_ref().to_vec();
        let try_it = |o: Offer, data: &[u8]| unpack(&f.places, &o, data, &public).unwrap_err();
        let good = make("0.7.0", script("0.7.0").as_bytes(), b"p");
        let sha = |d: &[u8]| package::sha256_hex(d);
        assert!(try_it(offer("0.7.0"), &good).contains("not the file KungOS offered"));
        assert!(try_it(Offer { sha256: sha(&good), ..offer("0.8.0") }, &good).contains("is version 0.7.0"));
        // signed, but the program inside says something else
        let odd = make("0.7.0", script("0.6.0").as_bytes(), b"p");
        assert!(try_it(Offer { sha256: sha(&odd), ..offer("0.7.0") }, &odd).contains("does not start properly"));
    }

    #[test]
    fn only_an_answered_report_since_the_restart_counts() {
        let s = Status { version: "0.7.0".into(), started_at: 100, report_at: Some(105), ..Default::default() };
        assert!(answered(&s, "0.7.0", 100));
        assert!(!answered(&s, "0.7.0", 101));
        assert!(!answered(&s, "0.6.0", 100));
        assert!(!answered(&Status { report_at: None, ..s }, "0.7.0", 100));
    }

    #[test]
    fn the_unit_runs_the_old_program_only_while_an_update_is_pending() {
        let u = unit_text();
        assert!(u.contains("ExecStart=/var/lib/lanarchyx-hub/update/previous/lanarchyx-hub apply-update"));
        assert!(u.contains("ConditionPathExists=/var/lib/lanarchyx-hub/update/pending.json"));
        assert!(u.contains("WantedBy=multi-user.target"));
    }
}
