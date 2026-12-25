use crate::desktop::{
    scan_desktop_candidates, start_extract_queue, DesktopCandidate, DesktopSourceKind,
    ExtractEvent, ExtractHandle, ExtractStatus,
};
use crate::icon::{load_gemini_nebula_texture, load_panda_avatar_texture};
use crate::model::{AppItem, InstallStatus, WindowState};
use crate::runner::{start_install_queue, InstallHandle, WorkerEvent};
use crate::scanner::{
    config_path_for_packages_dir, load_saved_config, rename_packages_with_versions,
    resolve_default_packages_dir, save_config, scan_packages_dir,
};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::thread;

// Gemini 极光 + 超透玻璃融背景色板（premultiplied alpha，轻雾感不突兀）
const GEMINI_SIDEBAR: Color32 = Color32::from_rgba_premultiplied(16, 17, 20, 118); // 46% 轻烟熏侧栏
const GEMINI_CAPSULE: Color32 = Color32::from_rgba_premultiplied(24, 26, 34, 62); // 24% 轻透玻璃胶囊
const GEMINI_CARD: Color32 = Color32::from_rgba_premultiplied(20, 22, 30, 38); // 15% 极透融背景卡片
const GEMINI_BOTTOM: Color32 = Color32::from_rgba_premultiplied(16, 17, 24, 76); // 30% 轻透底栏
const GEMINI_SURFACE_DEEP: Color32 = Color32::from_rgba_premultiplied(14, 15, 22, 56); // 22% 轻透输入框/槽
const GEMINI_CHIP: Color32 = Color32::from_rgba_premultiplied(36, 38, 50, 58); // 23% 轻透胶囊标签
const GEMINI_BORDER: Color32 = Color32::from_rgba_premultiplied(44, 46, 56, 48); // 极细柔和玻璃亮边
const GEMINI_DIVIDER: Color32 = Color32::from_rgba_premultiplied(38, 40, 48, 42);
const GEMINI_TEXT: Color32 = Color32::from_rgb(227, 227, 227); // #e3e3e3 主白字
const GEMINI_MUTED: Color32 = Color32::from_rgb(154, 160, 166); // #9aa0a6 次级灰字
const GEMINI_BLUE: Color32 = Color32::from_rgb(168, 199, 250); // #a8c7fa Gemini 淡蓝主强调
const GEMINI_BLUE_INK: Color32 = Color32::from_rgb(11, 16, 28); // 淡蓝按钮深墨字
const GEMINI_INDIGO: Color32 = Color32::from_rgb(118, 134, 245); // 极光靛蓝进度条
const GEMINI_GREEN: Color32 = Color32::from_rgb(129, 201, 149); // 柔和成功绿
const GEMINI_AMBER: Color32 = Color32::from_rgb(253, 214, 99); // 柔和提示黄
const GEMINI_RED: Color32 = Color32::from_rgb(242, 139, 130); // 柔和错误红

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

pub struct InstallerApp {
    active_tab: ActiveTab,
    panda_avatar: egui::TextureHandle,
    nebula_bg: egui::TextureHandle,

    // 装机列表状态
    packages_dir: PathBuf,
    install_dir: String,
    apply_install_dir: bool,
    create_shortcut_for_zip: bool,
    items: Vec<AppItem>,
    pkg_scan_rx: Option<Receiver<Vec<AppItem>>>,
    search_query: String,
    selected_category: String,
    worker: Option<InstallHandle>,
    total_to_install: usize,
    completed_count: usize,

    // 桌面扫描提取状态
    desktop_items: Vec<DesktopCandidate>,
    desktop_scanned_once: bool,
    desktop_scan_rx: Option<Receiver<Vec<DesktopCandidate>>>,
    scan_include_installers: bool,
    scan_include_shortcuts: bool,
    scan_include_downloads: bool,
    desktop_filter: DesktopFilter,
    desktop_search: String,
    extract_category: String,
    move_instead_of_copy: bool,
    extract_worker: Option<ExtractHandle>,
    total_to_extract: usize,
    extracted_count: usize,
    current_extract_frac: f32,
    current_extract_detail: String,

    // 共用状态
    window_title: String,
    window_state_path: PathBuf,
    titlebar_applied: bool,
    pending_restore_pos: Option<(i32, i32)>,
    last_phys_pos: Option<(i32, i32)>,
    last_logical_size: Option<[f32; 2]>,
    ui_zoom: f32,
    logs: Vec<String>,
    toast_msg: Option<String>,
    show_logs: bool,
}

