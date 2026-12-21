// Release builds on Windows use the GUI subsystem so no console window opens.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod art_panel;
mod cards;
mod discovery_ui;
mod install_ui;
mod layout;
mod manager;
mod run;
mod save_discovery_ui;
mod setup_ui;
mod status;
mod sync_ui;
mod table;
mod transfer_ui;
mod worker;

use eframe::egui;

const ICON: &[u8] = include_bytes!("../../../assets/steamshelve.png");

fn main() -> eframe::Result {
    let argv: Vec<String> = std::env::args().collect();
    if let Some(args) = steamshelve_core::launch::run_command(&argv) {
        std::process::exit(run::main(args));
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("SteamShelve")
        .with_app_id("steamshelve")
        .with_inner_size([1100.0, 700.0])
        .with_min_inner_size([700.0, 400.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(ICON) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "SteamShelve",
        options,
        Box::new(|cc| Ok(Box::new(app::SteamShelveApp::new(cc.egui_ctx.clone())))),
    )
}
