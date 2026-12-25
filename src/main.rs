#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop;
mod icon;
mod model;
mod runner;
mod scanner;
mod ui;

use eframe::egui;
use model::WindowState;

fn main() -> eframe::Result<()> {
    let title = format!(
        "熊猫装机盒 v{} · Windows 离线一键装机工具",
        env!("CARGO_PKG_VERSION")
    );

    let packages_dir = scanner::resolve_default_packages_dir();
    let window_state_path = packages_dir
        .parent()
        .unwrap_or(&packages_dir)
        .join("window.toml");
    let saved_win = WindowState::load(&window_state_path);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(title)
        .with_icon(icon::panda_window_icon())
        .with_min_inner_size([640.0, 440.0]);

    let initial_zoom = if let Some(ref st) = saved_win {
        viewport = viewport
            .with_position([st.x, st.y])
            .with_inner_size([st.width.clamp(640.0, 2400.0), st.height.clamp(440.0, 1600.0)]);
        st.ui_zoom.clamp(0.70, 1.25)
    } else {
        viewport = viewport.with_inner_size([840.0, 560.0]);
        0.92
    };

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "熊猫装机盒",
        options,
        Box::new(move |cc| {
            Ok(Box::new(ui::InstallerApp::new(
                cc,
                window_state_path,
                initial_zoom,
            )))
        }),
    )
}
