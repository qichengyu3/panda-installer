use crate::desktop::{
    scan_desktop_candidates, start_extract_queue, DesktopCandidate, DesktopSourceKind,
    ExtractEvent, ExtractHandle, ExtractStatus,
};
use crate::icon::{load_gemini_nebula_texture, load_panda_avatar_texture};
use crate::model::{ensure_valid_install_dir, AppItem, InstallStatus, WindowState};
use crate::runner::{start_install_queue, InstallHandle, WorkerEvent};
use crate::scanner::{
    config_path_for_packages_dir, load_saved_config, rename_packages_with_versions,
    resolve_default_packages_dir, save_config, scan_packages_dir,
};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const MAX_LOGS: usize = 500;

/// 编译期精准预乘 RGBA（严格保证 r/g/b <= a，避免 wgpu 偏色过曝）
const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let pr = ((r as u16 * a as u16 + 127) / 255) as u8;
    let pg = ((g as u16 * a as u16 + 127) / 255) as u8;
    let pb = ((b as u16 * a as u16 + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(pr, pg, pb, a)
}

// Gemini 极光 + 统一高对比玻璃色板（杜绝浅色模式发白与偏色）
const GEMINI_TOPBAR: Color32 = rgba(18, 20, 34, 180); // 顶部统一深靛磨砂导航
const GEMINI_CAPSULE: Color32 = rgba(24, 27, 46, 160); // 主交互胶囊面板
const GEMINI_CARD: Color32 = rgba(22, 25, 44, 134); // 列表卡片统一轻透玻璃
const GEMINI_BOTTOM: Color32 = rgba(18, 20, 34, 190); // 底部统一操作栏
const GEMINI_SURFACE_DEEP: Color32 = rgba(14, 16, 28, 200); // 统一深靛进度槽/日志底
const GEMINI_INPUT_BG: Color32 = rgba(14, 17, 30, 215); // 输入框暗色玻璃底（永不发白）
const GEMINI_CHIP: Color32 = rgba(46, 52, 86, 148); // 统一胶囊标签/次级按钮
const GEMINI_BORDER: Color32 = rgba(138, 152, 214, 82); // 清晰细腻玻璃亮边
const GEMINI_DIVIDER: Color32 = rgba(120, 134, 196, 62);
const GEMINI_TEXT: Color32 = Color32::from_rgb(246, 248, 255); // #f6f8ff 高醒目纯亮冰白主字
const GEMINI_MUTED: Color32 = Color32::from_rgb(202, 210, 232); // #cad2e8 清晰高对比次级银蓝字
const GEMINI_HINT: Color32 = Color32::from_rgb(162, 174, 208); // #a2aed0 清晰占位提示字
const GEMINI_BLUE: Color32 = Color32::from_rgb(156, 198, 255); // #9cc6ff 醒目 Gemini 冰蓝强调
const GEMINI_BLUE_INK: Color32 = Color32::from_rgb(10, 15, 28); // 淡蓝主按钮深墨字
const GEMINI_GREEN: Color32 = Color32::from_rgb(112, 234, 160); // #70eaa0 醒目成功翡翠绿
const GEMINI_AMBER: Color32 = Color32::from_rgb(255, 218, 106); // #ffda6a 醒目提示金黄
const GEMINI_RED: Color32 = Color32::from_rgb(255, 140, 132); // #ff8c84 醒目错误珊瑚红

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    InstallList,
    DesktopExtract,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopFilter {
    All,
    InstallersOnly,
    ShortcutsOnly,
}

#[derive(Debug, Clone)]
struct CompletionModal {
    title: String,
    subtitle: String,
    success: usize,
    failed: usize,
    skipped: usize,
    is_extract: bool,
    failed_details: Vec<(String, String)>,
    report_path: Option<PathBuf>,
}

pub struct InstallerApp {
    active_tab: ActiveTab,
    panda_avatar: egui::TextureHandle,
    nebula_bg: egui::TextureHandle,

    // 装机列表状态
    packages_dir: PathBuf,
    install_dir: String,
    apply_install_dir: bool,
    create_shortcut_for_zip: bool,
    zip_concurrency: usize,
    items: Vec<AppItem>,
    pkg_scan_gen: u64,
    pkg_scan_rx: Option<Receiver<(u64, Vec<AppItem>)>>,
    search_query: String,
    selected_category: String,
    worker: Option<InstallHandle>,
    total_to_install: usize,
    completed_count: usize,

    // 桌面扫描提取状态
    desktop_items: Vec<DesktopCandidate>,
    desktop_scanned_once: bool,
    desktop_scan_gen: u64,
    desktop_scan_rx: Option<Receiver<(u64, Vec<DesktopCandidate>)>>,
    scan_include_installers: bool,
    scan_include_shortcuts: bool,
    scan_include_downloads: bool,
    desktop_filter: DesktopFilter,
    desktop_search: String,
    extract_category: String,
    move_instead_of_copy: bool,
    fast_pack_store: bool,
    extract_worker: Option<ExtractHandle>,
    total_to_extract: usize,
    extracted_count: usize,
    current_extract_frac: f32,
    current_extract_detail: String,

    // 共用状态
    window_title: String,
    window_state_path: PathBuf,
    use_acrylic_glass: bool,
    is_software_render: bool,
    cached_hwnd: Option<isize>,
    titlebar_applied: bool,
    pending_restore_pos: Option<(i32, i32)>,
    last_phys_pos: Option<(i32, i32)>,
    last_logical_size: Option<[f32; 2]>,
    preferred_logical_size: [f32; 2],
    last_native_ppp: Option<f32>,
    dpi_changed_at: Option<Instant>,
    pending_dpi_refit: bool,
    ui_zoom: f32,
    logs: VecDeque<String>,
    toast_msg: Option<String>,
    completion_modal: Option<CompletionModal>,
    last_report_path: Option<PathBuf>,
    cached_disk_free: Option<u64>,
    last_disk_check: Option<Instant>,
    show_logs: bool,
}

impl InstallerApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        window_title: String,
        window_state_path: PathBuf,
        initial_zoom: f32,
        pending_restore_pos: Option<(i32, i32)>,
        use_acrylic_glass: bool,
        is_software_render: bool,
    ) -> Self {
        setup_chinese_fonts(&cc.egui_ctx);
        configure_gemini_style(&cc.egui_ctx);

        let packages_dir = resolve_default_packages_dir();
        let cfg_path = config_path_for_packages_dir(&packages_dir);
        let saved = load_saved_config(&cfg_path);
        let (valid_install_dir, install_dir_adjusted) =
            ensure_valid_install_dir(&saved.install_dir);
        let panda_avatar = load_panda_avatar_texture(&cc.egui_ctx);
        let nebula_bg = load_gemini_nebula_texture(&cc.egui_ctx, use_acrylic_glass);

        let mut app = Self {
            active_tab: ActiveTab::InstallList,
            panda_avatar,
            nebula_bg,
            packages_dir,
            install_dir: valid_install_dir,
            apply_install_dir: saved.apply_install_dir,
            create_shortcut_for_zip: saved.create_desktop_shortcut_for_zip,
            zip_concurrency: saved.zip_concurrency.clamp(1, 4),
            items: Vec::new(),
            pkg_scan_gen: 0,
            pkg_scan_rx: None,
            search_query: String::new(),
            selected_category: "全部".to_string(),
            worker: None,
            total_to_install: 0,
            completed_count: 0,

            desktop_items: Vec::new(),
            desktop_scanned_once: false,
            desktop_scan_gen: 0,
            desktop_scan_rx: None,
            scan_include_installers: true,
            scan_include_shortcuts: true,
            scan_include_downloads: false,
            desktop_filter: DesktopFilter::All,
            desktop_search: String::new(),
            extract_category: "桌面提取".to_string(),
            move_instead_of_copy: false,
            fast_pack_store: true,
            extract_worker: None,
            total_to_extract: 0,
            extracted_count: 0,
            current_extract_frac: 0.0,
            current_extract_detail: String::new(),

            logs: VecDeque::with_capacity(64),
            toast_msg: None,
            completion_modal: None,
            last_report_path: None,
            cached_disk_free: None,
            last_disk_check: None,
            show_logs: false,
            window_title,
            window_state_path,
            use_acrylic_glass,
            is_software_render,
            cached_hwnd: None,
            titlebar_applied: false,
            pending_restore_pos,
            last_phys_pos: None,
            last_logical_size: None,
            preferred_logical_size: [1100.0, 730.0],
            last_native_ppp: None,
            dpi_changed_at: None,
            pending_dpi_refit: false,
            ui_zoom: initial_zoom,
        };
        if install_dir_adjusted {
            let cur = app.install_dir.clone();
            app.push_log(format!(
                "提示：原安装盘符在本机不存在，已自动切换默认安装目录为 {}",
                cur
            ));
        }
        // 异步启动首次扫描：主线程零阻塞，窗口瞬间弹出
        app.trigger_packages_scan(false);
        app
    }

    fn refresh_disk_free(&mut self, force: bool) {
        let stale = self
            .last_disk_check
            .map(|t| t.elapsed() >= Duration::from_secs(2))
            .unwrap_or(true);
        if !force && !stale {
            return;
        }
        self.last_disk_check = Some(Instant::now());
        #[cfg(target_os = "windows")]
        {
            self.cached_disk_free = crate::model::win_pos::disk_space_for_path(
                std::path::Path::new(self.install_dir.trim()),
            )
            .map(|(avail, _)| avail);
        }
    }

    fn push_log(&mut self, line: String) {
        if self.logs.len() >= MAX_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
    }

    fn is_busy(&self) -> bool {
        self.worker.is_some() || self.extract_worker.is_some()
    }

    fn rescan_packages(&mut self) {
        self.trigger_packages_scan(true);
    }

    fn trigger_packages_scan(&mut self, show_toast: bool) {
        self.pkg_scan_gen = self.pkg_scan_gen.wrapping_add(1);
        let gen = self.pkg_scan_gen;
        let dir = self.packages_dir.clone();
        let install_dir = self.install_dir.clone();
        let (tx, rx) = mpsc::channel();
        self.pkg_scan_rx = Some(rx);
        if show_toast {
            self.toast_msg = Some("正在扫描软件包...".to_string());
        }
        thread::spawn(move || {
            let cfg_path = config_path_for_packages_dir(&dir);
            let saved = load_saved_config(&cfg_path);
            let list = scan_packages_dir(&dir, &saved, &install_dir);
            let _ = tx.send((gen, list));
        });
    }

    fn trigger_desktop_scan(&mut self) {
        self.desktop_scanned_once = true;
        self.desktop_scan_gen = self.desktop_scan_gen.wrapping_add(1);
        let gen = self.desktop_scan_gen;
        let include_installers = self.scan_include_installers;
        let include_shortcuts = self.scan_include_shortcuts;
        let include_downloads = self.scan_include_downloads;

        let existing_names: HashSet<String> = self
            .items
            .iter()
            .filter_map(|it| {
                it.full_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_lowercase())
            })
            .collect();

        let (tx, rx) = mpsc::channel();
        self.desktop_scan_rx = Some(rx);
        self.toast_msg = Some("正在扫描桌面...".to_string());

        thread::spawn(move || {
            let list = scan_desktop_candidates(
                include_installers,
                include_shortcuts,
                include_downloads,
                &existing_names,
            );
            let _ = tx.send((gen, list));
        });
    }

    fn save_current_config(&mut self) {
        let cfg_path = config_path_for_packages_dir(&self.packages_dir);
        match save_config(
            &cfg_path,
            &self.install_dir,
            self.apply_install_dir,
            self.create_shortcut_for_zip,
            self.zip_concurrency,
            &self.items,
        ) {
            Ok(()) => {
                self.toast_msg = Some("配置已保存".to_string());
                self.push_log(format!("已保存配置到: {}", cfg_path.display()));
            }
            Err(e) => {
                self.toast_msg = Some(e.clone());
                self.push_log(e);
            }
        }
    }

    fn start_install(&mut self) {
        let selected_items: Vec<AppItem> = self
            .items
            .iter()
            .filter(|i| i.selected)
            .cloned()
            .collect();

        if selected_items.is_empty() {
            self.toast_msg = Some("请至少勾选一个软件".to_string());
            return;
        }

        for item in &mut self.items {
            if item.selected {
                item.status = InstallStatus::Pending;
            }
        }

        self.total_to_install = selected_items.len();
        self.completed_count = 0;
        self.toast_msg = Some(format!(
            "双通道加速安装中（ZIP {} 并发 + EXE 串行）...",
            self.zip_concurrency
        ));
        self.show_logs = true;

        let log_path = self
            .packages_dir
            .parent()
            .unwrap_or(&self.packages_dir)
            .join("install.log");

        let handle = start_install_queue(
            selected_items,
            self.install_dir.clone(),
            self.apply_install_dir,
            self.create_shortcut_for_zip,
            self.zip_concurrency,
            log_path,
        );
        self.worker = Some(handle);
    }

    fn start_extract(&mut self) {
        let selected: Vec<DesktopCandidate> = self
            .desktop_items
            .iter()
            .filter(|i| i.selected)
            .cloned()
            .collect();

        if selected.is_empty() {
            self.toast_msg = Some("请先勾选要提取的项目".to_string());
            return;
        }

        for item in &mut self.desktop_items {
            if item.selected {
                item.status = ExtractStatus::Pending;
            }
        }

        self.total_to_extract = selected.len();
        self.extracted_count = 0;
        self.current_extract_frac = 0.0;
        self.current_extract_detail.clear();
        self.toast_msg = Some("正在提取到软件包...".to_string());
        self.show_logs = true;

        let handle = start_extract_queue(
            selected,
            self.packages_dir.clone(),
            self.extract_category.clone(),
            self.move_instead_of_copy,
            self.fast_pack_store,
        );
        self.extract_worker = Some(handle);
    }

    fn poll_background_tasks(&mut self) {
        let mut new_logs: Vec<String> = Vec::new();

        if let Some(rx) = &self.pkg_scan_rx {
            if let Ok((gen, list)) = rx.try_recv() {
                if gen == self.pkg_scan_gen {
                    let cnt = list.len();
                    self.items = list;
                    self.selected_category = "全部".to_string();
                    self.pkg_scan_rx = None;
                    new_logs.push(format!(
                        "已加载目录: {}（共发现 {} 个安装包）",
                        self.packages_dir.display(),
                        cnt
                    ));
                    if self.toast_msg.as_deref() == Some("正在扫描软件包...") {
                        self.toast_msg = Some(format!("已扫描到 {} 个软件包", cnt));
                    }
                }
            }
        }

        if let Some(rx) = &self.desktop_scan_rx {
            if let Ok((gen, list)) = rx.try_recv() {
                if gen == self.desktop_scan_gen {
                    let count = list.len();
                    let inst_cnt = list.iter().filter(|i| i.kind.is_direct_installer()).count();
                    let lnk_cnt = count.saturating_sub(inst_cnt);
                    self.desktop_items = list;
                    self.desktop_scan_rx = None;
                    self.toast_msg =
                        Some(format!("发现 {} 原安装包 · {} 桌面软件", inst_cnt, lnk_cnt));
                    new_logs.push(format!(
                        "桌面扫描完成：发现 {} 个原安装包，{} 个快捷方式软件",
                        inst_cnt, lnk_cnt
                    ));
                }
            }
        }

        let mut install_finished = false;
        if let Some(handle) = &self.worker {
            while let Ok(ev) = handle.rx.try_recv() {
                match ev {
                    WorkerEvent::ItemStatus { rel_path, status } => {
                        let is_done = matches!(
                            status,
                            InstallStatus::Success
                                | InstallStatus::Failed(_)
                                | InstallStatus::Skipped
                        );
                        if is_done {
                            self.completed_count += 1;
                        }
                        if let Some(item) = self.items.iter_mut().find(|i| i.rel_path == rel_path) {
                            if matches!(status, InstallStatus::Success) {
                                item.installed_locally = true;
                            }
                            item.status = status;
                        }
                    }
                    WorkerEvent::Log(line) => new_logs.push(line),
                    WorkerEvent::Finished {
                        success,
                        failed,
                        skipped,
                        failed_details,
                        report_path,
                    } => {
                        self.last_report_path = report_path.clone();
                        self.toast_msg = Some(format!(
                            "安装完成：成功 {} · 失败 {} · 跳过 {}",
                            success, failed, skipped
                        ));
                        self.completion_modal = Some(CompletionModal {
                            title: if failed > 0 {
                                format!("批量安装结束（{} 项失败）", failed)
                            } else {
                                "批量安装全部完成！".to_string()
                            },
                            subtitle: format!("安装目标目录：{}", self.install_dir),
                            success,
                            failed,
                            skipped,
                            is_extract: false,
                            failed_details,
                            report_path,
                        });
                        install_finished = true;
                    }
                }
            }
        }
        if install_finished {
            self.worker = None;
            self.refresh_disk_free(true);
        }

        let mut extract_finished = false;
        if let Some(handle) = &self.extract_worker {
            while let Ok(ev) = handle.rx.try_recv() {
                match ev {
                    ExtractEvent::Status { id, status } => {
                        let is_done = matches!(
                            status,
                            ExtractStatus::Done
                                | ExtractStatus::Failed(_)
                                | ExtractStatus::Skipped
                        );
                        if is_done {
                            self.extracted_count += 1;
                            self.current_extract_frac = 0.0;
                        }
                        if let Some(it) = self.desktop_items.iter_mut().find(|i| i.id == id) {
                            if matches!(status, ExtractStatus::Done) {
                                it.selected = false;
                            }
                            it.status = status;
                        }
                    }
                    ExtractEvent::Progress { item_frac, detail } => {
                        self.current_extract_frac = item_frac;
                        self.current_extract_detail = detail;
                    }
                    ExtractEvent::Log(line) => new_logs.push(line),
                    ExtractEvent::Finished {
                        success,
                        failed,
                        skipped,
                    } => {
                        self.current_extract_frac = 0.0;
                        self.current_extract_detail.clear();
                        self.toast_msg = Some(format!(
                            "提取完成：成功 {} · 失败 {} · 跳过 {}",
                            success, failed, skipped
                        ));
                        let dest_display = if self.extract_category.trim().is_empty() {
                            self.packages_dir.display().to_string()
                        } else {
                            self.packages_dir
                                .join(self.extract_category.trim())
                                .display()
                                .to_string()
                        };
                        self.completion_modal = Some(CompletionModal {
                            title: "桌面提取完成！".to_string(),
                            subtitle: format!("已收录到：{}", dest_display),
                            success,
                            failed,
                            skipped,
                            is_extract: true,
                            failed_details: Vec::new(),
                            report_path: None,
                        });
                        extract_finished = true;
                    }
                }
            }
        }
        if extract_finished {
            self.extract_worker = None;
            self.trigger_packages_scan(false);
        }

        for line in new_logs {
            self.push_log(line);
        }
    }

    fn categories(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for item in &self.items {
            set.insert(item.category.clone());
        }
        let mut list = vec!["全部".to_string()];
        list.extend(set);
        list
    }
}

