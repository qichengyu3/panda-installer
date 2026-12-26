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

#[derive(Debug, Clone, Copy)]
struct RenderPlan {
    use_wgpu: bool,
    has_hardware_gpu: bool,
    use_acrylic_glass: bool,
}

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

/// 启动前 2ms 探测本机显卡与 Windows 版本：
/// - Win11 22H2+ 且存在硬件显卡 -> wgpu (DX12) + 原生透明 Acrylic 毛玻璃
/// - Win10 或未装显卡驱动的新机（仅有 DX12 WARP 软渲染）-> wgpu (DX12 WARP) + 不透明高对比界面（零拖动卡顿、零透明伪影）
/// - 极老精简系统无任何 wgpu 适配器 -> 自动切换 OpenGL (glow) 渲染器
fn detect_render_plan(force_warp: bool) -> RenderPlan {
    let backends = wgpu::Backends::DX12 | wgpu::Backends::VULKAN | wgpu::Backends::GL;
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

    let has_any_wgpu = if force_warp {
        adapters
            .iter()
            .any(|a| a.get_info().device_type == wgpu::DeviceType::Cpu)
    } else {
        !adapters.is_empty()
    };

    let has_hardware_gpu = !force_warp
        && adapters.iter().any(|a| {
            matches!(
                a.get_info().device_type,
                wgpu::DeviceType::DiscreteGpu
                    | wgpu::DeviceType::IntegratedGpu
                    | wgpu::DeviceType::VirtualGpu
            )
        });

    #[cfg(target_os = "windows")]
    let win11_acrylic_ok = model::win_pos::supports_win11_native_acrylic();
    #[cfg(not(target_os = "windows"))]
    let win11_acrylic_ok = false;

    RenderPlan {
        use_wgpu: has_any_wgpu,
        has_hardware_gpu,
        use_acrylic_glass: has_any_wgpu && has_hardware_gpu && win11_acrylic_ok,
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

    let force_warp = std::env::var("PANDA_FORCE_WARP").is_ok();
    let plan = detect_render_plan(force_warp);

    let viewport = egui::ViewportBuilder::default()
        .with_title(title.clone())
        .with_icon(icon::panda_window_icon())
        .with_transparent(plan.use_acrylic_glass)
        .with_inner_size([init_w, init_h])
        .with_min_inner_size([680.0, 460.0]);

    let wgpu_setup = egui_wgpu::WgpuSetup::CreateNew(egui_wgpu::WgpuSetupCreateNew {
        instance_descriptor: wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12 | wgpu::Backends::VULKAN | wgpu::Backends::GL,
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
        renderer: if plan.use_wgpu {
            eframe::Renderer::Wgpu
        } else {
            eframe::Renderer::Glow
        },
        hardware_acceleration: eframe::HardwareAcceleration::Preferred,
        wgpu_options: egui_wgpu::WgpuConfiguration {
            wgpu_setup,
            ..Default::default()
        },
        ..Default::default()
    };

    let use_acrylic = plan.use_acrylic_glass;
    let is_software_render = !plan.has_hardware_gpu;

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
                use_acrylic,
                is_software_render,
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