impl InstallerApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        window_title: String,
        window_state_path: PathBuf,
        initial_zoom: f32,
        pending_restore_pos: Option<(i32, i32)>,
    ) -> Self {
        setup_chinese_fonts(&cc.egui_ctx);
        configure_gemini_style(&cc.egui_ctx);

        let packages_dir = resolve_default_packages_dir();
        let cfg_path = config_path_for_packages_dir(&packages_dir);
        let saved = load_saved_config(&cfg_path);
        let panda_avatar = load_panda_avatar_texture(&cc.egui_ctx);
        let nebula_bg = load_gemini_nebula_texture(&cc.egui_ctx);

        let mut app = Self {
            active_tab: ActiveTab::InstallList,
            panda_avatar,
            nebula_bg,
            packages_dir,
            install_dir: saved.install_dir,
            apply_install_dir: saved.apply_install_dir,
            create_shortcut_for_zip: saved.create_desktop_shortcut_for_zip,
            items: Vec::new(),
            pkg_scan_rx: None,
            search_query: String::new(),
            selected_category: "全部".to_string(),
            worker: None,
            total_to_install: 0,
            completed_count: 0,

            desktop_items: Vec::new(),
            desktop_scanned_once: false,
            desktop_scan_rx: None,
            scan_include_installers: true,
            scan_include_shortcuts: true,
            scan_include_downloads: false,
            desktop_filter: DesktopFilter::All,
            desktop_search: String::new(),
            extract_category: "桌面提取".to_string(),
            move_instead_of_copy: false,
            extract_worker: None,
            total_to_extract: 0,
            extracted_count: 0,
            current_extract_frac: 0.0,
            current_extract_detail: String::new(),

            logs: Vec::new(),
            toast_msg: None,
            show_logs: false,
            window_title,
            window_state_path,
            titlebar_applied: false,
            pending_restore_pos,
            last_phys_pos: None,
            last_logical_size: None,
            ui_zoom: initial_zoom,
        };
        // 异步启动首次扫描：主线程零阻塞，窗口瞬间弹出
        app.trigger_packages_scan(false);
        app
    }

    fn is_busy(&self) -> bool {
        self.worker.is_some() || self.extract_worker.is_some()
    }

    fn rescan_packages(&mut self) {
        self.trigger_packages_scan(true);
    }

    fn trigger_packages_scan(&mut self, show_toast: bool) {
        if self.pkg_scan_rx.is_some() {
            return;
        }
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
            let _ = tx.send(list);
        });
    }

    fn trigger_desktop_scan(&mut self) {
        if self.desktop_scan_rx.is_some() {
            return;
        }
        self.desktop_scanned_once = true;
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
            let _ = tx.send(list);
        });
    }

    fn save_current_config(&mut self) {
        let cfg_path = config_path_for_packages_dir(&self.packages_dir);
        match save_config(
            &cfg_path,
            &self.install_dir,
            self.apply_install_dir,
            self.create_shortcut_for_zip,
            &self.items,
        ) {
            Ok(()) => {
                self.toast_msg = Some("配置已保存".to_string());
                self.logs
                    .push(format!("已保存配置到: {}", cfg_path.display()));
            }
            Err(e) => {
                self.toast_msg = Some(e.clone());
                self.logs.push(e);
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
        self.toast_msg = Some("正在逐个静默安装...".to_string());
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
        );
        self.extract_worker = Some(handle);
    }

    fn poll_background_tasks(&mut self) {
        if let Some(rx) = &self.pkg_scan_rx {
            if let Ok(list) = rx.try_recv() {
                let cnt = list.len();
                self.items = list;
                self.selected_category = "全部".to_string();
                self.pkg_scan_rx = None;
                self.logs.push(format!(
                    "已加载目录: {}（共发现 {} 个安装包）",
                    self.packages_dir.display(),
                    cnt
                ));
                if self.toast_msg.as_deref() == Some("正在扫描软件包...") {
                    self.toast_msg = Some(format!("已扫描到 {} 个软件包", cnt));
                }
            }
        }

        if let Some(rx) = &self.desktop_scan_rx {
            if let Ok(list) = rx.try_recv() {
                let count = list.len();
                let inst_cnt = list.iter().filter(|i| i.kind.is_direct_installer()).count();
                let lnk_cnt = count.saturating_sub(inst_cnt);
                self.desktop_items = list;
                self.desktop_scan_rx = None;
                self.toast_msg = Some(format!("发现 {} 原安装包 · {} 桌面软件", inst_cnt, lnk_cnt));
                self.logs.push(format!(
                    "桌面扫描完成：发现 {} 个原安装包，{} 个快捷方式软件",
                    inst_cnt, lnk_cnt
                ));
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
                    WorkerEvent::Log(line) => self.logs.push(line),
                    WorkerEvent::Finished {
                        success,
                        failed,
                        skipped,
                    } => {
                        self.toast_msg = Some(format!(
                            "安装完成：成功 {} · 失败 {} · 跳过 {}",
                            success, failed, skipped
                        ));
                        install_finished = true;
                    }
                }
            }
        }
        if install_finished {
            self.worker = None;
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
                    ExtractEvent::Log(line) => self.logs.push(line),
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
                        extract_finished = true;
                    }
                }
            }
        }
        if extract_finished {
            self.extract_worker = None;
            self.trigger_packages_scan(false);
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
        egui::Rgba::TRANSPARENT.to_array()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        #[cfg(target_os = "windows")]
        let phys =
            crate::model::win_pos::get_physical_pos(&self.window_title).or(self.last_phys_pos);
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

        // 首帧开启 Windows 11 暗色原生 Acrylic 毛玻璃
        if !self.titlebar_applied {
            #[cfg(target_os = "windows")]
            {
                if crate::model::win_pos::apply_gemini_frosted_glass(&self.window_title) {
                    self.titlebar_applied = true;
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                self.titlebar_applied = true;
            }
        }

        // 启动首帧通过 Win32 物理坐标一次性恢复上次关闭前的显示器位置
        if let Some((px, py)) = self.pending_restore_pos.take() {
            #[cfg(target_os = "windows")]
            {
                let _ = crate::model::win_pos::restore_physical_pos(&self.window_title, px, py);
            }
        }

        #[cfg(target_os = "windows")]
        if let Some(pos) = crate::model::win_pos::get_physical_pos(&self.window_title) {
            self.last_phys_pos = Some(pos);
        }
        ctx.input(|i| {
            let vp = i.viewport();
            if !vp.minimized.unwrap_or(false) {
                if let Some(inner) = vp.inner_rect {
                    let w = inner.width() * self.ui_zoom;
                    let h = inner.height() * self.ui_zoom;
                    if w >= 400.0 && h >= 300.0 {
                        self.last_logical_size = Some([w, h]);
                    }
                }
            }
        });

        self.poll_background_tasks();
        if self.is_busy() || self.desktop_scan_rx.is_some() || self.pkg_scan_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
        }

        let is_busy = self.is_busy();

        // 1. 左侧 Gemini 哑光深灰导航栏 (#1e1f20)
        egui::SidePanel::left("gemini_sidebar")
            .exact_width(210.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(GEMINI_SIDEBAR)
                    .inner_margin(Margin::symmetric(12, 14))
                    .stroke(Stroke::new(1.0_f32, GEMINI_DIVIDER)),
            )
            .show(ctx, |ui| {
                self.render_sidebar(ui, is_busy);
            });

        // 2. 右侧主工作区（透明底 + 半透深靛紫极光叠加在 Windows 原生毛玻璃之上）
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::TRANSPARENT))
            .show(ctx, |ui| {
                let full_rect = ui.max_rect();
                egui::Image::new((self.nebula_bg.id(), full_rect.size())).paint_at(ui, full_rect);

                // 底部磨砂状态与一键操作栏
                egui::TopBottomPanel::bottom("gemini_bottom")
                    .frame(
                        egui::Frame::NONE
                            .fill(GEMINI_BOTTOM)
                            .inner_margin(Margin::symmetric(24, 12))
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

                // 主内容区（带舒适左右留白）
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(26, 18))
                    .show(ui, |ui| {
                        self.render_hero_capsule(ui, is_busy);
                        ui.add_space(14.0);

                        if self.active_tab == ActiveTab::InstallList {
                            self.render_install_list(ui, is_busy);
                        } else {
                            self.render_desktop_extract_list(ui, is_busy);
                        }
                    });
            });
    }
}