impl eframe::App for InstallerApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        if self.use_acrylic_glass {
            egui::Rgba::TRANSPARENT.to_array()
        } else {
            Color32::from_rgb(10, 10, 17).to_normalized_gamma_f32()
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // 优雅中止所有后台安装/提取任务，避免孤儿进程或半成品文件残留
        if let Some(ref handle) = self.worker {
            handle.stop_all.store(true, Ordering::SeqCst);
        }
        if let Some(ref handle) = self.extract_worker {
            handle.stop_all.store(true, Ordering::SeqCst);
        }

        #[cfg(target_os = "windows")]
        let phys = self
            .cached_hwnd
            .and_then(crate::model::win_pos::get_physical_pos)
            .or(self.last_phys_pos);
        #[cfg(not(target_os = "windows"))]
        let phys = self.last_phys_pos;

        if let (Some((phys_x, phys_y)), Some([logical_w, logical_h])) =
            (phys, self.last_logical_size)
        {
            let state = WindowState {
                phys_x,
                phys_y,
                logical_w,
                logical_h,
                ui_zoom: self.ui_zoom,
            };
            state.save(&self.window_state_path);
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if (ctx.zoom_factor() - self.ui_zoom).abs() > 0.005 {
            ctx.set_zoom_factor(self.ui_zoom);
        }

        // 首次缓存窗口 HWND（后续零 FindWindowW 堆分配）
        #[cfg(target_os = "windows")]
        if self.cached_hwnd.is_none() {
            self.cached_hwnd = crate::model::win_pos::find_window_handle(&self.window_title);
        }

        // 首帧按 Win10/Win11 版本自适应应用深色标题栏与原生 Acrylic 毛玻璃
        if !self.titlebar_applied {
            #[cfg(target_os = "windows")]
            if let Some(hwnd) = self.cached_hwnd {
                if crate::model::win_pos::apply_gemini_frosted_glass(hwnd, self.use_acrylic_glass) {
                    self.titlebar_applied = true;
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                self.titlebar_applied = true;
            }
        }

        // 启动首帧通过 Win32 物理坐标一次性恢复上次关闭前的显示器位置（仅移动位置，不强改尺寸）
        #[cfg(target_os = "windows")]
        if let (Some(hwnd), Some((px, py))) = (self.cached_hwnd, self.pending_restore_pos) {
            self.pending_restore_pos = None;
            let _ = crate::model::win_pos::restore_physical_pos(hwnd, px, py);
        }

        // 监测跨屏 native_pixels_per_point 变化（4K 1.5 <-> 竖屏 2K 1.0）：
        // 500ms 防抖保护 preferred_logical_size 不被过渡帧污染，松手后通过 ViewportCommand::InnerSize 同步 winit+OpenGL
        let (cur_ppp, mon_size, pointer_down) = ctx.input(|i| {
            let vp = i.viewport();
            (
                vp.native_pixels_per_point,
                vp.monitor_size,
                i.pointer.any_down(),
            )
        });
        if let Some(ppp) = cur_ppp {
            if let Some(prev) = self.last_native_ppp {
                if (prev - ppp).abs() > 0.05 {
                    self.pending_dpi_refit = true;
                    self.dpi_changed_at = Some(Instant::now());
                }
            }
            self.last_native_ppp = Some(ppp);
        }
        if self.pending_dpi_refit && !pointer_down {
            self.pending_dpi_refit = false;
            self.dpi_changed_at = Some(Instant::now());
            let [mut w, mut h] = self.preferred_logical_size;
            if let Some(ms) = mon_size {
                w = w.min((ms.x * 0.90).max(680.0));
                h = h.min((ms.y * 0.88).max(460.0));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(w, h)));
        }

        #[cfg(target_os = "windows")]
        if let Some(hwnd) = self.cached_hwnd {
            if let Some(pos) = crate::model::win_pos::get_physical_pos(hwnd) {
                self.last_phys_pos = Some(pos);
            }
        }
        let in_dpi_cooldown = self
            .dpi_changed_at
            .map(|t| t.elapsed() < Duration::from_millis(500))
            .unwrap_or(false);
        ctx.input(|i| {
            let vp = i.viewport();
            if !vp.minimized.unwrap_or(false)
                && !self.pending_dpi_refit
                && !in_dpi_cooldown
                && !pointer_down
            {
                if let Some(inner) = vp.inner_rect {
                    let w = inner.width() * self.ui_zoom;
                    let h = inner.height() * self.ui_zoom;
                    if (680.0..=1800.0).contains(&w) && (460.0..=1200.0).contains(&h) {
                        self.last_logical_size = Some([w, h]);
                        self.preferred_logical_size = [w, h];
                    }
                }
            }
        });

        self.poll_background_tasks();
        self.refresh_disk_free(false);
        if self.is_busy() || self.desktop_scan_rx.is_some() || self.pkg_scan_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
        }

        let is_busy = self.is_busy();

        // 全宽主画布：整窗铺满深靛紫极光叠加在 Windows 原生 Acrylic 毛玻璃之上
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
                let full_rect = ui.max_rect();
                egui::Image::new((self.nebula_bg.id(), full_rect.size())).paint_at(ui, full_rect);

                // 1. 顶部一体化磨砂导航栏
                egui::TopBottomPanel::top("gemini_topbar")
                    .frame(
                        egui::Frame::NONE
                            .fill(GEMINI_TOPBAR)
                            .inner_margin(Margin::symmetric(18, 9))
                            .stroke(Stroke::new(1.0_f32, GEMINI_DIVIDER)),
                    )
                    .show_inside(ui, |ui| {
                        self.render_topbar(ui, is_busy);
                    });

                // 边缘流动极光边框（软件渲染模式降低重绘帧率，保持低 CPU 占用）
                draw_flowing_border_glow(ctx, ui.painter(), full_rect, self.is_software_render);

                // 2. 底部磨砂状态与一键操作栏
                egui::TopBottomPanel::bottom("gemini_bottom")
                    .frame(
                        egui::Frame::NONE
                            .fill(GEMINI_BOTTOM)
                            .inner_margin(Margin::symmetric(22, 11))
                            .stroke(Stroke::new(1.0_f32, GEMINI_DIVIDER)),
                    )
                    .show_inside(ui, |ui| {
                        if self.active_tab == ActiveTab::InstallList {
                            self.render_install_bottom_bar(ui);
                        } else {
                            self.render_extract_bottom_bar(ui);
                        }

                        if self.show_logs {
                            ui.add_space(8.0);
                            egui::Frame::NONE
                                .fill(GEMINI_SURFACE_DEEP)
                                .corner_radius(CornerRadius::same(12))
                                .stroke(Stroke::new(1.0_f32, GEMINI_BORDER))
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    egui::ScrollArea::vertical()
                                        .max_height(84.0)
                                        .stick_to_bottom(true)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            for line in &self.logs {
                                                ui.label(
                                                    RichText::new(line)
                                                        .monospace()
                                                        .size(11.5)
                                                        .color(GEMINI_MUTED),
                                                );
                                            }
                                        });
                                });
                        }
                    });

                // 3. 中间全宽内容区（舒适左右留白）
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(24, 14))
                    .show(ui, |ui| {
                        self.render_hero_capsule(ui, is_busy);
                        ui.add_space(10.0);

                        if self.active_tab == ActiveTab::InstallList {
                            self.render_install_list(ui, is_busy);
                        } else {
                            self.render_desktop_extract_list(ui, is_busy);
                        }
                    });
            });

        // 提取/安装完成居中毛玻璃提示弹窗
        self.render_completion_modal(ctx);
    }
}

