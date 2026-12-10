//! The counter window: hub status, Newt and the LAN cache, the café's PCs with Turn on,
//! and the last Turn on signals. It only reads the service's status file and sends
//! Wake-on-LAN on the café network; it never talks to KungOS itself.

use eframe::egui::{
    self, Align, Button, Color32, CornerRadius, Frame, Grid, Layout, Margin, RichText, ScrollArea, Stroke, Ui,
    Vec2, Visuals,
};
use lanarchyx_common::status::{ago_at, now, Status, Wake};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::view::{self, Service, Tone};

const RELOAD_EVERY: Duration = Duration::from_secs(2);
const KEEP_HERE: usize = 20;

pub type Waker = Box<dyn Fn(&str) -> Result<usize, String>>;

pub struct PanelApp {
    status_path: PathBuf,
    status: Result<Status, String>,
    loaded_at: Option<Instant>,
    here_wakes: Vec<Wake>,
    message: Option<(String, Tone)>,
    waker: Waker,
    clock: Box<dyn Fn() -> u64>,
    pid_alive: Box<dyn Fn(u32) -> bool>,
}

pub fn pid_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

impl PanelApp {
    pub fn new(status_path: PathBuf, waker: Waker) -> PanelApp {
        PanelApp {
            status_path,
            status: Err(String::new()),
            loaded_at: None,
            here_wakes: Vec::new(),
            message: None,
            waker,
            clock: Box::new(now),
            pid_alive: Box::new(pid_alive),
        }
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
        }
    }

    fn wake(&mut self, code: &str, name: &str, mac: &str) {
        let at = (self.clock)();
        let result = (self.waker)(mac);
        let who = if name.is_empty() || name == code { code.to_string() } else { format!("{name} ({code})") };
        self.message = Some(match &result {
            Ok(_) => (format!("Turn on sent to {who}. It takes up to a minute to start."), Tone::Good),
            Err(e) => (format!("Turn on to {who} failed: {e}"), Tone::Bad),
        });
        self.here_wakes.insert(0, Wake {
            at,
            station_code: code.to_string(),
            mac_address: mac.to_string(),
            error: result.err(),
        });
        self.here_wakes.truncate(KEEP_HERE);
    }

    pub fn draw(&mut self, ui: &mut Ui) {
        self.reload_if_due();
        let now = (self.clock)();
        let service = view::service(self.status.as_ref().map_err(String::as_str), now, &self.pid_alive);
        let st = self.status.clone().unwrap_or_default();

        egui::Panel::top("top").frame(bar_frame()).show(ui, |ui| self.top_bar(ui, &st, &service, now));
        egui::CentralPanel::default().frame(page_frame()).show(ui, |ui| {
            ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(12.0, 12.0);
                self.banners(ui, &st, &service, now);
                if self.status.is_ok() {
                    cards(ui, &st, now);
                    self.pcs(ui, &st);
                }
                self.wakes(ui, &st, now);
            });
        });
    }

    fn top_bar(&self, ui: &mut Ui, st: &Status, service: &Service, now: u64) {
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
            Grid::new("pcs").num_columns(6).striped(true).spacing([24.0, 10.0]).min_col_width(60.0).show(ui, |ui| {
                for h in ["PC", "Station", "Address", "Power", "Hub sign-in", ""] {
                    ui.label(RichText::new(h).color(TEXT_DIM).small());
                }
                ui.end_row();
                for pc in &st.pcs {
                    ui.label(RichText::new(if pc.name.is_empty() { &pc.station_code } else { &pc.name }).strong());
                    ui.label(RichText::new(&pc.station_code).monospace().color(TEXT_DIM));
                    ui.label(RichText::new(pc.ipv4.as_deref().filter(|s| !s.is_empty()).unwrap_or("-")).monospace());
                    let (p, tone) = view::power(pc);
                    dot_label(ui, p, tone);
                    let (k, tone) = view::key_state(pc, st.ssh_access_on);
                    dot_label(ui, k, tone);
                    match view::can_wake(pc) {
                        Ok(mac) => {
                            let b = Button::new(RichText::new("Turn on").color(BG).strong())
                                .fill(ACCENT)
                                .min_size(Vec2::new(84.0, 26.0));
                            if ui.add(b).clicked() {
                                wake = Some((pc.station_code.clone(), pc.name.clone(), mac));
                            }
                        }
                        Err(why) => {
                            ui.add_enabled(false, Button::new("Turn on").min_size(Vec2::new(84.0, 26.0)))
                                .on_disabled_hover_text(why);
                        }
                    }
                    ui.end_row();
                }
            });
        });
        if let Some((code, name, mac)) = wake {
            self.wake(&code, &name, &mac);
        }
    }

    fn wakes(&self, ui: &mut Ui, st: &Status, now: u64) {
        let list = view::recent_wakes(&st.wakes, &self.here_wakes, 8);
        if list.is_empty() {
            return;
        }
        card(ui, |ui| {
            heading(ui, "Last Turn on");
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

fn cards(ui: &mut Ui, st: &Status, now: u64) {
    let report = st.report.as_ref();
    let field = |path: &[&str]| -> Option<&serde_json::Value> {
        let mut v = report?;
        for k in path {
            v = v.get(*k)?;
        }
        Some(v)
    };
    ui.columns(3, |cols| {
        card(&mut cols[0], |ui| {
            heading(ui, "This hub");
            kv(ui, "LAN address", field(&["lan_ip"]).and_then(|v| v.as_str()).unwrap_or("-"));
            ui.horizontal(|ui| {
                ui.label(RichText::new("SSH to PCs").color(TEXT_DIM));
                if st.ssh_access_on {
                    dot_label(ui, "On", Tone::Good);
                } else {
                    dot_label(ui, "Off", Tone::Quiet);
                }
            });
            if !st.key_fingerprint.is_empty() {
                kv(ui, "Key", &short_fp(&st.key_fingerprint));
            }
            if let Some(u) = field(&["host", "uptime_seconds"]).and_then(|v| v.as_u64()) {
                kv(ui, "Up for", &view::uptime(u));
            }
            kv(ui, "Reported", &ago_at(st.report_at, now));
        });
        card(&mut cols[1], |ui| {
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
        card(&mut cols[2], |ui| {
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
    use lanarchyx_common::status::HubPc;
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
            ssh_access_on: true,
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
            wakes: vec![Wake { at: NOW - 600, station_code: "STN004".into(), mac_address: "x".into(), error: None }],
            ..Default::default()
        };
        st.save_to(path).unwrap();
    }

    fn harness(path: PathBuf, sent: Rc<RefCell<Vec<String>>>) -> Harness<'static, PanelApp> {
        Harness::builder().with_size(Vec2::new(1100.0, 760.0)).wgpu().build_eframe(move |cc| {
            apply_look(&cc.egui_ctx);
            PanelApp::new(path, Box::new(move |mac: &str| {
                sent.borrow_mut().push(mac.to_string());
                Ok(4)
            }))
            .with_clock(NOW)
        })
    }

    #[test]
    fn shows_the_hub_and_turns_a_pc_on() {
        let path = std::env::temp_dir().join(format!("lanarchyx-panel-{}.json", std::process::id()));
        fixture(&path);
        let sent = Rc::new(RefCell::new(Vec::new()));
        let mut h = harness(path.clone(), sent.clone());
        h.run();
        h.get_by_label("Hub service running");
        h.get_by_label("DNMH001");
        assert_eq!(h.get_all_by_label("Hub can sign in").count(), 2);
        h.get_by_label("Setup failed");
        h.get_by_label("83%");
        h.snapshot("panel_running");

        // The first Turn on is T8 (off, has a MAC); the others are on or have no MAC.
        h.get_all_by_label("Turn on").next().unwrap().click();
        h.run();
        assert_eq!(sent.borrow().as_slice(), ["00:E0:4C:1C:FC:DA"]);
        h.get_by_label("Turn on sent to T8 (STN022). It takes up to a minute to start.");
        h.snapshot("panel_after_turn_on");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn says_so_when_the_service_is_not_running() {
        let path = std::env::temp_dir().join("lanarchyx-panel-missing.json");
        let mut h = harness(path, Rc::new(RefCell::new(Vec::new())));
        h.run();
        h.get_by_label("Hub service not running");
        h.snapshot("panel_no_service");
    }
}
