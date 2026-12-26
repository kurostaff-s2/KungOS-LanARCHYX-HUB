//! The counter window: hub status, Newt and the LAN cache, the café's PCs with Power on,
//! what is wrong with the network, and the last Power on signals. It reads the service's
//! status file and sends Wake-on-LAN itself; everything else (SSH to one PC, tests) it asks
//! the service for. It never talks to KungOS. SSH and PC tests are under Advanced settings.

use eframe::egui::{
    self, Align, Button, Color32, CornerRadius, Frame, Grid, Layout, Margin, RichText, ScrollArea, Stroke, Ui,
    Vec2, Visuals,
};
use lanarchyx_common::status::{ago_at, now, HubPc, Status, Wake};
use lanarchyx_common::panel::Ask;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::view::{self, Service, Tone};

const RELOAD_EVERY: Duration = Duration::from_secs(2);
const KEEP_HERE: usize = 20;
const ROW_BUTTON: Vec2 = Vec2::new(96.0, 26.0);

fn full_name(code: &str, name: &str) -> String {
    if name.is_empty() || name == code { code.to_string() } else { format!("{name} ({code})") }
}

/// Asks the hub service; may take a while, so it runs on its own thread.
pub type Asker = Arc<dyn Fn(Ask) -> Result<Value, String> + Send + Sync>;
pub type Waker = Box<dyn Fn(&str) -> Result<usize, String>>;

/// What a running request is for, so its answer lands in the right place.
#[derive(Clone, PartialEq)]
enum Job {
    Admins,
    Ssh { who: String, enable: bool },
    Speed,
    Check,
    PcTest { code: String, who: String },
}

/// The admin's name and PIN for switching SSH to one PC.
struct SshForm {
    code: String,
    who: String,
    enable: bool,
    admins: Result<Vec<(String, String)>, String>,
    loading: bool,
    admin: String,
    pin: String,
    error: String,
}

pub struct PanelApp {
    status_path: PathBuf,
    status: Result<Status, String>,
    loaded_at: Option<Instant>,
    here_wakes: Vec<Wake>,
    message: Option<(String, Tone)>,
    waker: Waker,
    asker: Asker,
    jobs: Vec<(Job, Receiver<Result<Value, String>>)>,
    advanced: bool,
    ssh_form: Option<SshForm>,
    /// The last PC network test: who, and its lines.
    pc_test: Option<(String, Vec<(String, Tone)>)>,
    clock: Box<dyn Fn() -> u64>,
    pid_alive: Box<dyn Fn(u32) -> bool>,
    own_file: Option<crate::renew::OwnFile>,
}

pub fn pid_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

impl PanelApp {
    pub fn new(status_path: PathBuf, waker: Waker, asker: Asker) -> PanelApp {
        PanelApp {
            status_path,
            status: Err(String::new()),
            loaded_at: None,
            here_wakes: Vec::new(),
            message: None,
            waker,
            asker,
            jobs: Vec::new(),
            advanced: false,
            ssh_form: None,
            pc_test: None,
            clock: Box::new(now),
            pid_alive: Box::new(pid_alive),
            own_file: None,
        }
    }

    /// Open again when the hub's update has put a new counter window in place.
    pub fn renew_from(mut self, own_file: Option<crate::renew::OwnFile>) -> PanelApp {
        self.own_file = own_file;
        self
    }

    /// Not in the middle of something: a PIN being typed, a test running.
    fn idle(&self) -> bool {
        self.jobs.is_empty() && self.ssh_form.is_none()
    }

    /// For tests and screenshots: a fixed clock and every process alive.
    #[cfg(test)]
    pub fn with_clock(mut self, t: u64) -> PanelApp {
        self.clock = Box::new(move || t);
        self.pid_alive = Box::new(|_| true);
        self
    }

    fn reload_if_due(&mut self) {
        if self.loaded_at.is_none_or(|t| t.elapsed() >= RELOAD_EVERY) {
            self.status = Status::load(&self.status_path);
            self.loaded_at = Some(Instant::now());
            // Only once the new hub service runs: an update that fails puts the old window back.
            if let (Some(f), Ok(st), true) = (&self.own_file, &self.status, self.idle()) {
                f.renew_if_replaced(&st.version);
            }
        }
    }