impl InstallerApp {
    fn render_topbar(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        ui.horizontal(|ui| {
            // 左侧：熊猫图标 + 名称 + 版本
            ui.add(egui::Image::new((
                self.panda_avatar.id(),
                Vec2::splat(28.0),
            )));
            ui.add_space(4.0);
            ui.label(
                RichText::new("熊猫装机盒")
                    .size(15.5)
                    .strong()
                    .color(GEMINI_TEXT),
            );
            ui.label(
                RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .monospace()
                    .size(11.5)
                    .color(GEMINI_MUTED),
            );

            ui.add_space(14.0);

            // 中间：两颗圆角页签胶囊
            ui.add_enabled_ui(!is_busy, |ui| {
                if mode_pill(
                    ui,
                    &format!("装机列表 ({})", self.items.len()),
                    self.active_tab == ActiveTab::InstallList,
                )
                .clicked()
                {
                    self.active_tab = ActiveTab::InstallList;
                }
                ui.add_space(2.0);
                let extract_label = if self.desktop_scanned_once {
                    format!("桌面提取 ({})", self.desktop_items.len())
                } else {
                    "桌面提取".to_string()
                };
                if mode_pill(
                    ui,
                    &extract_label,
                    self.active_tab == ActiveTab::DesktopExtract,
                )
                .clicked()
                {
                    self.active_tab = ActiveTab::DesktopExtract;
                    if !self.desktop_scanned_once {
                        self.trigger_desktop_scan();
                    }
                }
            });

            // 右侧：常用快捷操作 + 缩放控制（窗口最小化/最大化/关闭统一使用 Windows 原生标题栏）
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if mini_chip(ui, "+").on_hover_text("放大界面").clicked() {
                    self.ui_zoom = (self.ui_zoom + 0.08).min(1.25);
                }
                if mini_chip(
                    ui,
                    &format!("{}%", (self.ui_zoom * 100.0).round() as i32),
                )
                .on_hover_text("点击重置 100% 缩放与默认尺寸")
                .clicked()
                {
                    self.ui_zoom = 1.0;
                    self.preferred_logical_size = [1100.0, 730.0];
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(
                            1100.0, 730.0,
                        )));
                }
                if mini_chip(ui, "-").on_hover_text("缩小界面").clicked() {
                    self.ui_zoom = (self.ui_zoom - 0.08).max(0.70);
                }

                ui.add_space(4.0);

                ui.add_enabled_ui(!is_busy, |ui| {
                    if self.active_tab == ActiveTab::InstallList && mini_chip(ui, "保存").clicked()
                    {
                        self.save_current_config();
                    }
                    if mini_chip(ui, "重扫").clicked() {
                        if self.active_tab == ActiveTab::InstallList {
                            self.rescan_packages();
                        } else {
                            self.trigger_desktop_scan();
                        }
                    }
                    if mini_chip(ui, "切换目录")
                        .on_hover_text(self.packages_dir.display().to_string())
                        .clicked()
                    {
                        if let Some(dir) = rfd::FileDialog::new()
                            .set_directory(&self.packages_dir)
                            .pick_folder()
                        {
                            self.packages_dir = dir;
                            self.rescan_packages();
                        }
                    }
                    if mini_chip(ui, "打开目录")
                        .on_hover_text(self.packages_dir.display().to_string())
                        .clicked()
                    {
                        let _ = std::fs::create_dir_all(&self.packages_dir);
                        let _ = Command::new(crate::model::win_system_exe("explorer.exe"))
                            .arg(&self.packages_dir)
                            .spawn();
                    }
                });
            });
        });
    }

    /// 顶部紧凑欢迎栏 + Gemini 超透悬浮大圆角胶囊 + 分类/筛选胶囊行
    fn render_hero_capsule(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        ui.horizontal(|ui| {
            let headline = if self.active_tab == ActiveTab::InstallList {
                "尽管吩咐，一键装好你的软件"
            } else {
                "扫描桌面，轻松收进软件包"
            };
            ui.label(RichText::new(headline).size(18.5).color(GEMINI_TEXT));

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(msg) = &self.toast_msg {
                    ui.label(RichText::new(msg).size(12.0).color(GEMINI_BLUE));
                } else {
                    ui.add(
                        egui::Label::new(
                            RichText::new(self.packages_dir.display().to_string())
                                .monospace()
                                .size(11.0)
                                .color(GEMINI_MUTED),
                        )
                        .truncate(),
                    );
                }
            });
        });

        ui.add_space(10.0);

        // Gemini 标志性大圆角悬浮玻璃胶囊
        egui::Frame::NONE
            .fill(GEMINI_CAPSULE)
            .corner_radius(CornerRadius::same(20))
            .stroke(Stroke::new(1.0_f32, GEMINI_BORDER))
            .inner_margin(Margin::symmetric(16, 11))
            .show(ui, |ui| {
                let search_ref = if self.active_tab == ActiveTab::InstallList {
                    &mut self.search_query
                } else {
                    &mut self.desktop_search
                };
                let hint = if self.active_tab == ActiveTab::InstallList {
                    "搜索软件包名称或文件名..."
                } else {
                    "搜索桌面安装包或快捷方式软件..."
                };
                ui.add(
                    egui::TextEdit::singleline(search_ref)
                        .hint_text(RichText::new(hint).color(GEMINI_HINT))
                        .text_color(GEMINI_TEXT)
                        .frame(false)
                        .font(egui::FontId::proportional(14.0))
                        .desired_width(ui.available_width()),
                );

                ui.add_space(9.0);

                ui.horizontal_wrapped(|ui| {
                    if self.active_tab == ActiveTab::InstallList {
                        let est_needed: u64 = self
                            .items
                            .iter()
                            .filter(|i| i.selected)
                            .map(|i| i.size_bytes.saturating_mul(2))
                            .sum();
                        let disk_low = self
                            .cached_disk_free
                            .map(|avail| est_needed > 0 && avail < est_needed)
                            .unwrap_or(false);
                        let dir_label = match self.cached_disk_free {
                            Some(avail) => format!(
                                "安装到: {} (剩余 {})",
                                self.install_dir,
                                crate::model::format_bytes_human(avail)
                            ),
                            None => format!("安装到: {}", self.install_dir),
                        };

                        ui.add_enabled_ui(!is_busy, |ui| {
                            let dir_btn = if disk_low {
                                ui.add(
                                    egui::Button::new(
                                        RichText::new(&dir_label)
                                            .size(12.0)
                                            .strong()
                                            .color(GEMINI_RED),
                                    )
                                    .fill(Color32::from_rgba_unmultiplied(120, 34, 34, 155))
                                    .stroke(Stroke::new(1.0_f32, GEMINI_RED))
                                    .corner_radius(CornerRadius::same(99)),
                                )
                                .on_hover_text(format!(
                                    "当前磁盘剩余空间可能不足（已选软件预计需约 {}），建议点此切换安装盘符！",
                                    crate::model::format_bytes_human(est_needed)
                                ))
                            } else {
                                capsule_chip(ui, &dir_label, false)
                                    .on_hover_text("点击切换默认安装位置")
                            };

                            if dir_btn.clicked() {
                                let start_dir = PathBuf::from(&self.install_dir);
                                let mut dlg = rfd::FileDialog::new();
                                if start_dir.exists() {
                                    dlg = dlg.set_directory(start_dir);
                                }
                                if let Some(dir) = dlg.pick_folder() {
                                    self.install_dir = dir.display().to_string();
                                    self.refresh_disk_free(true);
                                    self.trigger_packages_scan(false);
                                }
                            }

                            if capsule_chip(
                                ui,
                                if self.apply_install_dir {
                                    "自动路径 · 开"
                                } else {
                                    "自动路径 · 关"
                                },
                                self.apply_install_dir,
                            )
                            .clicked()
                            {
                                self.apply_install_dir = !self.apply_install_dir;
                            }

                            if capsule_chip(
                                ui,
                                if self.create_shortcut_for_zip {
                                    "ZIP快捷方式 · 开"
                                } else {
                                    "ZIP快捷方式 · 关"
                                },
                                self.create_shortcut_for_zip,
                            )
                            .clicked()
                            {
                                self.create_shortcut_for_zip = !self.create_shortcut_for_zip;
                            }

                            if capsule_chip(
                                ui,
                                &format!("并发解压: {}线程", self.zip_concurrency),
                                self.zip_concurrency > 1,
                            )
                            .on_hover_text(
                                "点击切换 ZIP 并发解压线程数（1~4；虚拟机建议 2，物理 NVMe 建议 3~4；EXE/MSI 自动独立串行防冲突）",
                            )
                            .clicked()
                            {
                                self.zip_concurrency = (self.zip_concurrency % 4) + 1;
                            }

                            let missing_ver_cnt = self
                                .items
                                .iter()
                                .filter(|i| i.filename_missing_version())
                                .count();
                            if missing_ver_cnt > 0
                                && capsule_chip(
                                    ui,
                                    &format!("补全版本号 ({})", missing_ver_cnt),
                                    true,
                                )
                                .clicked()
                            {
                                let (renamed, rename_logs) =
                                    rename_packages_with_versions(&self.items);
                                for l in rename_logs {
                                    self.push_log(l);
                                }
                                if renamed > 0 {
                                    self.rescan_packages();
                                    self.toast_msg =
                                        Some(format!("已补全 {} 个文件名版本号", renamed));
                                }
                            }
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(!is_busy, |ui| {
                                if mini_chip(ui, "全不选").clicked() {
                                    for i in &mut self.items {
                                        i.selected = false;
                                    }
                                }
                                if mini_chip(ui, "仅未装").clicked() {
                                    for i in &mut self.items {
                                        i.selected = !i.installed_locally;
                                    }
                                }
                                if mini_chip(ui, "全选").clicked() {
                                    for i in &mut self.items {
                                        i.selected = true;
                                    }
                                }
                            });
                        });
                    } else {
                        ui.add_enabled_ui(!is_busy && self.desktop_scan_rx.is_none(), |ui| {
                            let mut need_rescan = false;
                            if capsule_chip(ui, "桌面安装包", self.scan_include_installers)
                                .clicked()
                            {
                                self.scan_include_installers = !self.scan_include_installers;
                                need_rescan = true;
                            }
                            if capsule_chip(ui, "桌面软件(.lnk)", self.scan_include_shortcuts)
                                .clicked()
                            {
                                self.scan_include_shortcuts = !self.scan_include_shortcuts;
                                need_rescan = true;
                            }
                            if capsule_chip(ui, "含下载目录", self.scan_include_downloads)
                                .clicked()
                            {
                                self.scan_include_downloads = !self.scan_include_downloads;
                                need_rescan = true;
                            }
                            if need_rescan {
                                self.trigger_desktop_scan();
                            }
                        });

                        ui.add_enabled_ui(!is_busy, |ui| {
                            if capsule_chip(
                                ui,
                                if self.fast_pack_store {
                                    "极速打包 · 开"
                                } else {
                                    "省空间压缩"
                                },
                                self.fast_pack_store,
                            )
                            .on_hover_text("开启极速打包直接跑满 SSD 速度（比压缩快 5~10 倍）")
                            .clicked()
                            {
                                self.fast_pack_store = !self.fast_pack_store;
                            }

                            if capsule_chip(
                                ui,
                                if self.move_instead_of_copy {
                                    "原安装包: 移动"
                                } else {
                                    "原安装包: 复制"
                                },
                                self.move_instead_of_copy,
                            )
                            .clicked()
                            {
                                self.move_instead_of_copy = !self.move_instead_of_copy;
                            }

                            ui.label(RichText::new("分类:").size(12.0).color(GEMINI_MUTED));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.extract_category)
                                    .hint_text(RichText::new("留空放根目录").color(GEMINI_HINT))
                                    .text_color(GEMINI_TEXT)
                                    .background_color(GEMINI_INPUT_BG)
                                    .desired_width(88.0)
                                    .margin(Margin::symmetric(8, 3)),
                            );
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(!is_busy, |ui| {
                                if mini_chip(ui, "全不选").clicked() {
                                    for i in &mut self.desktop_items {
                                        i.selected = false;
                                    }
                                }
                                if mini_chip(ui, "全选原包").clicked() {
                                    for i in &mut self.desktop_items {
                                        if i.kind.is_direct_installer()
                                            && !matches!(i.status, ExtractStatus::AlreadyExists)
                                        {
                                            i.selected = true;
                                        }
                                    }
                                }
                            });
                        });
                    }
                });
            });

        // 胶囊下方简洁分类 / 筛选行
        ui.add_space(9.0);
        ui.horizontal_wrapped(|ui| {
            if self.active_tab == ActiveTab::InstallList {
                for cat in self.categories() {
                    let active = self.selected_category == cat;
                    if mode_pill(ui, &cat, active).clicked() {
                        self.selected_category = cat;
                    }
                }
            } else {
                for (flt, label) in [
                    (DesktopFilter::All, "全部"),
                    (DesktopFilter::InstallersOnly, "仅原安装包"),
                    (DesktopFilter::ShortcutsOnly, "仅桌面软件 (.lnk)"),
                ] {
                    if mode_pill(ui, label, self.desktop_filter == flt).clicked() {
                        self.desktop_filter = flt;
                    }
                }
            }
        });
    }

    fn render_install_list(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        if self.items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((
                        self.panda_avatar.id(),
                        Vec2::splat(64.0),
                    )));
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("当前软件包目录为空")
                            .size(16.0)
                            .color(GEMINI_TEXT),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(self.packages_dir.display().to_string())
                            .monospace()
                            .size(12.0)
                            .color(GEMINI_MUTED),
                    );
                });
            });
            return;
        }

        let query_lower = self.search_query.trim().to_lowercase();
        let active_cat = self.selected_category.clone();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for item in &mut self.items {
                    if active_cat != "全部" && item.category != active_cat {
                        continue;
                    }
                    if !query_lower.is_empty()
                        && !item.name.to_lowercase().contains(&query_lower)
                        && !item.rel_path.to_lowercase().contains(&query_lower)
                    {
                        continue;
                    }

                    let border = match item.status {
                        InstallStatus::Installing => GEMINI_BLUE,
                        InstallStatus::Failed(_) => GEMINI_RED,
                        _ if item.selected => Color32::from_rgb(92, 108, 168),
                        _ => GEMINI_BORDER,
                    };

                    egui::Frame::NONE
                        .fill(GEMINI_CARD)
                        .corner_radius(CornerRadius::same(16))
                        .stroke(Stroke::new(1.0_f32, border))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_enabled(
                                    !is_busy,
                                    egui::Checkbox::new(&mut item.selected, ""),
                                );

                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(&item.name)
                                                .size(14.0)
                                                .strong()
                                                .color(GEMINI_TEXT),
                                        )
                                        .on_hover_text(item.full_path.display().to_string());

                                        if let Some(ref ver) = item.version {
                                            tag_pill(ui, &format!("v{}", ver), GEMINI_BLUE);
                                        }
                                        tag_pill(ui, &item.category, GEMINI_MUTED);
                                        tag_pill(
                                            ui,
                                            item.kind.label(),
                                            if item.kind.is_auto_silent() {
                                                GEMINI_TEXT
                                            } else {
                                                GEMINI_AMBER
                                            },
                                        );
                                        if item.installed_locally {
                                            tag_pill(ui, "本机已有", GEMINI_GREEN);
                                        }
                                        ui.label(
                                            RichText::new(item.size_display())
                                                .monospace()
                                                .size(11.5)
                                                .color(GEMINI_MUTED),
                                        );
                                    });

                                    if let InstallStatus::Failed(ref err) = item.status {
                                        ui.add_space(3.0);
                                        ui.label(
                                            RichText::new(format!("失败原因: {}", err))
                                                .size(11.5)
                                                .strong()
                                                .color(GEMINI_RED),
                                        );
                                    }
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        match &item.status {
                                            InstallStatus::Pending => {
                                                status_pill(
                                                    ui,
                                                    "待安装",
                                                    GEMINI_CHIP,
                                                    GEMINI_MUTED,
                                                    GEMINI_BORDER,
                                                );
                                            }
                                            InstallStatus::Installing => {
                                                status_pill(
                                                    ui,
                                                    "安装中",
                                                    Color32::from_rgba_unmultiplied(
                                                        54, 72, 152, 165,
                                                    ),
                                                    GEMINI_TEXT,
                                                    GEMINI_BLUE,
                                                );
                                            }
                                            InstallStatus::Success => {
                                                status_pill(
                                                    ui,
                                                    "已完成",
                                                    Color32::from_rgba_unmultiplied(
                                                        26, 98, 58, 155,
                                                    ),
                                                    GEMINI_GREEN,
                                                    Color32::from_rgba_unmultiplied(
                                                        98, 212, 142, 175,
                                                    ),
                                                );
                                            }
                                            InstallStatus::Skipped => {
                                                status_pill(
                                                    ui,
                                                    "已跳过",
                                                    Color32::from_rgba_unmultiplied(
                                                        108, 78, 24, 150,
                                                    ),
                                                    GEMINI_AMBER,
                                                    Color32::from_rgba_unmultiplied(
                                                        218, 172, 68, 170,
                                                    ),
                                                );
                                            }
                                            InstallStatus::Failed(err) => {
                                                status_pill(
                                                    ui,
                                                    "失败",
                                                    Color32::from_rgba_unmultiplied(
                                                        128, 36, 36, 165,
                                                    ),
                                                    GEMINI_RED,
                                                    Color32::from_rgba_unmultiplied(
                                                        238, 108, 102, 185,
                                                    ),
                                                )
                                                .on_hover_text(err);
                                            }
                                        }

                                        ui.add_space(8.0);

                                        // 统一深靛圆角玻璃槽（安装中禁用时保持一致暗色质感，绝不再变白框）
                                        egui::Frame::NONE
                                            .fill(GEMINI_INPUT_BG)
                                            .corner_radius(CornerRadius::same(99))
                                            .stroke(Stroke::new(1.0_f32, GEMINI_BORDER))
                                            .inner_margin(Margin::symmetric(10, 3))
                                            .show(ui, |ui| {
                                                ui.add_enabled(
                                                    !is_busy,
                                                    egui::TextEdit::singleline(
                                                        &mut item.silent_args,
                                                    )
                                                    .frame(false)
                                                    .text_color(GEMINI_TEXT)
                                                    .hint_text(
                                                        RichText::new("静默参数（留空=手动）")
                                                            .color(GEMINI_HINT),
                                                    )
                                                    .font(egui::FontId::monospace(11.5))
                                                    .desired_width(136.0),
                                                );
                                            });
                                    },
                                );
                            });
                        });

                    ui.add_space(8.0);
                }
            });
    }

    fn render_desktop_extract_list(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        if self.desktop_scan_rx.is_some() {
            ui.centered_and_justified(|ui| {
                egui::Frame::NONE
                    .fill(GEMINI_CAPSULE)
                    .corner_radius(CornerRadius::same(22))
                    .stroke(Stroke::new(1.0_f32, GEMINI_BORDER))
                    .inner_margin(Margin::symmetric(36, 28))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add(egui::Image::new((
                                self.panda_avatar.id(),
                                Vec2::splat(64.0),
                            )));
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new("正在扫描桌面软件与安装包...")
                                    .size(15.0)
                                    .strong()
                                    .color(GEMINI_TEXT),
                            );
                            ui.add_space(12.0);
                            aurora_progress_bar(ui, 1.0, 260.0, "正在解析快捷方式与版本号...", true);
                        });
                    });
            });
            return;
        }

        if self.desktop_items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("桌面上没有发现可提取的安装包或快捷方式")
                        .size(14.0)
                        .color(GEMINI_MUTED),
                );
            });
            return;
        }

        let query_lower = self.desktop_search.trim().to_lowercase();
        let filter = self.desktop_filter;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for item in &mut self.desktop_items {
                    match filter {
                        DesktopFilter::All => {}
                        DesktopFilter::InstallersOnly if !item.kind.is_direct_installer() => {
                            continue
                        }
                        DesktopFilter::ShortcutsOnly if item.kind.is_direct_installer() => continue,
                        _ => {}
                    }
                    if !query_lower.is_empty()
                        && !item.name.to_lowercase().contains(&query_lower)
                        && !item
                            .source_path
                            .display()
                            .to_string()
                            .to_lowercase()
                            .contains(&query_lower)
                    {
                        continue;
                    }

                    let border = match item.status {
                        ExtractStatus::Extracting => GEMINI_BLUE,
                        ExtractStatus::Failed(_) => GEMINI_RED,
                        _ if item.selected => Color32::from_rgb(92, 108, 168),
                        _ => GEMINI_BORDER,
                    };

                    let hover_detail = match &item.kind {
                        DesktopSourceKind::ShortcutAppDir { app_dir, .. } => format!(
                            "启动程序: {}\n打包目录: {}\n提取为: {}",
                            item.source_path.display(),
                            app_dir.display(),
                            item.output_filename()
                        ),
                        _ => format!(
                            "源文件: {}\n提取为: {}",
                            item.source_path.display(),
                            item.output_filename()
                        ),
                    };

                    egui::Frame::NONE
                        .fill(GEMINI_CARD)
                        .corner_radius(CornerRadius::same(16))
                        .stroke(Stroke::new(1.0_f32, border))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_enabled(
                                    !is_busy,
                                    egui::Checkbox::new(&mut item.selected, ""),
                                );

                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(&item.name)
                                                .size(14.0)
                                                .strong()
                                                .color(GEMINI_TEXT),
                                        )
                                        .on_hover_text(&hover_detail);

                                        if let Some(ref ver) = item.version {
                                            tag_pill(ui, &format!("v{}", ver), GEMINI_BLUE);
                                        }
                                        tag_pill(ui, &item.source_location, GEMINI_MUTED);
                                        tag_pill(
                                            ui,
                                            &item.kind.badge_label(),
                                            if item.kind.is_direct_installer() {
                                                GEMINI_GREEN
                                            } else {
                                                GEMINI_TEXT
                                            },
                                        );
                                        ui.label(
                                            RichText::new(item.size_display())
                                                .monospace()
                                                .size(11.5)
                                                .color(GEMINI_MUTED),
                                        );
                                    });

                                    ui.add_space(2.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format!("-> {}", item.output_filename()))
                                                .monospace()
                                                .size(11.5)
                                                .color(GEMINI_MUTED),
                                        )
                                        .on_hover_text(&hover_detail);

                                        if let Some(warn) = &item.warning {
                                            ui.label(
                                                RichText::new(format!("· {}", warn))
                                                    .size(11.5)
                                                    .color(GEMINI_AMBER),
                                            );
                                        }
                                    });

                                    if let ExtractStatus::Failed(ref err) = item.status {
                                        ui.add_space(3.0);
                                        ui.label(
                                            RichText::new(format!("失败原因: {}", err))
                                                .size(11.5)
                                                .strong()
                                                .color(GEMINI_RED),
                                        );
                                    }
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| match &item.status {
                                        ExtractStatus::Pending => {
                                            status_pill(
                                                ui,
                                                "可提取",
                                                Color32::from_rgba_unmultiplied(36, 74, 140, 155),
                                                GEMINI_BLUE,
                                                Color32::from_rgba_unmultiplied(110, 162, 245, 175),
                                            );
                                        }
                                        ExtractStatus::AlreadyExists => {
                                            status_pill(
                                                ui,
                                                "已有",
                                                Color32::from_rgba_unmultiplied(118, 86, 28, 150),
                                                GEMINI_AMBER,
                                                Color32::from_rgba_unmultiplied(228, 180, 74, 170),
                                            );
                                        }
                                        ExtractStatus::Extracting => {
                                            status_pill(
                                                ui,
                                                "提取中",
                                                Color32::from_rgba_unmultiplied(64, 76, 168, 165),
                                                GEMINI_TEXT,
                                                GEMINI_BLUE,
                                            );
                                        }
                                        ExtractStatus::Done => {
                                            status_pill(
                                                ui,
                                                "已提取",
                                                Color32::from_rgba_unmultiplied(26, 98, 58, 155),
                                                GEMINI_GREEN,
                                                Color32::from_rgba_unmultiplied(98, 212, 142, 175),
                                            );
                                        }
                                        ExtractStatus::Skipped => {
                                            status_pill(
                                                ui,
                                                "已取消",
                                                GEMINI_CHIP,
                                                GEMINI_MUTED,
                                                GEMINI_BORDER,
                                            );
                                        }
                                        ExtractStatus::Failed(err) => {
                                            status_pill(
                                                ui,
                                                "失败",
                                                Color32::from_rgba_unmultiplied(128, 36, 36, 165),
                                                GEMINI_RED,
                                                Color32::from_rgba_unmultiplied(238, 108, 102, 185),
                                            )
                                            .on_hover_text(err);
                                        }
                                    },
                                );
                            });
                        });

                    ui.add_space(8.0);
                }
            });
    }

    fn render_install_bottom_bar(&mut self, ui: &mut egui::Ui) {
        let is_running = self.worker.is_some();
        let selected_count = self.items.iter().filter(|i| i.selected).count();

        ui.horizontal(|ui| {
            if !is_running {
                let enabled = selected_count > 0 && !self.is_busy();
                if gemini_primary_pill(
                    ui,
                    &format!("一键安装 ({})", selected_count),
                    enabled,
                )
                .clicked()
                {
                    self.start_install();
                }
            } else if let Some(handle) = &self.worker {
                if capsule_chip(ui, "跳过当前", true).clicked() {
                    handle.skip_gen.fetch_add(1, Ordering::SeqCst);
                }
                if danger_pill(ui, "停止队列").clicked() {
                    handle.stop_all.store(true, Ordering::SeqCst);
                }
            }

            ui.add_space(10.0);

            let progress = if self.total_to_install > 0 {
                self.completed_count as f32 / self.total_to_install as f32
            } else {
                0.0
            };
            let active_now = self
                .items
                .iter()
                .filter(|i| matches!(i.status, InstallStatus::Installing))
                .count();
            let text = if is_running && self.total_to_install > 0 {
                if active_now > 1 {
                    format!(
                        "并行 {} 项 · 已完成 {} / {}",
                        active_now, self.completed_count, self.total_to_install
                    )
                } else {
                    format!("已完成 {} / {}", self.completed_count, self.total_to_install)
                }
            } else if self.total_to_install > 0 {
                format!("已完成 {} / {}", self.completed_count, self.total_to_install)
            } else {
                format!("共 {} 项 · 已选 {} 项", self.items.len(), selected_count)
            };

            let bar_w = (ui.available_width() - 215.0).max(110.0);
            aurora_progress_bar(ui, progress, bar_w, &text, is_running);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let t = if self.show_logs { "收起日志" } else { "日志" };
                if mini_chip(ui, t).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if let Some(ref rp) = self.last_report_path {
                    if mini_chip(ui, "排查报告")
                        .on_hover_text(format!("打开独立排查报告: {}", rp.display()))
                        .clicked()
                    {
                        let _ = Command::new(crate::model::win_system_exe(r"System32\notepad.exe"))
                            .arg(rp)
                            .spawn();
                    }
                }
                if self.show_logs && mini_chip(ui, "清空").clicked() {
                    self.logs.clear();
                }
            });
        });
    }

    fn render_extract_bottom_bar(&mut self, ui: &mut egui::Ui) {
        let is_extracting = self.extract_worker.is_some();
        let selected_count = self.desktop_items.iter().filter(|i| i.selected).count();

        ui.horizontal(|ui| {
            if !is_extracting {
                let enabled = selected_count > 0 && !self.is_busy();
                if gemini_primary_pill(
                    ui,
                    &format!("提取到软件包 ({})", selected_count),
                    enabled,
                )
                .clicked()
                {
                    self.start_extract();
                }
            } else if let Some(handle) = &self.extract_worker {
                if danger_pill(ui, "停止提取").clicked() {
                    handle.stop_all.store(true, Ordering::SeqCst);
                }
            }

            ui.add_space(10.0);

            let progress = if self.total_to_extract > 0 {
                ((self.extracted_count as f32 + self.current_extract_frac)
                    / self.total_to_extract as f32)
                    .clamp(0.0, 1.0)
            } else {
                0.0
            };
            let text = if is_extracting && !self.current_extract_detail.is_empty() {
                format!(
                    "{}/{} · {} ({}%)",
                    (self.extracted_count + 1).min(self.total_to_extract),
                    self.total_to_extract,
                    self.current_extract_detail,
                    (progress * 100.0).round() as i32
                )
            } else if self.total_to_extract > 0 {
                format!("已提取 {} / {}", self.extracted_count, self.total_to_extract)
            } else {
                format!("桌面 {} 项 · 已选 {} 项", self.desktop_items.len(), selected_count)
            };

            let bar_w = (ui.available_width() - 125.0).max(110.0);
            aurora_progress_bar(ui, progress, bar_w, &text, is_extracting);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let t = if self.show_logs { "收起日志" } else { "日志" };
                if mini_chip(ui, t).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if self.show_logs && mini_chip(ui, "清空").clicked() {
                    self.logs.clear();
                }
            });
        });
    }

    fn render_completion_modal(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.completion_modal.clone() else {
            return;
        };

        let mut close_now = false;
        let mut goto_install = false;
        let mut open_dir = false;
        let mut open_report = false;

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("completion_modal_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(8, 9, 16, 175),
                );
                if resp.clicked() {
                    close_now = true;
                }
            });

        let has_failures = !modal.failed_details.is_empty();
        let modal_w = if has_failures { 520.0 } else { 400.0 };
        let modal_h = if has_failures { 370.0 } else { 235.0 };

        egui::Window::new("completion_modal_card")
            .order(egui::Order::Tooltip)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, modal_h))
            .frame(
                egui::Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(22, 25, 42, 248))
                    .corner_radius(CornerRadius::same(22))
                    .stroke(Stroke::new(
                        1.2_f32,
                        if has_failures {
                            Color32::from_rgba_unmultiplied(238, 118, 112, 185)
                        } else {
                            Color32::from_rgba_unmultiplied(142, 164, 240, 175)
                        },
                    ))
                    .inner_margin(Margin::symmetric(24, 20)),
            )
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((
                        self.panda_avatar.id(),
                        Vec2::splat(48.0),
                    )));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(&modal.title)
                            .size(18.0)
                            .strong()
                            .color(if has_failures { GEMINI_RED } else { GEMINI_TEXT }),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&modal.subtitle)
                                .monospace()
                                .size(11.5)
                                .color(GEMINI_MUTED),
                        )
                        .truncate(),
                    );
                    ui.add_space(12.0);

                    ui.horizontal(|ui| {
                        let row_w = 240.0;
                        let pad = ((ui.available_width() - row_w) * 0.5).max(0.0);
                        ui.add_space(pad);
                        status_pill(
                            ui,
                            &format!("成功 {}", modal.success),
                            Color32::from_rgba_unmultiplied(26, 98, 58, 160),
                            GEMINI_GREEN,
                            Color32::from_rgba_unmultiplied(98, 212, 142, 180),
                        );
                        status_pill(
                            ui,
                            &format!("失败 {}", modal.failed),
                            Color32::from_rgba_unmultiplied(128, 36, 36, 165),
                            GEMINI_RED,
                            Color32::from_rgba_unmultiplied(238, 108, 102, 185),
                        );
                        status_pill(
                            ui,
                            &format!("跳过 {}", modal.skipped),
                            Color32::from_rgba_unmultiplied(118, 86, 28, 155),
                            GEMINI_AMBER,
                            Color32::from_rgba_unmultiplied(228, 180, 74, 175),
                        );
                    });

                    if has_failures {
                        ui.add_space(12.0);
                        egui::Frame::NONE
                            .fill(GEMINI_INPUT_BG)
                            .corner_radius(CornerRadius::same(12))
                            .stroke(Stroke::new(
                                1.0_f32,
                                Color32::from_rgba_unmultiplied(225, 106, 100, 120),
                            ))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical()
                                    .max_height(115.0)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        ui.with_layout(
                                            egui::Layout::top_down(egui::Align::LEFT),
                                            |ui| {
                                                for (name, reason) in &modal.failed_details {
                                                    ui.label(
                                                        RichText::new(format!("• {}", name))
                                                            .size(12.0)
                                                            .strong()
                                                            .color(GEMINI_TEXT),
                                                    );
                                                    ui.label(
                                                        RichText::new(format!("  {}", reason))
                                                            .size(11.5)
                                                            .color(GEMINI_RED),
                                                    );
                                                    ui.add_space(4.0);
                                                }
                                            },
                                        );
                                    });
                            });
                    }

                    ui.add_space(14.0);

                    ui.horizontal(|ui| {
                        let btn_row_w = if modal.is_extract {
                            295.0
                        } else if modal.report_path.is_some() {
                            320.0
                        } else {
                            195.0
                        };
                        let pad = ((ui.available_width() - btn_row_w) * 0.5).max(0.0);
                        ui.add_space(pad);
                        if modal.is_extract
                            && gemini_primary_pill(ui, "去装机列表", true).clicked()
                        {
                            goto_install = true;
                            close_now = true;
                        }
                        if modal.report_path.is_some()
                            && gemini_primary_pill(ui, "查看排查报告", true).clicked()
                        {
                            open_report = true;
                        }
                        if capsule_chip(ui, "打开目录", false).clicked() {
                            open_dir = true;
                        }
                        if capsule_chip(ui, "知道了", false).clicked() {
                            close_now = true;
                        }
                    });
                });
            });

        if open_report {
            if let Some(ref rp) = modal.report_path {
                let _ = Command::new(crate::model::win_system_exe(r"System32\notepad.exe"))
                    .arg(rp)
                    .spawn();
            }
        }
        if open_dir {
            let target_dir = if modal.is_extract {
                self.packages_dir.clone()
            } else {
                PathBuf::from(self.install_dir.trim())
            };
            let _ = std::fs::create_dir_all(&target_dir);
            let _ = Command::new(crate::model::win_system_exe("explorer.exe"))
                .arg(&target_dir)
                .spawn();
        }
        if goto_install {
            self.active_tab = ActiveTab::InstallList;
        }
        if close_now {
            self.completion_modal = None;
        }
    }
}

