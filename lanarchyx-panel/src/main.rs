//! lanarchyx-panel: the LanARCHYX hub's counter window.
//!
//!   lanarchyx-panel [--status PATH]
//!
//! Reads the hub service's status file (default /run/lanarchyx-hub/status.json) every two
//! seconds and sends Power on (Wake-on-LAN) to a café PC from the counter. Tests and SSH to one
//! PC go through the hub service (its panel.sock). Needs no root.

mod app;
mod renew;
mod view;

use lanarchyx_common::{panel, status::STATUS_PATH, wol};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

    let own_file = renew::OwnFile::now();
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("LanARCHYX Hub")
            .with_app_id("lanarchyx-panel")
            .with_inner_size([1180.0, 900.0])
            .with_min_inner_size([760.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "LanARCHYX Hub",
        options,
        Box::new(move |cc| {
            app::apply_look(&cc.egui_ctx);
            let app = app::PanelApp::new(
                status_path.clone(),
                Box::new(wol::send),
                Arc::new(|what| panel::ask(Path::new(panel::SOCKET_PATH), &what)),
            );
            if let Some(f) = own_file {
                f.watch(status_path, app.busy());
            }
            Ok(Box::new(app))
        }),
    )
}