    fn wake(&mut self, code: &str, name: &str, mac: &str) {
        let at = (self.clock)();
        let result = (self.waker)(mac);
        let who = full_name(code, name);
        self.message = Some(match &result {
            Ok(_) => (format!("Power on sent to {who}. It takes up to a minute to start."), Tone::Good),
            Err(e) => (format!("Power on to {who} failed: {e}"), Tone::Bad),
        });
        self.here_wakes.insert(0, Wake {
            at,
            station_code: code.to_string(),
            mac_address: mac.to_string(),
            error: result.err(),
        });
        self.here_wakes.truncate(KEEP_HERE);
    }

    fn start(&mut self, job: Job, ask: Ask) {
        let (tx, rx) = channel();
        let asker = self.asker.clone();
        std::thread::spawn(move || tx.send(asker(ask)));
        self.jobs.push((job, rx));
    }

    fn running(&self, is: impl Fn(&Job) -> bool) -> bool {
        self.jobs.iter().any(|(j, _)| is(j))
    }

    fn take_answers(&mut self) {
        let mut done = Vec::new();
        self.jobs.retain(|(job, rx)| match rx.try_recv() {
            Ok(r) => {
                done.push((job.clone(), r));
                false
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => true,
            Err(_) => false,
        });
        for (job, r) in done {
            self.answered(job, r);
        }
    }

    fn answered(&mut self, job: Job, r: Result<Value, String>) {
        match job {
            Job::Admins => {
                if let Some(f) = &mut self.ssh_form {
                    f.loading = false;
                    f.admins = r.map(|v| {
                        let text = |a: &Value, k: &str| a[k].as_str().unwrap_or("").to_string();
                        v["admins"].as_array().into_iter().flatten().map(|a| (text(a, "identity_id"), text(a, "name"))).collect()
                    });
                    if let Ok([(id, _)]) = f.admins.as_deref() {
                        f.admin = id.clone();
                    }
                }
            }
            Job::Ssh { who, enable } => match r {
                Ok(_) => {
                    self.ssh_form = None;
                    self.message = Some((
                        if enable {
                            format!("SSH to {who} is being set up. The first time takes a few minutes.")
                        } else {
                            format!("SSH to {who} is being turned off.")
                        },
                        Tone::Good,
                    ));
                }
                Err(e) => match &mut self.ssh_form {
                    Some(f) => {
                        f.error = e;
                        f.pin.clear();
                    }
                    None => self.message = Some((format!("SSH to {who} was not changed: {e}"), Tone::Bad)),
                },
            },
            Job::Speed | Job::Check => match r {
                // The numbers are in the answer; the status file follows in a few seconds.
                Ok(v) => {
                    if let (Ok(st), Ok(n)) = (&mut self.status, serde_json::from_value(v)) {
                        st.network = n;
                    }
                }
                Err(e) => self.message = Some((e, Tone::Bad)),
            },
            Job::PcTest { who, .. } => {
                self.pc_test = Some((
                    who,
                    match r {
                        Ok(v) => view::pc_test_lines(&v),
                        Err(e) => vec![(e, Tone::Bad)],
                    },
                ));
            }
        }
    }

    pub fn draw(&mut self, ui: &mut Ui) {
        self.reload_if_due();
        self.take_answers();
        let now = (self.clock)();
        let service = view::service(self.status.as_ref().map_err(String::as_str), now, &self.pid_alive);
        let st = self.status.clone().unwrap_or_default();

        egui::Panel::top("top").frame(bar_frame()).show(ui, |ui| self.top_bar(ui, &st, &service, now));
        egui::CentralPanel::default().frame(page_frame()).show(ui, |ui| {
            ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(12.0, 12.0);
                self.banners(ui, &st, &service, now);
                if self.status.is_ok() {
                    cards(ui, &st, now, self.advanced);
                    self.network(ui, &st, now);
                    self.pcs(ui, &st);
                }
                self.wakes(ui, &st, now);
            });
        });
        self.ssh_window(ui);
    }

    fn top_bar(&mut self, ui: &mut Ui, st: &Status, service: &Service, now: u64) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("LanARCHYX").size(22.0).strong().color(ACCENT));
            ui.label(RichText::new("Hub").size(22.0).strong());
            if !st.cafe_code.is_empty() {
                ui.add_space(12.0);
                ui.label(RichText::new(&st.cafe_code).size(16.0).color(TEXT_DIM));
                if !st.helper.is_empty() {
                    ui.label(RichText::new(format!("· {}", st.helper)).size(16.0).color(TEXT_DIM));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (label, tone) = service.label();
                pill(ui, label, tone);
                if self.status.is_ok() {
                    ui.label(
                        RichText::new(format!("KungOS answered {}", ago_at(st.server_ok_at, now))).color(TEXT_DIM),
                    );
                }
                ui.checkbox(&mut self.advanced, "Advanced settings");
            });
        });
    }

    fn banners(&mut self, ui: &mut Ui, st: &Status, service: &Service, now: u64) {
        match service {
            Service::NotRunning(why) | Service::NotUpdating(why) => banner(ui, why, service.label().1),
            Service::Running => {}
        }
        if let Some(e) = &st.last_error {
            banner(ui, &format!("{e} ({})", ago_at(st.last_error_at, now)), Tone::Warn);
        }
        let mut clear = false;
        if let Some((msg, tone)) = &self.message {
            ui.horizontal(|ui| {
                banner(ui, msg, *tone);
                if ui.small_button("Dismiss").clicked() {
                    clear = true;
                }
            });
        }
        if clear {
            self.message = None;
        }
    }

    fn pcs(&mut self, ui: &mut Ui, st: &Status) {
        let mut wake: Option<(String, String, String)> = None;
        let mut ssh: Option<(String, String, bool)> = None;
        let mut test: Option<(String, String)> = None;
        card(ui, |ui| {
            let on = st.pcs.iter().filter(|p| p.online == Some(true)).count();
            ui.horizontal(|ui| {
                heading(ui, "PCs");
                ui.label(RichText::new(format!("{on} of {} on", st.pcs.len())).color(TEXT_DIM));
            });
            if st.pcs.is_empty() {
                ui.label(RichText::new("No PCs yet. The list comes with the hub's next report to KungOS.").color(TEXT_DIM));
                return;
            }
            let advanced = self.advanced;
            let columns = if advanced { 8 } else { 5 };
            Grid::new(("pcs", advanced)).num_columns(columns).striped(true).spacing([24.0, 10.0]).min_col_width(60.0).show(ui, |ui| {
                // The power button sits beside the power state: next to the SSH state it read as
                // an SSH switch (owner 2026-12-26).
                let heads: &[&str] = if advanced {
                    &["PC", "Station", "Address", "Power", "", "SSH from this hub", "", "Network"]
                } else {
                    &["PC", "Station", "Address", "Power", ""]
                };
                for h in heads {
                    ui.label(RichText::new(*h).color(TEXT_DIM).small());
                }
                ui.end_row();
                for pc in &st.pcs {
                    ui.label(RichText::new(if pc.name.is_empty() { &pc.station_code } else { &pc.name }).strong());
                    ui.label(RichText::new(&pc.station_code).monospace().color(TEXT_DIM));
                    ui.label(RichText::new(pc.ipv4.as_deref().filter(|s| !s.is_empty()).unwrap_or("-")).monospace());
                    let (p, tone) = view::power(pc);
                    dot_label(ui, p, tone);
                    match view::can_wake(pc) {
                        Ok(mac) => {
                            let b = Button::new(RichText::new("Power on").color(BG).strong())
                                .fill(ACCENT)
                                .min_size(ROW_BUTTON);
                            if ui.add(b).clicked() {
                                wake = Some((pc.station_code.clone(), pc.name.clone(), mac));
                            }
                        }
                        Err(why) => {
                            ui.add_enabled(false, Button::new("Power on").min_size(ROW_BUTTON)).on_disabled_hover_text(why);
                        }
                    }
                    if advanced {
                        self.advanced_cells(ui, pc, st.ssh_access_on, &mut ssh, &mut test);
                    }
                    ui.end_row();
                }
            });
        });
        if let Some((code, name, mac)) = wake {
            self.wake(&code, &name, &mac);
        }
        if let Some((code, who, enable)) = ssh {
            self.ssh_form = Some(SshForm {
                code, who, enable, admins: Ok(vec![]), loading: true,
                admin: String::new(), pin: String::new(), error: String::new(),
            });
            self.start(Job::Admins, Ask::Admins);
        }
        if let Some((code, who)) = test {
            self.pc_test = None;
            self.start(Job::PcTest { code: code.clone(), who }, Ask::NetTest { station_code: code });
        }
    }

    fn advanced_cells(
        &self,
        ui: &mut Ui,
        pc: &HubPc,
        cafe_on: bool,
        ssh: &mut Option<(String, String, bool)>,
        test: &mut Option<(String, String)>,
    ) {
        let who = full_name(&pc.station_code, &pc.name);
        let (k, tone) = view::key_state(pc, cafe_on);
        let state = ui.horizontal(|ui| dot_label(ui, k, tone)).response;
        if !pc.error.is_empty() {
            state.on_hover_text(&pc.error);
        }
        match view::ssh_switch(pc, cafe_on) {
            Ok(enable) => {
                let label = if enable { "Turn SSH on" } else { "Turn SSH off" };
                if ui.add(Button::new(label).min_size(ROW_BUTTON)).clicked() {
                    *ssh = Some((pc.station_code.clone(), who.clone(), enable));
                }
            }
            Err(why) => {
                let label = if pc.ssh_wanted == Some(true) { "Turn SSH off" } else { "Turn SSH on" };
                ui.add_enabled(false, Button::new(label).min_size(ROW_BUTTON)).on_disabled_hover_text(why);
            }
        }
        if self.running(|j| matches!(j, Job::PcTest { code, .. } if *code == pc.station_code)) {
            ui.add_enabled(false, Button::new("Testing…").min_size(ROW_BUTTON));
            return;
        }
        match view::can_test(pc) {
            Ok(()) => {
                let b = ui.add(Button::new("Test network").min_size(ROW_BUTTON));
                if b.on_hover_text("Takes about 25 seconds and uses the whole line: a guest's game lags meanwhile").clicked() {
                    *test = Some((pc.station_code.clone(), who));
                }
            }
            Err(why) => {
                ui.add_enabled(false, Button::new("Test network").min_size(ROW_BUTTON)).on_disabled_hover_text(why);
            }
        }
    }

    fn network(&mut self, ui: &mut Ui, st: &Status, now: u64) {
        let n = &st.network;
        let (speeding, checking) = (self.running(|j| *j == Job::Speed), self.running(|j| *j == Job::Check));
        let (mut speed, mut check, mut close) = (false, false, false);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                heading(ui, "Network");
                if n.checked_at > 0 {
                    ui.label(RichText::new(format!("checked {}", ago_at(Some(n.checked_at), now))).color(TEXT_DIM));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if speeding { "Testing, 15 seconds…" } else { "Test internet speed" };
                    speed = ui.add_enabled(!speeding, Button::new(label)).clicked();
                    let label = if checking { "Checking…" } else { "Check again" };
                    check = ui.add_enabled(!checking, Button::new(label)).clicked();
                });
            });
            if n.checked_at == 0 {
                ui.label(RichText::new("Not checked yet. The hub service must be version 0.4.0 or later.").color(TEXT_DIM));
                return;
            }
            if n.issues.is_empty() {
                dot_label(ui, "No problems found", Tone::Good);
            }
            for i in &n.issues {
                ui.horizontal_wrapped(|ui| {
                    dot_label(ui, "", view::level_tone(i.level));
                    ui.label(RichText::new(&i.text).color(tone_color(view::level_tone(i.level))));
                    ui.label(RichText::new(format!("since {}", ago_at(Some(i.since), now))).color(TEXT_DIM));
                });
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 20.0;
                let (t, tone) = view::probe(n.router.as_ref());
                dot_label(ui, &format!("Router {t}"), tone);
                let (t, tone) = view::probe(n.internet.as_ref());
                dot_label(ui, &format!("Internet {t}"), tone);
                if let Some(s) = &n.speed {
                    ui.label(format!("Speed {} down, {} up", view::mbps(s.down_mbps), view::mbps(s.up_mbps)));
                    ui.label(RichText::new(ago_at(Some(s.at), now)).color(TEXT_DIM));
                }
            });
            if let Some((who, lines)) = &self.pc_test {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Network test on {who}")).strong());
                    close = ui.small_button("Close").clicked();
                });
                for (text, tone) in lines {
                    dot_label(ui, text, *tone);
                }
            }
        });
        if close {
            self.pc_test = None;
        }
        if speed {
            self.start(Job::Speed, Ask::SpeedTest);
        }
        if check {
            self.start(Job::Check, Ask::Check);
        }
    }

    fn ssh_window(&mut self, ui: &mut Ui) {
        let busy = self.running(|j| matches!(j, Job::Ssh { .. }));
        let Some(f) = &mut self.ssh_form else { return };
        let (mut send, mut cancel) = (false, false);
        let m = egui::Modal::new(egui::Id::unique("ssh")).show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            heading(ui, &format!("Turn SSH {} for {}", if f.enable { "on" } else { "off" }, f.who));
            ui.label(RichText::new(if f.enable {
                "This hub may then sign in to that PC with its key. Nobody else can. It stays on until it is turned off."
            } else {
                "The hub's key is taken off that PC."
            }).color(TEXT_DIM));
            match &f.admins {
                _ if f.loading => {
                    ui.label(RichText::new("Asking KungOS who may do this…").color(TEXT_DIM));
                }
                Err(e) => {
                    ui.label(RichText::new(e).color(tone_color(Tone::Bad)));
                }
                Ok(list) if list.is_empty() => {
                    ui.label(RichText::new("No café admin here has a staff PIN. Turn it on from the portal instead.")
                        .color(tone_color(Tone::Warn)));
                }
                Ok(list) => {
                    ui.horizontal(|ui| {
                        let l = ui.label("Admin");
                        let name = list.iter().find(|a| a.0 == f.admin).map(|a| a.1.as_str()).unwrap_or("Pick your name");
                        egui::ComboBox::from_id_salt("admin").selected_text(name).width(240.0).show_ui(ui, |ui| {
                            for (id, name) in list {
                                ui.selectable_value(&mut f.admin, id.clone(), name);
                            }
                        }).response.labelled_by(l.id);
                    });
                    ui.horizontal(|ui| {
                        let l = ui.label("Staff PIN");
                        let pin = ui.add(egui::TextEdit::singleline(&mut f.pin).password(true).desired_width(120.0)).labelled_by(l.id);
                        send |= pin.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    });
                }
            }
            if !f.error.is_empty() {
                ui.label(RichText::new(&f.error).color(tone_color(Tone::Bad)));
            }
            ui.horizontal(|ui| {
                let ready = !busy && !f.admin.is_empty() && !f.pin.is_empty();
                let label = if busy { "Asking KungOS…" } else if f.enable { "Allow SSH" } else { "Remove SSH" };
                send |= ui.add_enabled(ready, Button::new(label)).clicked();
                send &= ready;
                cancel = ui.button("Cancel").clicked();
            });
        });
        if cancel || (m.should_close() && !busy) {
            self.ssh_form = None;
        } else if send {
            f.error.clear();
            let ask = Ask::PcSsh {
                station_code: f.code.clone(),
                enable: f.enable,
                admin_identity_id: f.admin.clone(),
                pin: std::mem::take(&mut f.pin),
            };
            let job = Job::Ssh { who: f.who.clone(), enable: f.enable };
            self.start(job, ask);
        }
    }

    fn wakes(&self, ui: &mut Ui, st: &Status, now: u64) {
        let list = view::recent_wakes(&st.wakes, &self.here_wakes, 8);
        if list.is_empty() {
            return;
        }
        card(ui, |ui| {
            heading(ui, "Last Power on");
            Grid::new("wakes").num_columns(4).spacing([24.0, 6.0]).show(ui, |ui| {
                for (w, from) in list {
                    let name = st.pcs.iter().find(|p| p.station_code == w.station_code).map(|p| p.name.as_str());
                    match name.filter(|n| !n.is_empty()) {
                        Some(n) => ui.label(RichText::new(format!("{n}  ")).strong())
                            .on_hover_text(&w.station_code),
                        None => ui.label(RichText::new(&w.station_code).monospace()),
                    };
                    ui.label(RichText::new(format!("from the {from}")).color(TEXT_DIM));
                    match &w.error {
                        None => dot_label(ui, "Sent", Tone::Good),
                        Some(e) => dot_label(ui, &format!("Failed: {e}"), Tone::Bad),
                    }
                    ui.label(RichText::new(ago_at(Some(w.at), now)).color(TEXT_DIM));
                    ui.end_row();
                }
            });
        });
    }
}