fn capsule_chip(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let (bg, fg, border) = if active {
        (
            Color32::from_rgba_unmultiplied(64, 84, 148, 165),
            GEMINI_TEXT,
            Color32::from_rgba_unmultiplied(146, 184, 255, 175),
        )
    } else {
        (GEMINI_CHIP, GEMINI_TEXT, GEMINI_BORDER)
    };
    let btn = egui::Button::new(RichText::new(label).size(12.0).color(fg))
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(99));
    ui.add(btn)
}

fn mode_pill(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let (bg, fg, border) = if active {
        (
            Color32::from_rgba_unmultiplied(68, 88, 156, 175),
            GEMINI_TEXT,
            Color32::from_rgba_unmultiplied(150, 188, 255, 180),
        )
    } else {
        (Color32::TRANSPARENT, GEMINI_MUTED, Color32::TRANSPARENT)
    };
    let btn = egui::Button::new(RichText::new(label).size(12.5).strong().color(fg))
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(64.0, 27.0));
    ui.add(btn)
}

fn mini_chip(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(11.5).color(GEMINI_TEXT))
        .fill(GEMINI_CHIP)
        .stroke(Stroke::new(1.0_f32, GEMINI_BORDER))
        .corner_radius(CornerRadius::same(99));
    ui.add(btn)
}