impl InstallerApp {
    fn render_sidebar(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        // 顶部品牌区：熊猫图标 + 熊猫装机盒
        ui.horizontal(|ui| {
            ui.add(egui::Image::new((
                self.panda_avatar.id(),
                Vec2::splat(26.0),
            )));
            ui.add_space(6.0);
            ui.label(
                RichText::new("熊猫装机盒")
                    .size(15.5)
                    .strong()
                    .color(GEMINI_TEXT),
            );
        });

        ui.add_space(16.0);

        // 主导航项（仿 Gemini 左侧圆角条目）
        ui.add_enabled_ui(!is_busy, |ui| {
            if sidebar_nav_item(
                ui,
                &format!("装机列表   {}", self.items.len()),
                self.active_tab == ActiveTab::InstallList,
            )
            .clicked()
            {
                self.active_tab = ActiveTab::InstallList;
            }
            ui.add_space(2.0);
            let extract_label = if self.desktop_scanned_once {
                format!("桌面提取   {}", self.desktop_items.len())
            } else {
                "桌面提取".to_string()
            };
            if sidebar_nav_item(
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

            ui.add_space(6.0);

            if sidebar_nav_item(ui, "打开软件包目录", false).clicked() {
                let _ = std::fs::create_dir_all(&self.packages_dir);
                let _ = Command::new("explorer").arg(&self.packages_dir).spawn();
            }
            if sidebar_nav_item(ui, "切换软件包目录", false).clicked() {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_directory(&self.packages_dir)
                    .pick_folder()
                {
                    self.packages_dir = dir;
                    self.rescan_packages();
                }
            }
            if sidebar_nav_item(ui, "重新扫描", false).clicked() {
                if self.active_tab == ActiveTab::InstallList {
                    self.rescan_packages();
                } else {
                    self.trigger_desktop_scan();
                }
            }
            if sidebar_nav_item(ui, "保存配置", false).clicked() {
                self.save_current_config();
            }
        });

        ui.add_space(14.0);
        ui.separator();
        ui.add_space(8.0);

        // 分类区（仿 Gemini 左侧「全部」会话列表）
        ui.label(
            RichText::new(if self.active_tab == ActiveTab::InstallList {
                "分类"
            } else {
                "筛选"
            })
            .size(11.5)
            .color(GEMINI_MUTED),
        );
        ui.add_space(6.0);

        let footer_reserve = 56.0;
        let list_h = (ui.available_height() - footer_reserve).max(60.0);
        egui::ScrollArea::vertical()
            .max_height(list_h)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.active_tab == ActiveTab::InstallList {
                    for cat in self.categories() {
                        let active = self.selected_category == cat;
                        if sidebar_cat_item(ui, &cat, active).clicked() {
                            self.selected_category = cat;
                        }
                    }
                } else {
                    for (flt, label) in [
                        (DesktopFilter::All, "全部桌面项目"),
                        (DesktopFilter::InstallersOnly, "仅原安装包"),
                        (DesktopFilter::ShortcutsOnly, "仅桌面软件 (.lnk)"),
                    ] {
                        if sidebar_cat_item(ui, label, self.desktop_filter == flt).clicked() {
                            self.desktop_filter = flt;
                        }
                    }
                }
            });