impl eframe::App for PanelApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
}

fn cards(ui: &mut Ui, st: &Status, now: u64, advanced: bool) {
    let report = st.report.as_ref();
    let field = |path: &[&str]| -> Option<&serde_json::Value> {
        let mut v = report?;
        for k in path {
            v = v.get(*k)?;
        }
        Some(v)
    };
    ui.columns(if advanced { 3 } else { 2 }, |cols| {
        card(&mut cols[0], |ui| {
            heading(ui, "This hub");
            kv(ui, "LAN address", field(&["lan_ip"]).and_then(|v| v.as_str()).unwrap_or("-"));
            if advanced {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("SSH to PCs").color(TEXT_DIM));
                    let picked = st.pcs.iter().filter(|p| p.ssh_wanted == Some(true)).count();
                    if st.ssh_access_on {
                        dot_label(ui, "On for every PC", Tone::Good);
                    } else if picked > 0 {
                        dot_label(ui, &format!("On for {picked} of {}", st.pcs.len()), Tone::Good);
                    } else {
                        dot_label(ui, "Off", Tone::Quiet);
                    }
                });
                if !st.key_fingerprint.is_empty() {
                    kv(ui, "Key", &short_fp(&st.key_fingerprint));
                }
            }
            if let Some(u) = field(&["host", "uptime_seconds"]).and_then(|v| v.as_u64()) {
                kv(ui, "Up for", &view::uptime(u));
            }
            kv(ui, "Reported", &ago_at(st.report_at, now));
        });
        card(&mut cols[1], |ui| {
            heading(ui, "Game cache");
            let (label, tone) = view::part_state(report, "cache");
            dot_label(ui, label, tone);
            if let Some(e) = view::part_error(report, "cache").filter(|_| label != "Not installed") {
                ui.label(RichText::new(e).color(TEXT_DIM).small());
            }
            if let Some(h) = field(&["cache", "hit_rate"]).and_then(|v| v.as_f64()) {
                kv(ui, "Served from cache", &format!("{:.0}%", h * 100.0));
            }
            if let Some(n) = field(&["cache", "size_bytes"]).and_then(|v| v.as_u64()) {
                kv(ui, "Cached", &view::bytes(n));
            }
            if let Some(n) = field(&["cache", "disk_free_bytes"]).and_then(|v| v.as_u64()) {
                kv(ui, "Disk free", &view::bytes(n));
            }
        });
        if advanced {
            card(&mut cols[2], |ui| {
                heading(ui, "Remote access (Newt)");
                let (label, tone) = view::part_state(report, "newt");
                dot_label(ui, label, tone);
                if let Some(site) = field(&["newt", "site"]).and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    kv(ui, "Site", site);
                }
                if label == "Not installed" {
                    ui.label(RichText::new("Admins reach this hub through Pangolin once Newt is set up.").color(TEXT_DIM).small());
                }
            });
        }
    });
}

