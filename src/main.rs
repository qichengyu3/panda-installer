#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop;
mod icon;
mod model;
mod runner;
mod scanner;
mod ui;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let title = format!(
        "熊猫装机盒 v{} · Windows 离线一键装机工具",
        env!("CARGO_PKG_VERSION")
    );
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_icon(icon::panda_window_icon())
            .with_inner_size([840.0, 560.0])
            .with_min_inner_size([640.0, 440.0]),
        ..Default::default()
    };

    eframe::run_native(
        "熊猫装机盒",
        options,
        Box::new(|cc| Ok(Box::new(ui::InstallerApp::new(cc)))),
    )
}