        // 底部账号/版本与缩放条（仿 Gemini 左下角）
        ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::Image::new((
                    self.panda_avatar.id(),
                    Vec2::splat(26.0),
                )));
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                            .size(12.5)
                            .strong()
                            .color(GEMINI_TEXT),
                    );
                    ui.label(RichText::new("离线装机").size(10.5).color(GEMINI_MUTED));
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if mini_chip(ui, "+").on_hover_text("放大界面").clicked() {
                        self.ui_zoom = (self.ui_zoom + 0.08).min(1.25);
                    }
                    if mini_chip(
                        ui,
                        &format!("{}%", (self.ui_zoom * 100.0).round() as i32),
                    )
                    .on_hover_text("重置默认缩放")
                    .clicked()
                    {
                        self.ui_zoom = 0.92;
                    }
                    if mini_chip(ui, "-").on_hover_text("缩小界面").clicked() {
                        self.ui_zoom = (self.ui_zoom - 0.08).max(0.70);
                    }
                });
            });
        });
    }

    /// 右侧顶部：Gemini 标志性的居中欢迎标题 + 大圆角深灰命令胶囊
    fn render_hero_capsule(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        ui.vertical_centered(|ui| {
            let headline = if self.active_tab == ActiveTab::InstallList {
                "尽管吩咐，一键装好你的软件"
            } else {
                "扫描桌面，轻松收进软件包"
            };
            ui.label(RichText::new(headline).size(22.0).color(GEMINI_TEXT));
        });

        ui.add_space(14.0);

        // Gemini 标志性大圆角悬浮胶囊条 (#1e1f20)
        egui::Frame::NONE
            .fill(GEMINI_CAPSULE)
            .corner_radius(CornerRadius::same(22))
            .stroke(Stroke::new(1.0_f32, GEMINI_BORDER))
            .inner_margin(Margin::symmetric(18, 12))
            .show(ui, |ui| {
                // 胶囊第一行：干净的无框搜索输入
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
                        .hint_text(hint)
                        .frame(false)
                        .font(egui::FontId::proportional(14.0))
                        .desired_width(ui.available_width()),
                );

                ui.add_space(10.0);

                // 胶囊第二行：仿 Gemini 的 [文件夹 v] [共享屏幕] 胶囊选项条
                ui.horizontal_wrapped(|ui| {
                    if self.active_tab == ActiveTab::InstallList {
                        ui.add_enabled_ui(!is_busy, |ui| {
                            if capsule_chip(
                                ui,
                                &format!("安装到: {}", self.install_dir),
                                false,
                            )
                            .on_hover_text("点击切换默认安装位置")
                            .clicked()
                            {
                                let start_dir = PathBuf::from(&self.install_dir);
                                let mut dlg = rfd::FileDialog::new();
                                if start_dir.exists() {
                                    dlg = dlg.set_directory(start_dir);
                                }
                                if let Some(dir) = dlg.pick_folder() {
                                    self.install_dir = dir.display().to_string();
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
                                self.logs.extend(rename_logs);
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
                                    .hint_text("留空放根目录")
                                    .desired_width(78.0)
                                    .margin(Margin::symmetric(6, 2)),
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

        // 胶囊下方居中模式切换（复刻 Gemini 的「对话 / 任务」两颗轻胶囊）
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let avail = ui.available_width();
            let center_w = 180.0;
            if avail > center_w {
                ui.add_space((avail - center_w) * 0.5);
            }
            ui.add_enabled_ui(!is_busy, |ui| {
                if mode_pill(ui, "装机", self.active_tab == ActiveTab::InstallList).clicked() {
                    self.active_tab = ActiveTab::InstallList;
                }
                ui.add_space(6.0);
                if mode_pill(ui, "提取", self.active_tab == ActiveTab::DesktopExtract).clicked() {
                    self.active_tab = ActiveTab::DesktopExtract;
                    if !self.desktop_scanned_once {
                        self.trigger_desktop_scan();
                    }
                }
            });

            if let Some(msg) = &self.toast_msg {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(msg).size(12.0).color(GEMINI_BLUE));
                });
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
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        match &item.status {
                                            InstallStatus::Pending => {
                                                tag_pill(ui, "待安装", GEMINI_MUTED);
                                            }
                                            InstallStatus::Installing => {
                                                tag_pill(ui, "安装中", GEMINI_BLUE);
                                            }
                                            InstallStatus::Success => {
                                                tag_pill(ui, "已完成", GEMINI_GREEN);
                                            }
                                            InstallStatus::Skipped => {
                                                tag_pill(ui, "已跳过", GEMINI_AMBER);
                                            }
                                            InstallStatus::Failed(err) => {
                                                tag_pill(ui, "失败", GEMINI_RED)
                                                    .on_hover_text(err);
                                            }
                                        }

                                        ui.add_space(8.0);

                                        ui.add_enabled(
                                            !is_busy,
                                            egui::TextEdit::singleline(&mut item.silent_args)
                                                .hint_text("静默参数（留空=手动）")
                                                .font(egui::FontId::monospace(11.5))
                                                .desired_width(142.0)
                                                .margin(Margin::symmetric(8, 3)),
                                        );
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
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((
                        self.panda_avatar.id(),
                        Vec2::splat(64.0),
                    )));
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("正在扫描桌面软件与安装包...")
                            .size(14.5)
                            .color(GEMINI_TEXT),
                    );
                    ui.add_space(10.0);
                    ui.add(
                        egui::ProgressBar::new(0.6)
                            .desired_width(220.0)
                            .fill(GEMINI_INDIGO)
                            .corner_radius(CornerRadius::same(99))
                            .animate(true),
                    );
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
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| match &item.status {
                                        ExtractStatus::Pending => {
                                            tag_pill(ui, "可提取", GEMINI_MUTED);
                                        }
                                        ExtractStatus::AlreadyExists => {
                                            tag_pill(ui, "已有", GEMINI_BLUE);
                                        }
                                        ExtractStatus::Extracting => {
                                            tag_pill(ui, "提取中", GEMINI_BLUE);
                                        }
                                        ExtractStatus::Done => {
                                            tag_pill(ui, "已提取", GEMINI_GREEN);
                                        }
                                        ExtractStatus::Skipped => {
                                            tag_pill(ui, "已取消", GEMINI_AMBER);
                                        }
                                        ExtractStatus::Failed(err) => {
                                            tag_pill(ui, "失败", GEMINI_RED).on_hover_text(err);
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
                    handle.skip_current.store(true, Ordering::SeqCst);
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
            let text = if self.total_to_install > 0 {
                format!("已完成 {} / {}", self.completed_count, self.total_to_install)
            } else {
                format!("共 {} 项 · 已选 {} 项", self.items.len(), selected_count)
            };

            let bar_w = (ui.available_width() - 125.0).max(110.0);
            ui.add(
                egui::ProgressBar::new(progress)
                    .desired_width(bar_w)
                    .fill(GEMINI_INDIGO)
                    .corner_radius(CornerRadius::same(99))
                    .text(RichText::new(text).size(11.5).color(GEMINI_TEXT))
                    .animate(is_running),
            );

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
                    self.extracted_count + 1,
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
            ui.add(
                egui::ProgressBar::new(progress)
                    .desired_width(bar_w)
                    .fill(GEMINI_INDIGO)
                    .corner_radius(CornerRadius::same(99))
                    .text(RichText::new(text).size(11.5).color(GEMINI_TEXT))
                    .animate(is_extracting),
            );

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
}

fn sidebar_nav_item(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let bg = if active {
        GEMINI_SURFACE_DEEP
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active { GEMINI_TEXT } else { GEMINI_MUTED };
    let btn = egui::Button::new(RichText::new(label).size(13.0).color(fg))
        .fill(bg)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(ui.available_width(), 32.0));
    ui.add(btn)
}

fn sidebar_cat_item(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let bg = if active {
        GEMINI_CHIP
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active { GEMINI_TEXT } else { GEMINI_MUTED };
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(fg))
        .fill(bg)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(10))
        .min_size(Vec2::new(ui.available_width(), 28.0));
    ui.add(btn)
}

fn capsule_chip(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let (bg, fg, border) = if active {
        (
            Color32::from_rgba_premultiplied(46, 56, 86, 92),
            GEMINI_BLUE,
            Color32::from_rgba_premultiplied(80, 96, 138, 96),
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
    let (bg, fg) = if active {
        (GEMINI_CHIP, GEMINI_TEXT)
    } else {
        (Color32::TRANSPARENT, GEMINI_MUTED)
    };
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(fg))
        .fill(bg)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(72.0, 28.0));
    ui.add(btn)
}

fn mini_chip(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(11.5).color(GEMINI_MUTED))
        .fill(GEMINI_CHIP)
        .stroke(Stroke::NONE)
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

fn tag_pill(ui: &mut egui::Ui, text: &str, fg: Color32) -> egui::Response {
    egui::Frame::NONE
        .fill(GEMINI_CHIP)
        .stroke(Stroke::new(1.0_f32, GEMINI_BORDER))
        .corner_radius(CornerRadius::same(99))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| ui.label(RichText::new(text).size(11.0).color(fg)))
        .response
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
    visuals.extreme_bg_color = GEMINI_SURFACE_DEEP;
    visuals.faint_bg_color = GEMINI_CHIP;
    visuals.override_text_color = Some(GEMINI_TEXT);
    visuals.selection.bg_fill = Color32::from_rgba_premultiplied(84, 100, 125, 110);
    visuals.selection.stroke = Stroke::new(1.0_f32, GEMINI_BLUE);

    visuals.widgets.noninteractive.bg_fill = GEMINI_CAPSULE;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, GEMINI_TEXT);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, GEMINI_BORDER);

    visuals.widgets.inactive.bg_fill = GEMINI_SURFACE_DEEP;
    visuals.widgets.inactive.weak_bg_fill = GEMINI_SURFACE_DEEP;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, GEMINI_MUTED);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, GEMINI_BORDER);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(10);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(52, 54, 58);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, GEMINI_TEXT);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, GEMINI_BLUE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(10);

    visuals.widgets.active.bg_fill = Color32::from_rgb(62, 65, 72);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, GEMINI_TEXT);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, GEMINI_BLUE);
    visuals.widgets.active.corner_radius = CornerRadius::same(10);

    visuals.window_corner_radius = CornerRadius::same(16);
    visuals.text_cursor.stroke = Stroke::new(1.5_f32, GEMINI_BLUE);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(11.0, 5.0);
    ctx.set_style(style);
}
