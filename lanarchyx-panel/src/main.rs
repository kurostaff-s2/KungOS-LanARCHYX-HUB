//! lanarchyx-panel: the LanARCHYX hub's counter window.
//!
//!   lanarchyx-panel [--status PATH]
//!
//! Reads the hub service's status file (default /run/lanarchyx-hub/status.json) every two
//! seconds and sends Turn on (Wake-on-LAN) to a café PC from the counter. Needs no root.

mod app;
mod view;

use lanarchyx_common::{status::STATUS_PATH, wol};
use std::path::PathBuf;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("lanarchyx-panel {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("usage: lanarchyx-panel [--status PATH]");
        return Ok(());
    }
    let status_path = args
        .iter()
        .position(|a| a == "--status")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(STATUS_PATH));

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("LanARCHYX Hub")
            .with_app_id("lanarchyx-panel")
            .with_inner_size([1100.0, 760.0])
            .with_min_inner_size([760.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "LanARCHYX Hub",
        options,
        Box::new(move |cc| {
            app::apply_look(&cc.egui_ctx);
            Ok(Box::new(app::PanelApp::new(status_path, Box::new(wol::send))))
        }),
    )
}
