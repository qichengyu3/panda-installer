#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop;
mod icon;
mod model;
mod runner;
mod scanner;
mod ui;

use eframe::egui;
use eframe::egui_wgpu;
use model::WindowState;
use std::sync::Arc;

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

/// 启动前快速探测本机是否存在可用 DX12/Vulkan wgpu 适配器（含系统内置 DX12 WARP 软渲染）；
/// 跳过缓慢的 ANGLE/GL 枚举，显著加快冷启动与退出释放速度。
fn has_usable_wgpu_adapter(force_warp: bool) -> bool {
    let backends = wgpu::Backends::DX12 | wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends,
        flags: wgpu::InstanceFlags::empty(),
        backend_options: wgpu::BackendOptions {
            dx12: wgpu::Dx12BackendOptions {
                shader_compiler: wgpu::Dx12Compiler::Fxc,
            },
            ..Default::default()
        },
    });
    let adapters = instance.enumerate_adapters(backends);

    if force_warp {
        adapters
            .iter()
            .any(|a| a.get_info().device_type == wgpu::DeviceType::Cpu)
    } else {
        !adapters.is_empty()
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
            st.logical_w.clamp(680.0, 1800.0),
            st.logical_h.clamp(460.0, 1200.0),
            st.ui_zoom.clamp(0.70, 1.25),
            Some((st.phys_x, st.phys_y)),
        )
    } else {
        (1100.0, 730.0, 1.0, None)
    };

    let force_warp = std::env::var("PANDA_FORCE_WARP").is_ok();
    let use_wgpu = has_usable_wgpu_adapter(force_warp);

    let launch_with_renderer = |renderer: eframe::Renderer| -> eframe::Result<()> {
        let viewport = egui::ViewportBuilder::default()
            .with_title(title.clone())
            .with_icon(icon::panda_window_icon())
            .with_transparent(false)
            .with_inner_size([init_w, init_h])
            .with_min_inner_size([680.0, 460.0]);

        let wgpu_setup = egui_wgpu::WgpuSetup::CreateNew(egui_wgpu::WgpuSetupCreateNew {
            instance_descriptor: wgpu::InstanceDescriptor {
                backends: wgpu::Backends::DX12 | wgpu::Backends::VULKAN,
                flags: wgpu::InstanceFlags::empty(),
                backend_options: wgpu::BackendOptions {
                    dx12: wgpu::Dx12BackendOptions {
                        // 使用 Windows 系统自带的 d3dcompiler_47.dll (FXC)，不依赖外部 dxcompiler.dll
                        shader_compiler: wgpu::Dx12Compiler::Fxc,
                    },
                    ..Default::default()
                },
            },
            power_preference: wgpu::PowerPreference::LowPower,
            native_adapter_selector: Some(Arc::new(move |adapters, surface| {
                let mut candidates: Vec<(i32, &wgpu::Adapter)> = adapters
                    .iter()
                    .filter(|a| surface.map(|s| a.is_surface_supported(s)).unwrap_or(true))
                    .filter(|a| !force_warp || a.get_info().device_type == wgpu::DeviceType::Cpu)
                    .map(|a| {
                        let info = a.get_info();
                        let type_score = match info.device_type {
                            wgpu::DeviceType::DiscreteGpu => 400,
                            wgpu::DeviceType::IntegratedGpu => 300,
                            wgpu::DeviceType::VirtualGpu => 200,
                            wgpu::DeviceType::Other => 150,
                            wgpu::DeviceType::Cpu => 100,
                        };
                        let backend_score = match info.backend {
                            wgpu::Backend::Dx12 => 30,
                            wgpu::Backend::Vulkan => 20,
                            wgpu::Backend::Gl => 10,
                            _ => 0,
                        };
                        (type_score + backend_score, a)
                    })
                    .collect();

                candidates.sort_by_key(|a| std::cmp::Reverse(a.0));

                if let Some((_, best)) = candidates.first() {
                    Ok((*best).clone())
                } else {
                    let summary: Vec<String> = adapters
                        .iter()
                        .map(|a| {
                            let i = a.get_info();
                            format!("{} ({:?}, {:?})", i.name, i.backend, i.device_type)
                        })
                        .collect();
                    Err(format!(
                        "未找到兼容的图形适配器（已枚举 {} 个: [{}]）",
                        adapters.len(),
                        summary.join(", ")
                    ))
                }
            })),
            device_descriptor: Arc::new(|adapter| {
                let limits = adapter.limits();
                let base = if adapter.get_info().backend == wgpu::Backend::Gl {
                    wgpu::Limits::downlevel_webgl2_defaults()
                } else {
                    wgpu::Limits::downlevel_defaults()
                };
                wgpu::DeviceDescriptor {
                    label: Some("panda_installer_wgpu_device"),
                    required_features: wgpu::Features::default(),
                    required_limits: wgpu::Limits {
                        max_texture_dimension_2d: limits.max_texture_dimension_2d.min(8192),
                        ..base.using_resolution(limits)
                    },
                    memory_hints: wgpu::MemoryHints::MemoryUsage,
                }
            }),
            trace_path: None,
        });

        let options = eframe::NativeOptions {
            viewport,
            renderer,
            hardware_acceleration: eframe::HardwareAcceleration::Preferred,
            wgpu_options: egui_wgpu::WgpuConfiguration {
                wgpu_setup,
                ..Default::default()
            },
            ..Default::default()
        };

        let title_c = title.clone();
        let state_path_c = window_state_path.clone();
        eframe::run_native(
            "熊猫装机盒",
            options,
            Box::new(move |cc| {
                Ok(Box::new(ui::InstallerApp::new(
                    cc,
                    title_c,
                    state_path_c,
                    [init_w, init_h],
                    init_zoom,
                    restore_phys_pos,
                )))
            }),
        )
    };

    if use_wgpu {
        match launch_with_renderer(eframe::Renderer::Wgpu) {
            Ok(()) => Ok(()),
            Err(wgpu_err) => {
                // wgpu 实际创建 Surface/Device 失败时自动无感降级到 OpenGL (Glow)
                write_startup_error(&format!(
                    "wgpu 初始化失败，已自动尝试降级为 OpenGL(Glow) 渲染：{}\n",
                    wgpu_err
                ));
                launch_with_renderer(eframe::Renderer::Glow)
            }
        }
    } else {
        launch_with_renderer(eframe::Renderer::Glow)
    }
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