fn gemini_primary_pill(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    let (bg, fg) = if enabled {
        (GEMINI_BLUE, GEMINI_BLUE_INK)
    } else {
        (GEMINI_CHIP, GEMINI_MUTED)
    };
    let btn = egui::Button::new(RichText::new(label).size(13.0).strong().color(fg))
        .fill(bg)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(148.0, 34.0));
    ui.add_enabled(enabled, btn)
}

fn danger_pill(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.5).strong().color(GEMINI_RED))
        .fill(GEMINI_CHIP)
        .stroke(Stroke::new(1.0_f32, GEMINI_RED))
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(92.0, 34.0));
    ui.add(btn)
}

/// 炫酷「双光束交叉向前」极光进度条
fn aurora_progress_bar(
    ui: &mut egui::Ui,
    progress: f32,
    width: f32,
    text: &str,
    active: bool,
) {
    let desired = Vec2::new(width.max(120.0), 26.0);
    let (rect, _resp) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter();
    let radius = CornerRadius::same(99);

    painter.rect_filled(rect, radius, GEMINI_SURFACE_DEEP);
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, GEMINI_BORDER),
        egui::StrokeKind::Inside,
    );

    let clamped = progress.clamp(0.0, 1.0);
    if clamped > 0.005 {
        let fill_w = (rect.width() * clamped).max(20.0).min(rect.width());
        let fill_rect = egui::Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        let clip = painter.with_clip_rect(fill_rect);

        let segs = 16;
        let sw = fill_rect.width() / segs as f32;
        for i in 0..segs {
            let u = (i as f32 + 0.5) / segs as f32;
            let x0 = fill_rect.min.x + i as f32 * sw;
            let x1 = if i + 1 == segs {
                fill_rect.max.x
            } else {
                x0 + sw + 0.5
            };
            let sr = egui::Rect::from_min_max(
                egui::pos2(x0, fill_rect.min.y),
                egui::pos2(x1, fill_rect.max.y),
            );
            let r = (92.0 + u * 64.0) as u8;
            let g = (112.0 + u * 78.0) as u8;
            let b = (232.0 + u * 23.0) as u8;
            clip.rect_filled(sr, CornerRadius::ZERO, Color32::from_rgb(r, g, b));
        }

        if active {
            ui.ctx().request_repaint_after(Duration::from_millis(25));
            let t = ui.ctx().input(|i| i.time) as f32;
            let span = fill_rect.width() + 120.0;
            let h = fill_rect.height();

            for k in 0..3 {
                let phase_a = ((t * 170.0 + k as f32 * (span / 3.0)) % span) - 60.0;
                let cx_a = fill_rect.min.x + phase_a;
                let tilt = h * 0.72;
                clip.line_segment(
                    [
                        egui::pos2(cx_a - tilt, fill_rect.min.y - 2.0),
                        egui::pos2(cx_a + tilt, fill_rect.max.y + 2.0),
                    ],
                    Stroke::new(
                        8.0_f32,
                        Color32::from_rgba_unmultiplied(210, 232, 255, 88),
                    ),
                );
                clip.line_segment(
                    [
                        egui::pos2(cx_a - tilt, fill_rect.min.y - 2.0),
                        egui::pos2(cx_a + tilt, fill_rect.max.y + 2.0),
                    ],
                    Stroke::new(
                        2.5_f32,
                        Color32::from_rgba_unmultiplied(255, 255, 255, 175),
                    ),
                );

                let phase_b = ((t * 235.0 + k as f32 * (span / 3.0) + 45.0) % span) - 60.0;
                let cx_b = fill_rect.min.x + phase_b;
                clip.line_segment(
                    [
                        egui::pos2(cx_b + tilt, fill_rect.min.y - 2.0),
                        egui::pos2(cx_b - tilt, fill_rect.max.y + 2.0),
                    ],
                    Stroke::new(
                        7.0_f32,
                        Color32::from_rgba_unmultiplied(186, 168, 255, 92),
                    ),
                );
                clip.line_segment(
                    [
                        egui::pos2(cx_b + tilt, fill_rect.min.y - 2.0),
                        egui::pos2(cx_b - tilt, fill_rect.max.y + 2.0),
                    ],
                    Stroke::new(
                        2.0_f32,
                        Color32::from_rgba_unmultiplied(240, 236, 255, 165),
                    ),
                );
            }

            let head_x = fill_rect.max.x;
            clip.circle_filled(
                egui::pos2(head_x - 3.0, fill_rect.center().y),
                h * 0.65,
                Color32::from_rgba_unmultiplied(230, 242, 255, 120),
            );
        }

        painter.rect_stroke(
            fill_rect,
            radius,
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(210, 224, 255, 120)),
            egui::StrokeKind::Inside,
        );
    }

    painter.text(
        rect.center() + Vec2::new(0.0, 1.0),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::monospace(11.5),
        Color32::from_rgba_unmultiplied(8, 10, 18, 170),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::monospace(11.5),
        Color32::from_rgb(245, 247, 255),
    );
}

