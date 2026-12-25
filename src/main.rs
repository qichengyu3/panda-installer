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

    let (init_w, init_h, init_zoom, restore_phys_pos) = if let Some(ref st) = saved_win {
        (
            st.logical_w.clamp(640.0, 1800.0),
            st.logical_h.clamp(440.0, 1200.0),
            st.ui_zoom.clamp(0.70, 1.25),
            Some((st.phys_x, st.phys_y)),
        )
    } else {
        (1100.0, 730.0, 1.0, None)
    };

    let viewport = egui::ViewportBuilder::default()
        .with_title(title.clone())
        .with_icon(icon::panda_window_icon())
        .with_decorations(false)
        .with_transparent(true)
        .with_inner_size([init_w, init_h])
        .with_min_inner_size([680.0, 460.0]);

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
                title,
                window_state_path,
                init_zoom,
                restore_phys_pos,
            )))
        }),
    )
}