fn short_fp(fp: &str) -> String {
    let body = fp.strip_prefix("SHA256:").unwrap_or(fp);
    if body.len() > 12 {
        format!("{}…", &body[..12])
    } else {
        body.to_string()
    }
}

// ── look ──────────────────────────────────────────────────────────────────────────────

const BG: Color32 = Color32::from_rgb(0x14, 0x16, 0x1a);
const CARD: Color32 = Color32::from_rgb(0x1c, 0x1f, 0x25);
const BORDER: Color32 = Color32::from_rgb(0x2c, 0x30, 0x38);
const ACCENT: Color32 = Color32::from_rgb(0xf5, 0xa5, 0x24);
const TEXT_DIM: Color32 = Color32::from_rgb(0x9a, 0xa1, 0xad);

pub fn tone_color(t: Tone) -> Color32 {
    match t {
        Tone::Good => Color32::from_rgb(0x4a, 0xde, 0x80),
        Tone::Warn => ACCENT,
        Tone::Bad => Color32::from_rgb(0xf8, 0x71, 0x71),
        Tone::Quiet => TEXT_DIM,
    }
}

pub fn apply_look(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = Color32::from_rgb(0x10, 0x12, 0x15);
    v.faint_bg_color = Color32::from_rgb(0x21, 0x24, 0x2b);
    v.selection.bg_fill = ACCENT.linear_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = Vec2::new(12.0, 5.0);
        s.text_styles.iter_mut().for_each(|(_, f)| f.size *= 1.1);
    });
}