fn tag_pill(ui: &mut egui::Ui, text: &str, fg: Color32) -> egui::Response {
    egui::Frame::NONE
        .fill(GEMINI_CHIP)
        .stroke(Stroke::new(1.0_f32, GEMINI_BORDER))
        .corner_radius(CornerRadius::same(99))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| ui.label(RichText::new(text).size(11.0).color(fg)))
        .response
}

fn status_pill(
    ui: &mut egui::Ui,
    text: &str,
    bg: Color32,
    fg: Color32,
    border: Color32,
) -> egui::Response {
    egui::Frame::NONE
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(99))
        .inner_margin(Margin::symmetric(10, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(fg))
        })
        .response
}

/// 在窗口内容外缘绘制柔和流动的 Gemini 极光流光边框（冰白 -> 淡蓝 -> 靛紫）
fn draw_flowing_border_glow(
    ctx: &egui::Context,
    painter: &egui::Painter,
    rect: egui::Rect,
    is_software_render: bool,
) {
    if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
        return;
    }
    let interval_ms = if is_software_render { 66 } else { 33 };
    ctx.request_repaint_after(Duration::from_millis(interval_ms));

    let t = (ctx.input(|i| i.time) as f32) * 0.22; // 柔和匀速绕行
    let inset = rect.shrink(1.0);
    let w = inset.width().max(1.0);
    let h = inset.height().max(1.0);
    let perim = 2.0 * (w + h);

    // 极细基础玻璃轮廓
    painter.rect_stroke(
        inset,
        CornerRadius::same(8),
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(134, 148, 212, 85)),
        egui::StrokeKind::Inside,
    );

    // 沿四条边切分 72 段，计算绕行双流光光斑（主光斑 + 对角副光斑）
    let total_segs = 72usize;
    let point_on_perim = |s_norm: f32| -> egui::Pos2 {
        let d = s_norm.rem_euclid(1.0) * perim;
        if d <= w {
            egui::pos2(inset.min.x + d, inset.min.y)
        } else if d <= w + h {
            egui::pos2(inset.max.x, inset.min.y + (d - w))
        } else if d <= 2.0 * w + h {
            egui::pos2(inset.max.x - (d - w - h), inset.max.y)
        } else {
            egui::pos2(inset.min.x, inset.max.y - (d - 2.0 * w - h).min(h))
        }
    };

    for i in 0..total_segs {
        let s0 = i as f32 / total_segs as f32;
        let s1 = (i + 1) as f32 / total_segs as f32;
        let sm = (s0 + s1) * 0.5;

        let p0 = point_on_perim(s0);
        let p1 = point_on_perim(s1);

        // 跳过跨角线段（转角由基础圆角边框自然衔接）
        if (p0.x - p1.x).abs() > 0.5 && (p0.y - p1.y).abs() > 0.5 {
            continue;
        }

        // 主流光（淡蓝冰白）+ 对角副流光（靛紫）
        let diff1 = (sm - t).rem_euclid(1.0);
        let dist1 = diff1.min(1.0 - diff1);
        let g1 = (1.0 - dist1 * 5.2).clamp(0.0, 1.0).powi(2);

        let t2 = (t + 0.5).fract();
        let diff2 = (sm - t2).rem_euclid(1.0);
        let dist2 = diff2.min(1.0 - diff2);
        let g2 = (1.0 - dist2 * 5.2).clamp(0.0, 1.0).powi(2);

        let strength = (g1 + g2 * 0.78).min(1.0);
        if strength < 0.03 {
            continue;
        }

        // 淡蓝冰白 (#a8c7fa) 与 极光靛紫 (#9b87f5) 平滑混合
        let r = (168.0 * g1 + 158.0 * g2 * 0.85).min(235.0);
        let g = (206.0 * g1 + 138.0 * g2 * 0.85).min(240.0);
        let b = (255.0 * (g1 + g2)).min(255.0);
        let alpha = (strength * 210.0) as u8;

        let col = Color32::from_rgba_unmultiplied(r as u8, g as u8, b as u8, alpha);
        painter.line_segment([p0, p1], Stroke::new(1.8_f32, col));
    }
}

