#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop;
mod icon;
mod model;
mod runner;
mod scanner;
mod ui;

use eframe::egui;
use model::WindowState;

fn main() {
    install_panic_handler();

    if let Err(err) = run_app() {
        let msg = format!(
            "熊猫装机盒启动失败：\n\n{}\n\n详细日志已写入程序同目录的 startup-error.log。",
            err
        );
        write_startup_error(&msg);
        show_error_dialog("熊猫装机盒 - 启动失败", &msg);
    }
}

fn run_app() -> eframe::Result<()> {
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
        .with_transparent(true)
        .with_inner_size([init_w, init_h])
        .with_min_inner_size([680.0, 460.0]);

    // 优先使用 DirectX 12 (wgpu) 渲染：全新重装的 Windows 10/11 即使没装显卡驱动，
    // 也能自动回退到系统内置 DirectX WARP 软渲染正常打开，彻底解决 OpenGL 1.1 静默闪退问题
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        hardware_acceleration: eframe::HardwareAcceleration::Preferred,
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

fn install_panic_handler() {
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("程序发生未捕获异常：\n\n{}", info);
        write_startup_error(&msg);
        show_error_dialog("熊猫装机盒 - 运行异常", &msg);
    }));
}

fn write_startup_error(msg: &str) {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let log_path = dir.join("startup-error.log");
            let _ = std::fs::write(log_path, msg);
        }
    }
}

#[cfg(target_os = "windows")]
fn show_error_dialog(title: &str, msg: &str) {
    use std::ffi::c_void;
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut c_void,
            lp_text: *const u16,
            lp_caption: *const u16,
            u_type: u32,
        ) -> i32;
    }
    let text_w: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
    let title_w: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = MessageBoxW(
            std::ptr::null_mut(),
            text_w.as_ptr(),
            title_w.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(not(target_os = "windows"))]
fn show_error_dialog(title: &str, msg: &str) {
    eprintln!("{}: {}", title, msg);
}