fn bar_frame() -> Frame {
    Frame::new().fill(CARD).inner_margin(Margin::symmetric(20, 12)).stroke(Stroke::new(1.0, BORDER))
}

fn page_frame() -> Frame {
    Frame::new().fill(BG).inner_margin(Margin::same(20))
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            add(ui);
        });
}

fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(17.0).strong());
}

fn kv(ui: &mut Ui, k: &str, v: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(k).color(TEXT_DIM));
        ui.label(v);
    });
}

fn dot_label(ui: &mut Ui, text: &str, tone: Tone) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        // Painted, not a "●" glyph: egui's default fonts have none.
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.0, tone_color(tone));
        ui.label(text);
    });
}

fn pill(ui: &mut Ui, text: &str, tone: Tone) {
    let c = tone_color(tone);
    Frame::new()
        .fill(c.linear_multiply(0.15))
        .stroke(Stroke::new(1.0, c))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(c).strong());
        });
}

fn banner(ui: &mut Ui, text: &str, tone: Tone) {
    let c = tone_color(tone);
    Frame::new()
        .fill(c.linear_multiply(0.12))
        .stroke(Stroke::new(1.0, c.linear_multiply(0.6)))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(c));
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;
    use egui_kittest::Harness;
    use lanarchyx_common::net::{Issue, Level, Network, Probe, Speed};
    use std::sync::Mutex;
    use std::cell::RefCell;
    use std::rc::Rc;

    const NOW: u64 = 1_765_350_000;

    fn pc(code: &str, name: &str, ip: &str, mac: Option<&str>, online: bool, state: &str) -> HubPc {
        HubPc {
            station_code: code.into(),
            name: name.into(),
            ipv4: Some(ip.into()),
            mac_address: mac.map(str::to_string),
            online: Some(online),
            state: state.into(),
            ssh_wanted: Some(matches!(state, "on" | "sending" | "failed")),
            ..Default::default()
        }
    }

    fn fixture(path: &std::path::Path) {
        let st = Status {
            version: "0.1.0".into(),
            pid: 1,
            started_at: NOW - 7200,
            updated_at: NOW - 20,
            cafe_code: "DNMH001".into(),
            helper: "Counter PC".into(),
            server_ok_at: Some(NOW - 3),
            key_fingerprint: "SHA256:saqtTClH80bA7b1qf6SKtJ0+PUnZCP1HhsKb4YONyx4".into(),
            pcs: vec![
                pc("STN022", "T8", "192.168.69.58", Some("00:E0:4C:1C:FC:DA"), false, "off"),
                pc("STN001", "L1", "192.168.69.41", Some("00:E0:4C:1C:FC:01"), true, "on"),
                pc("STN002", "R1", "192.168.69.42", Some("00:E0:4C:1C:FC:02"), true, "on"),
                pc("STN015", "T1", "192.168.69.51", Some("00:E0:4C:1C:FC:15"), true, "sending"),
                pc("STN091", "T6", "192.168.69.56", Some("00:E0:4C:1C:FC:91"), true, "failed"),
                pc("STN023", "T9", "", None, false, "off"),
            ],
            report: Some(serde_json::json!({
                "lan_ip": "192.168.69.10",
                "newt": {"running": null, "error": "not installed"},
                "cache": {"running": true, "size_bytes": 812_000_000_000u64, "disk_free_bytes": 1_150_000_000_000u64, "hit_rate": 0.83},
                "host": {"hostname": "counter", "os": "CachyOS", "uptime_seconds": 200_000},
            })),
            report_at: Some(NOW - 20),
            network: Network {
                checked_at: NOW - 12,
                link_mbps: Some(1000),
                router: Some(Probe { address: "192.168.69.1".into(), ms: Some(0.11), loss_pct: Some(0.0) }),
                internet: Some(Probe { address: "1.1.1.1".into(), ms: Some(0.79), loss_pct: Some(0.0) }),
                speed: Some(Speed { at: NOW - 900, down_mbps: Some(612.0), up_mbps: Some(416.0), ping_ms: Some(1.2) }),
                issues: vec![
                    Issue { code: "loop".into(), level: Level::Bad, text: "Network loop: a cable joins two ports of the same network.".into(), since: NOW - 240, ..Default::default() },
                    Issue { code: "two_lan_ports".into(), level: Level::Warn, text: "L1 has two network cables on the café network. Unplug one.".into(), since: NOW - 7200, ..Default::default() },
                ],
            },
            wakes: vec![Wake { at: NOW - 600, station_code: "STN004".into(), mac_address: "x".into(), error: None }],
            ..Default::default()
        };
        st.save_to(path).unwrap();
    }

    fn harness(path: PathBuf, sent: Rc<RefCell<Vec<String>>>, asker: Asker) -> Harness<'static, PanelApp> {
        Harness::builder().with_size(Vec2::new(1180.0, 900.0)).wgpu().build_eframe(move |cc| {
            apply_look(&cc.egui_ctx);
            PanelApp::new(path, Box::new(move |mac: &str| {
                sent.borrow_mut().push(mac.to_string());
                Ok(4)
            }), asker)
            .with_clock(NOW)
        })
    }

    fn no_asker() -> Asker {
        Arc::new(|_| panic!("nothing should be asked"))
    }

    /// Frames until the request thread has answered.
    fn settle(h: &mut Harness<'static, PanelApp>) {
        for _ in 0..100 {
            h.run_steps(2);
            if h.state().jobs.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        h.run_steps(3);
    }

    #[test]
    fn shows_the_hub_and_turns_a_pc_on() {
        let path = std::env::temp_dir().join(format!("lanarchyx-panel-{}.json", std::process::id()));
        fixture(&path);
        let sent = Rc::new(RefCell::new(Vec::new()));
        let mut h = harness(path.clone(), sent.clone(), no_asker());
        h.run();
        h.get_by_label("Hub service running");
        h.get_by_label("DNMH001");
        h.get_by_label("83%");
        h.get_by_label("Network loop: a cable joins two ports of the same network.");
        // Staff see no SSH until they ask for it.
        assert!(h.query_by_label("SSH on").is_none() && h.query_by_label("Turn SSH on").is_none());
        assert!(h.query_by_label("Remote access (Newt)").is_none());
        h.snapshot("panel_running");

        // The first Power on is T8 (off, has a MAC); the others are on or have no MAC.
        h.get_all_by_label("Power on").next().unwrap().click();
        h.run();
        assert_eq!(sent.borrow().as_slice(), ["00:E0:4C:1C:FC:DA"]);
        h.get_by_label("Power on sent to T8 (STN022). It takes up to a minute to start.");
        h.snapshot("panel_after_turn_on");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn an_admin_turns_ssh_on_for_one_pc() {
        let path = std::env::temp_dir().join(format!("lanarchyx-panel-ssh-{}.json", std::process::id()));
        fixture(&path);
        let asked: Arc<Mutex<Vec<Ask>>> = Default::default();
        let log = asked.clone();
        let asker: Asker = Arc::new(move |a| {
            log.lock().unwrap().push(a.clone());
            match a {
                Ask::Admins => Ok(serde_json::json!({"admins": [{"identity_id": "ID7", "name": "Asha"}]})),
                Ask::PcSsh { pin, .. } if pin != "4826" => Err("Wrong PIN".into()),
                Ask::PcSsh { .. } => Ok(Value::Null),
                Ask::NetTest { .. } => Ok(serde_json::json!({
                    "findings": [{"level": "bad", "text": "The cable runs at 100 Mbit/s instead of 1000"}],
                    "internet": {"down_mbps": 94.0, "up_mbps": 93.0, "ping_ms": 1.4, "loss_pct": 0.0},
                    "hub": {"down_mbps": 94.5, "up_mbps": 94.1, "ping_ms": 0.4, "loss_pct": 0.0}})),
                _ => panic!("not asked here"),
            }
        });
        let mut h = harness(path.clone(), Default::default(), asker);
        h.run();
        h.get_by_label("Advanced settings").click();
        h.run();
        assert_eq!(h.get_all_by_label("SSH on").count(), 2);
        h.get_by_label("Setup failed");
        h.get_by_label("Remote access (Newt)");

        h.get_all_by_label("Test network").nth(1).unwrap().click(); // L1: T8 is off
        settle(&mut h);
        h.get_by_label("Network test on L1 (STN001)");
        h.get_by_label("The cable runs at 100 Mbit/s instead of 1000");
        h.snapshot("panel_advanced");

        h.get_all_by_label("Turn SSH on").next().unwrap().click(); // T8
        settle(&mut h);
        h.get_by_label("Turn SSH on for T8 (STN022)");
        for pin in ["1111", "4826"] {
            h.get_by_label("Staff PIN").focus();
            h.run_steps(2);
            h.get_by_label("Staff PIN").type_text(pin);
            h.run_steps(2);
            if pin == "4826" {
                h.get_by_label("Wrong PIN");
                h.snapshot("panel_ssh_pin");
            }
            h.get_by_label("Allow SSH").click();
            settle(&mut h);
        }
        assert!(h.query_by_label("Turn SSH on for T8 (STN022)").is_none(), "the window closes");
        h.get_by_label("SSH to T8 (STN022) is being set up. The first time takes a few minutes.");
        let last = asked.lock().unwrap().last().cloned().unwrap();
        assert!(last == Ask::PcSsh { station_code: "STN022".into(), enable: true, admin_identity_id: "ID7".into(), pin: "4826".into() });
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn says_so_when_the_service_is_not_running() {
        let path = std::env::temp_dir().join("lanarchyx-panel-missing.json");
        let mut h = harness(path, Default::default(), no_asker());
        h.run();
        h.get_by_label("Hub service not running");
        h.snapshot("panel_no_service");
    }
}