fn setup_chinese_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "win_cn".to_owned(),
                egui::FontData::from_owned(bytes).into(),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "win_cn".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .insert(0, "win_cn".to_owned());
            break;
        }
    }

    ctx.set_fonts(fonts);
}

fn configure_gemini_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.window_fill = GEMINI_CAPSULE;
    visuals.extreme_bg_color = GEMINI_INPUT_BG;
    visuals.faint_bg_color = GEMINI_CHIP;
    visuals.override_text_color = Some(GEMINI_TEXT);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(92, 128, 210, 140);
    visuals.selection.stroke = Stroke::new(1.0_f32, GEMINI_BLUE);

    // 关键：weak_bg_fill 决定了 egui 禁用控件时的淡出目标色，必须设为深靛色防止变灰发白
    visuals.widgets.noninteractive.bg_fill = GEMINI_CAPSULE;
    visuals.widgets.noninteractive.weak_bg_fill = Color32::from_rgb(20, 23, 40);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, GEMINI_TEXT);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, GEMINI_BORDER);

    visuals.widgets.inactive.bg_fill = GEMINI_INPUT_BG;
    visuals.widgets.inactive.weak_bg_fill = GEMINI_CHIP;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, GEMINI_MUTED);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, GEMINI_BORDER);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(10);

    visuals.widgets.hovered.bg_fill = Color32::from_rgba_unmultiplied(58, 66, 108, 195);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgba_unmultiplied(58, 66, 108, 195);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, GEMINI_TEXT);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, GEMINI_BLUE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(10);

    visuals.widgets.active.bg_fill = Color32::from_rgba_unmultiplied(74, 86, 140, 220);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgba_unmultiplied(74, 86, 140, 220);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, GEMINI_TEXT);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, GEMINI_BLUE);
    visuals.widgets.active.corner_radius = CornerRadius::same(10);

    visuals.window_corner_radius = CornerRadius::same(16);
    visuals.text_cursor.stroke = Stroke::new(1.5_f32, GEMINI_BLUE);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(11.0, 5.0);

    // 关键修复：Windows 10 默认是浅色系统主题，必须同时锁定 Theme::Dark 并覆写 Light/Dark 两套样式，
    // 彻底杜绝系统浅色模式把 TextEdit 刷成刺眼纯白框！
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style);
}
