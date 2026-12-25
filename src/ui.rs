use crate::desktop::{
    scan_desktop_candidates, start_extract_queue, DesktopCandidate, DesktopSourceKind,
    ExtractEvent, ExtractHandle, ExtractStatus,
};
use crate::foil::{
    dark_foil_progress_bar, draw_foil_accent_strip, draw_foil_hairline, light_foil_button,
    mono_label, FOCUS_SILVER, FOIL_INK, GLASS_CANVAS, GLASS_CARD, GLASS_EDGE_BRIGHT,
    GLASS_EDGE_SUBTLE, GLASS_INSET, GLASS_NAV, GLASS_PILL, SPECTRAL_AMBER, SPECTRAL_GREEN,
    SPECTRAL_RED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::icon::load_panda_avatar_texture;
use crate::model::{AppItem, InstallStatus, WindowState};
use crate::runner::{start_install_queue, InstallHandle, WorkerEvent};
use crate::scanner::{
    config_path_for_packages_dir, load_saved_config, rename_packages_with_versions,
    resolve_default_packages_dir, save_config, scan_packages_dir,
};
use eframe::egui::{self, Color32, CornerRadius, Margin, Pos2, Rect, RichText, Stroke, Vec2};
use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::thread;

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
    /// 全窗口共享的一盏指针灯（离屏 300px，驱动所有银箔光栅衍射）
    shared_lamp: Pos2,

    // 装机列表状态
    packages_dir: PathBuf,
    install_dir: String,
    apply_install_dir: bool,
    create_shortcut_for_zip: bool,
    items: Vec<AppItem>,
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
    glass_applied: bool,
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
        configure_foil_dark_style(&cc.egui_ctx);

        let packages_dir = resolve_default_packages_dir();
        let cfg_path = config_path_for_packages_dir(&packages_dir);
        let saved = load_saved_config(&cfg_path);
        let items = scan_packages_dir(&packages_dir, &saved, &saved.install_dir);
        let panda_avatar = load_panda_avatar_texture(&cc.egui_ctx);

        let mut app = Self {
            active_tab: ActiveTab::InstallList,
            panda_avatar,
            shared_lamp: Pos2::new(260.0, 140.0),
            packages_dir,
            install_dir: saved.install_dir,
            apply_install_dir: saved.apply_install_dir,
            create_shortcut_for_zip: saved.create_desktop_shortcut_for_zip,
            items,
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
            show_logs: true,
            window_title,
            window_state_path,
            glass_applied: false,
            pending_restore_pos,
            last_phys_pos: None,
            last_logical_size: None,
            ui_zoom: initial_zoom,
        };
        app.logs.push(format!(
            "已加载目录: {}（共发现 {} 个安装包）",
            app.packages_dir.display(),
            app.items.len()
        ));
        app
    }

    fn is_busy(&self) -> bool {
        self.worker.is_some() || self.extract_worker.is_some()
    }

    fn rescan_packages(&mut self) {
        let cfg_path = config_path_for_packages_dir(&self.packages_dir);
        let saved = load_saved_config(&cfg_path);
        self.items = scan_packages_dir(&self.packages_dir, &saved, &self.install_dir);
        self.selected_category = "全部".to_string();
        self.logs.push(format!(
            "重新扫描软件包完成: {}（共 {} 个）",
            self.packages_dir.display(),
            self.items.len()
        ));
        self.toast_msg = Some(format!("已发现 {} 个软件包", self.items.len()));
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
        self.toast_msg = Some("正在静默安装...".to_string());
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
        if let Some(rx) = &self.desktop_scan_rx {
            if let Ok(list) = rx.try_recv() {
                let count = list.len();
                let inst_cnt = list.iter().filter(|i| i.kind.is_direct_installer()).count();
                let lnk_cnt = count.saturating_sub(inst_cnt);
                self.desktop_items = list;
                self.desktop_scan_rx = None;
                self.toast_msg = Some(format!("{} 原安装包 · {} 桌面软件", inst_cnt, lnk_cnt));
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
                            "完成：成功 {} · 失败 {} · 跳过 {}",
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
            let cfg_path = config_path_for_packages_dir(&self.packages_dir);
            let saved = load_saved_config(&cfg_path);
            self.items = scan_packages_dir(&self.packages_dir, &saved, &self.install_dir);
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
        // 关键：完全透明清除背景，让 Windows 原生 Acrylic 毛玻璃模糊透进来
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

        // 首帧开启 Windows 原生 Acrylic 高透毛玻璃 + 浅色标题栏
        if !self.glass_applied {
            #[cfg(target_os = "windows")]
            {
                if crate::model::win_pos::enable_frosted_glass(&self.window_title) {
                    self.glass_applied = true;
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                self.glass_applied = true;
            }
        }

        // 启动首帧通过 Win32 物理坐标一次性恢复上次关闭前的显示器位置
        if let Some((px, py)) = self.pending_restore_pos.take() {
            #[cfg(target_os = "windows")]
            {
                let _ = crate::model::win_pos::restore_physical_pos(&self.window_title, px, py);
            }
        }

        // 实时更新共享指针灯位置（距屏幕 300px）
        if let Some(pointer) = ctx.input(|i| i.pointer.hover_pos()) {
            self.shared_lamp = pointer;
        }

        // 记录窗口真实物理位置与逻辑尺寸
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
        if self.is_busy() || self.desktop_scan_rx.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }

        let is_busy = self.is_busy();
        let lamp = self.shared_lamp;

        // 1. 顶部纯白磨砂玻璃轻导航 + 动态光栅底线
        let top_resp = egui::TopBottomPanel::top("collector_nav")
            .frame(
                egui::Frame::NONE
                    .fill(GLASS_NAV)
                    .inner_margin(Margin::symmetric(20, 11)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // 动漫熊猫头像 + 亮白玻璃细框
                    let (avatar_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(32.0), egui::Sense::hover());
                    egui::Image::new((self.panda_avatar.id(), Vec2::splat(32.0)))
                        .paint_at(ui, avatar_rect);
                    ui.painter().rect_stroke(
                        avatar_rect,
                        CornerRadius::same(8),
                        Stroke::new(1.0_f32, GLASS_EDGE_BRIGHT),
                        egui::StrokeKind::Inside,
                    );

                    ui.add_space(6.0);

                    ui.label(
                        RichText::new("熊猫装机盒")
                            .size(16.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.label(mono_label(&format!("V{}", env!("CARGO_PKG_VERSION"))));

                    ui.add_space(18.0);

                    // 轻导航页签
                    ui.add_enabled_ui(!is_busy, |ui| {
                        let t1 = self.active_tab == ActiveTab::InstallList;
                        if nav_tab(ui, &format!("装机列表 ({})", self.items.len()), t1).clicked() {
                            self.active_tab = ActiveTab::InstallList;
                        }
                        ui.add_space(4.0);
                        let t2 = self.active_tab == ActiveTab::DesktopExtract;
                        let t2_label = if self.desktop_scanned_once {
                            format!("桌面提取 ({})", self.desktop_items.len())
                        } else {
                            "桌面提取".to_string()
                        };
                        if nav_tab(ui, &t2_label, t2).clicked() {
                            self.active_tab = ActiveTab::DesktopExtract;
                            if !self.desktop_scanned_once {
                                self.trigger_desktop_scan();
                            }
                        }
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ghost_button(ui, "+").on_hover_text("放大界面").clicked() {
                            self.ui_zoom = (self.ui_zoom + 0.08).min(1.25);
                        }
                        if ghost_button(
                            ui,
                            &format!("{}%", (self.ui_zoom * 100.0).round() as i32),
                        )
                        .on_hover_text("重置默认缩放")
                        .clicked()
                        {
                            self.ui_zoom = 0.92;
                        }
                        if ghost_button(ui, "-").on_hover_text("缩小界面").clicked() {
                            self.ui_zoom = (self.ui_zoom - 0.08).max(0.70);
                        }

                        if let Some(msg) = &self.toast_msg {
                            ui.add_space(6.0);
                            egui::Frame::NONE
                                .fill(GLASS_PILL)
                                .corner_radius(CornerRadius::same(99))
                                .stroke(Stroke::new(1.0_f32, GLASS_EDGE_BRIGHT))
                                .inner_margin(Margin::symmetric(10, 3))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(msg).size(11.5).color(FOIL_INK),
                                        )
                                        .truncate(),
                                    );
                                });
                        }
                    });
                });
            });
        draw_foil_hairline(
            &ctx.layer_painter(top_resp.response.layer_id),
            top_resp.response.rect,
            lamp,
        );

        // 2. 底部纯白磨砂玻璃行动面板：浅银箔主按钮 + 亮银衍射进度条 + 折叠日志
        egui::TopBottomPanel::bottom("bottom_dock")
            .frame(
                egui::Frame::NONE
                    .fill(GLASS_NAV)
                    .inner_margin(Margin::symmetric(20, 12))
                    .stroke(Stroke::new(1.0_f32, GLASS_EDGE_BRIGHT)),
            )
            .show(ctx, |ui| {
                if self.active_tab == ActiveTab::InstallList {
                    self.render_install_bottom_bar(ui, lamp);
                } else {
                    self.render_extract_bottom_bar(ui, lamp);
                }

                if self.show_logs {
                    ui.add_space(10.0);
                    egui::Frame::NONE
                        .fill(GLASS_INSET)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(Stroke::new(1.0_f32, GLASS_EDGE_SUBTLE))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(78.0)
                                .stick_to_bottom(true)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for line in &self.logs {
                                        ui.label(
                                            RichText::new(line)
                                                .monospace()
                                                .size(11.5)
                                                .color(TEXT_SECONDARY),
                                        );
                                    }
                                });
                        });
                }
            });

        // 3. 中间极致通透纯白毛玻璃主体
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(GLASS_CANVAS)
                    .inner_margin(Margin::symmetric(20, 14)),
            )
            .show(ctx, |ui| {
                self.render_control_deck(ui, is_busy);
                ui.add_space(12.0);

                if self.active_tab == ActiveTab::InstallList {
                    self.render_install_list(ui, is_busy, lamp);
                } else {
                    self.render_desktop_extract_list(ui, is_busy, lamp);
                }
            });
    }
}

impl InstallerApp {
    fn render_control_deck(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        egui::Frame::NONE
            .fill(GLASS_CARD)
            .corner_radius(CornerRadius::same(16))
            .stroke(Stroke::new(1.0_f32, GLASS_EDGE_BRIGHT))
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                // 第一行：软件包路径
                ui.horizontal(|ui| {
                    ui.label(mono_label("PACKAGES"));
                    ui.add_space(4.0);
                    egui::Frame::NONE
                        .fill(GLASS_INSET)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(Stroke::new(1.0_f32, GLASS_EDGE_SUBTLE))
                        .inner_margin(Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.packages_dir.display().to_string())
                                        .monospace()
                                        .size(12.0)
                                        .color(TEXT_PRIMARY),
                                )
                                .truncate(),
                            );
                        });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled_ui(!is_busy, |ui| {
                            if self.active_tab == ActiveTab::InstallList {
                                if ghost_button(ui, "保存配置").clicked() {
                                    self.save_current_config();
                                }
                                if silver_outline_button(ui, "重新扫描").clicked() {
                                    self.rescan_packages();
                                }
                            } else if silver_outline_button(ui, "重扫桌面").clicked() {
                                self.trigger_desktop_scan();
                            }

                            if ghost_button(ui, "打开目录").clicked() {
                                let _ = std::fs::create_dir_all(&self.packages_dir);
                                let _ = Command::new("explorer").arg(&self.packages_dir).spawn();
                            }
                            if ghost_button(ui, "切换目录").clicked() {
                                if let Some(dir) = rfd::FileDialog::new()
                                    .set_directory(&self.packages_dir)
                                    .pick_folder()
                                {
                                    self.packages_dir = dir;
                                    self.rescan_packages();
                                }
                            }
                        });
                    });
                });

                ui.add_space(10.0);
                // 极细 1px 裁切分隔线
                let sep_rect = ui.available_rect_before_wrap();
                ui.painter().line_segment(
                    [
                        Pos2::new(sep_rect.min.x, sep_rect.min.y),
                        Pos2::new(sep_rect.max.x, sep_rect.min.y),
                    ],
                    Stroke::new(1.0_f32, GLASS_EDGE_SUBTLE),
                );
                ui.add_space(10.0);

                // 第二行：按当前页签展示安装位置或提取参数
                if self.active_tab == ActiveTab::InstallList {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(mono_label("INSTALL TO"));
                        ui.add_space(4.0);
                        ui.add_enabled(
                            !is_busy,
                            egui::TextEdit::singleline(&mut self.install_dir)
                                .hint_text("D:\\Software")
                                .font(egui::FontId::monospace(12.5))
                                .desired_width(190.0)
                                .margin(Margin::symmetric(10, 5)),
                        );
                        ui.add_enabled_ui(!is_busy, |ui| {
                            if ghost_button(ui, "选择位置").clicked() {
                                let start_dir = PathBuf::from(&self.install_dir);
                                let mut dlg = rfd::FileDialog::new();
                                if start_dir.exists() {
                                    dlg = dlg.set_directory(start_dir);
                                }
                                if let Some(dir) = dlg.pick_folder() {
                                    self.install_dir = dir.display().to_string();
                                }
                            }
                        });
                        ui.add_space(8.0);
                        ui.add_enabled(
                            !is_busy,
                            egui::Checkbox::new(
                                &mut self.apply_install_dir,
                                RichText::new("自动套用安装路径")
                                    .size(13.0)
                                    .color(TEXT_PRIMARY),
                            ),
                        );
                        ui.add_space(4.0);
                        ui.add_enabled(
                            !is_busy,
                            egui::Checkbox::new(
                                &mut self.create_shortcut_for_zip,
                                RichText::new("ZIP 建桌面快捷方式")
                                    .size(13.0)
                                    .color(TEXT_PRIMARY),
                            ),
                        );
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(mono_label("SOURCES"));
                        ui.add_space(4.0);
                        ui.add_enabled_ui(!is_busy && self.desktop_scan_rx.is_none(), |ui| {
                            let mut need_rescan = false;
                            if ui
                                .checkbox(
                                    &mut self.scan_include_installers,
                                    RichText::new("桌面安装包").size(13.0).color(TEXT_PRIMARY),
                                )
                                .changed()
                            {
                                need_rescan = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.scan_include_shortcuts,
                                    RichText::new("桌面软件 (.lnk)")
                                        .size(13.0)
                                        .color(TEXT_PRIMARY),
                                )
                                .changed()
                            {
                                need_rescan = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.scan_include_downloads,
                                    RichText::new("含下载目录").size(13.0).color(TEXT_PRIMARY),
                                )
                                .changed()
                            {
                                need_rescan = true;
                            }
                            if need_rescan {
                                self.trigger_desktop_scan();
                            }
                        });

                        ui.add_space(10.0);
                        ui.label(mono_label("FOLDER"));
                        ui.add_enabled(
                            !is_busy,
                            egui::TextEdit::singleline(&mut self.extract_category)
                                .hint_text("留空放根目录")
                                .desired_width(92.0)
                                .margin(Margin::symmetric(8, 4)),
                        );

                        ui.add_space(6.0);
                        ui.add_enabled(
                            !is_busy,
                            egui::Checkbox::new(
                                &mut self.move_instead_of_copy,
                                RichText::new("原安装包改为移动")
                                    .size(13.0)
                                    .color(TEXT_SECONDARY),
                            ),
                        );
                    });
                }
            });
    }

    fn render_install_bottom_bar(&mut self, ui: &mut egui::Ui, lamp: Pos2) {
        let is_running = self.worker.is_some();
        let selected_count = self.items.iter().filter(|i| i.selected).count();

        ui.horizontal(|ui| {
            if !is_running {
                let label = format!("一键安装选中软件 ({})", selected_count);
                if light_foil_button(ui, &label, 200.0, selected_count > 0 && !self.is_busy(), lamp)
                    .clicked()
                {
                    self.start_install();
                }
            } else if let Some(handle) = &self.worker {
                if danger_outline_button(ui, "跳过当前", SPECTRAL_AMBER).clicked() {
                    handle.skip_current.store(true, Ordering::SeqCst);
                }
                if danger_outline_button(ui, "停止队列", SPECTRAL_RED).clicked() {
                    handle.stop_all.store(true, Ordering::SeqCst);
                }
            }

            ui.add_space(12.0);

            let progress = if self.total_to_install > 0 {
                self.completed_count as f32 / self.total_to_install as f32
            } else {
                0.0
            };
            let progress_text = if self.total_to_install > 0 {
                format!("INSTALLED {} / {}", self.completed_count, self.total_to_install)
            } else {
                format!("READY · {} TOTAL · {} SELECTED", self.items.len(), selected_count)
            };

            let bar_w = (ui.available_width() - 135.0).max(120.0);
            dark_foil_progress_bar(ui, progress, bar_w, &progress_text, lamp, is_running);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let toggle_text = if self.show_logs { "收起日志" } else { "展开日志" };
                if ghost_button(ui, toggle_text).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if self.show_logs && ghost_button(ui, "清空").clicked() {
                    self.logs.clear();
                }
            });
        });
    }

    fn render_extract_bottom_bar(&mut self, ui: &mut egui::Ui, lamp: Pos2) {
        let is_extracting = self.extract_worker.is_some();
        let selected_count = self.desktop_items.iter().filter(|i| i.selected).count();

        ui.horizontal(|ui| {
            if !is_extracting {
                let label = format!("提取选中项到软件包 ({})", selected_count);
                if light_foil_button(ui, &label, 210.0, selected_count > 0 && !self.is_busy(), lamp)
                    .clicked()
                {
                    self.start_extract();
                }
            } else if let Some(handle) = &self.extract_worker {
                if danger_outline_button(ui, "停止提取", SPECTRAL_RED).clicked() {
                    handle.stop_all.store(true, Ordering::SeqCst);
                }
            }

            ui.add_space(12.0);

            let progress = if self.total_to_extract > 0 {
                ((self.extracted_count as f32 + self.current_extract_frac)
                    / self.total_to_extract as f32)
                    .clamp(0.0, 1.0)
            } else {
                0.0
            };
            let progress_text = if is_extracting && !self.current_extract_detail.is_empty() {
                format!(
                    "{}/{} · {} ({}%)",
                    self.extracted_count + 1,
                    self.total_to_extract,
                    self.current_extract_detail,
                    (progress * 100.0).round() as i32
                )
            } else if self.total_to_extract > 0 {
                format!("EXTRACTED {} / {}", self.extracted_count, self.total_to_extract)
            } else {
                format!(
                    "SCANNED {} ITEMS · {} SELECTED",
                    self.desktop_items.len(),
                    selected_count
                )
            };

            let bar_w = (ui.available_width() - 135.0).max(120.0);
            dark_foil_progress_bar(ui, progress, bar_w, &progress_text, lamp, is_extracting);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let toggle_text = if self.show_logs { "收起日志" } else { "展开日志" };
                if ghost_button(ui, toggle_text).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if self.show_logs && ghost_button(ui, "清空").clicked() {
                    self.logs.clear();
                }
            });
        });
    }

    fn render_install_list(&mut self, ui: &mut egui::Ui, is_busy: bool, lamp: Pos2) {
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!is_busy, |ui| {
                if pill_filter(ui, "全选", false).clicked() {
                    for item in &mut self.items {
                        item.selected = true;
                    }
                }
                if pill_filter(ui, "全不选", false).clicked() {
                    for item in &mut self.items {
                        item.selected = false;
                    }
                }
                if pill_filter(ui, "仅选未装", false).clicked() {
                    for item in &mut self.items {
                        item.selected = !item.installed_locally;
                    }
                }
                if pill_filter(ui, "仅选静默", false).clicked() {
                    for item in &mut self.items {
                        item.selected =
                            item.kind.is_auto_silent() || !item.silent_args.trim().is_empty();
                    }
                }
                let missing_ver_cnt = self
                    .items
                    .iter()
                    .filter(|i| i.filename_missing_version())
                    .count();
                if missing_ver_cnt > 0
                    && silver_outline_button(ui, &format!("补全版本号 ({})", missing_ver_cnt))
                        .clicked()
                {
                    let (renamed, rename_logs) = rename_packages_with_versions(&self.items);
                    self.logs.extend(rename_logs);
                    if renamed > 0 {
                        self.rescan_packages();
                        self.toast_msg = Some(format!("已补全 {} 个文件名版本号", renamed));
                    }
                }
            });

            ui.add_space(6.0);

            let cats = self.categories();
            for cat in cats {
                let active = self.selected_category == cat;
                if pill_filter(ui, &cat, active).clicked() {
                    self.selected_category = cat;
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.search_query)
                        .hint_text("搜索软件名...")
                        .desired_width(175.0)
                        .margin(Margin::symmetric(12, 5)),
                );
            });
        });

        ui.add_space(12.0);

        if self.items.is_empty() {
            ui.centered_and_justified(|ui| {
                egui::Frame::NONE
                    .fill(GLASS_CARD)
                    .corner_radius(CornerRadius::same(20))
                    .stroke(Stroke::new(1.0_f32, GLASS_EDGE_BRIGHT))
                    .inner_margin(Margin::symmetric(40, 32))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add(egui::Image::new((
                                self.panda_avatar.id(),
                                Vec2::splat(72.0),
                            )));
                            ui.add_space(14.0);
                            ui.label(
                                RichText::new("当前软件包目录为空")
                                    .size(18.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(self.packages_dir.display().to_string())
                                    .monospace()
                                    .size(12.5)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.add_space(18.0);
                            if light_foil_button(ui, "直接扫描桌面提取", 180.0, true, lamp)
                                .clicked()
                            {
                                self.active_tab = ActiveTab::DesktopExtract;
                                self.trigger_desktop_scan();
                            }
                        });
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

                    let stroke_col = match item.status {
                        InstallStatus::Installing => FOCUS_SILVER,
                        InstallStatus::Failed(_) => SPECTRAL_RED,
                        _ if item.selected => GLASS_EDGE_BRIGHT,
                        _ => GLASS_EDGE_SUBTLE,
                    };

                    let frame_resp = egui::Frame::NONE
                        .fill(GLASS_CARD)
                        .corner_radius(CornerRadius::same(14))
                        .stroke(Stroke::new(1.0_f32, stroke_col))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_space(4.0);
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
                                                .color(TEXT_PRIMARY),
                                        )
                                        .on_hover_text(item.full_path.display().to_string());

                                        if let Some(ref ver) = item.version {
                                            mono_badge(ui, &format!("v{}", ver), FOCUS_SILVER);
                                        }
                                        dark_badge(ui, &item.category, TEXT_SECONDARY);
                                        dark_badge(
                                            ui,
                                            item.kind.label(),
                                            if item.kind.is_auto_silent() {
                                                FOCUS_SILVER
                                            } else {
                                                SPECTRAL_AMBER
                                            },
                                        );
                                        if item.installed_locally {
                                            dark_badge(ui, "本机已有", SPECTRAL_GREEN)
                                                .on_hover_text("检测到本机已安装同名软件");
                                        }
                                        ui.label(
                                            RichText::new(item.size_display())
                                                .monospace()
                                                .size(11.5)
                                                .color(TEXT_SECONDARY),
                                        );
                                    });
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        match &item.status {
                                            InstallStatus::Pending => {
                                                dark_badge(ui, "待安装", TEXT_SECONDARY);
                                            }
                                            InstallStatus::Installing => {
                                                dark_badge(ui, "安装中", FOCUS_SILVER);
                                            }
                                            InstallStatus::Success => {
                                                dark_badge(ui, "已完成", SPECTRAL_GREEN);
                                            }
                                            InstallStatus::Skipped => {
                                                dark_badge(ui, "已跳过", SPECTRAL_AMBER);
                                            }
                                            InstallStatus::Failed(err) => {
                                                dark_badge(ui, "失败", SPECTRAL_RED)
                                                    .on_hover_text(err);
                                            }
                                        }

                                        ui.add_space(10.0);

                                        ui.add_enabled(
                                            !is_busy,
                                            egui::TextEdit::singleline(&mut item.silent_args)
                                                .hint_text("静默参数（留空=手动）")
                                                .font(egui::FontId::monospace(12.0))
                                                .desired_width(180.0)
                                                .margin(Margin::symmetric(8, 4)),
                                        );
                                    },
                                );
                            });
                        });

                    // 选中或安装中：左侧绘制 3px 暗银箔衍射饰条
                    if item.selected || matches!(item.status, InstallStatus::Installing) {
                        let r = frame_resp.response.rect;
                        let strip = Rect::from_min_max(
                            Pos2::new(r.min.x + 2.0, r.min.y + 8.0),
                            Pos2::new(r.min.x + 5.0, r.max.y - 8.0),
                        );
                        let intensity = if matches!(item.status, InstallStatus::Installing) {
                            1.0
                        } else {
                            0.72
                        };
                        draw_foil_accent_strip(ui.painter(), strip, lamp, intensity);
                    }

                    ui.add_space(8.0);
                }
            });
    }

    fn render_desktop_extract_list(&mut self, ui: &mut egui::Ui, is_busy: bool, lamp: Pos2) {
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!is_busy, |ui| {
                if pill_filter(ui, "全选原安装包", false).clicked() {
                    for it in &mut self.desktop_items {
                        if it.kind.is_direct_installer()
                            && !matches!(it.status, ExtractStatus::AlreadyExists)
                        {
                            it.selected = true;
                        }
                    }
                }
                if pill_filter(ui, "全不选", false).clicked() {
                    for it in &mut self.desktop_items {
                        it.selected = false;
                    }
                }
            });

            ui.add_space(6.0);

            for (flt, label) in [
                (DesktopFilter::All, "全部"),
                (DesktopFilter::InstallersOnly, "原安装包"),
                (DesktopFilter::ShortcutsOnly, "桌面软件 (.lnk)"),
            ] {
                if pill_filter(ui, label, self.desktop_filter == flt).clicked() {
                    self.desktop_filter = flt;
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.desktop_search)
                        .hint_text("搜索桌面软件...")
                        .desired_width(175.0)
                        .margin(Margin::symmetric(12, 5)),
                );
            });
        });

        ui.add_space(12.0);

        if self.desktop_scan_rx.is_some() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((
                        self.panda_avatar.id(),
                        Vec2::splat(68.0),
                    )));
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("正在扫描桌面软件与安装包...")
                            .size(14.5)
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(12.0);
                    dark_foil_progress_bar(ui, 0.55, 240.0, "SCANNING DESKTOP...", lamp, true);
                });
            });
            return;
        }

        if self.desktop_items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("桌面上没有发现可提取的安装包或快捷方式")
                        .size(14.5)
                        .color(TEXT_SECONDARY),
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

                    let stroke_col = match item.status {
                        ExtractStatus::Extracting => FOCUS_SILVER,
                        ExtractStatus::Failed(_) => SPECTRAL_RED,
                        _ if item.selected => GLASS_EDGE_BRIGHT,
                        _ => GLASS_EDGE_SUBTLE,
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

                    let frame_resp = egui::Frame::NONE
                        .fill(GLASS_CARD)
                        .corner_radius(CornerRadius::same(14))
                        .stroke(Stroke::new(1.0_f32, stroke_col))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_space(4.0);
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
                                                .color(TEXT_PRIMARY),
                                        )
                                        .on_hover_text(&hover_detail);

                                        if let Some(ref ver) = item.version {
                                            mono_badge(ui, &format!("v{}", ver), FOCUS_SILVER);
                                        }
                                        dark_badge(ui, &item.source_location, TEXT_SECONDARY);
                                        dark_badge(
                                            ui,
                                            &item.kind.badge_label(),
                                            if item.kind.is_direct_installer() {
                                                SPECTRAL_GREEN
                                            } else {
                                                FOCUS_SILVER
                                            },
                                        );
                                        ui.label(
                                            RichText::new(item.size_display())
                                                .monospace()
                                                .size(11.5)
                                                .color(TEXT_SECONDARY),
                                        );
                                    });

                                    ui.add_space(2.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format!("-> {}", item.output_filename()))
                                                .monospace()
                                                .size(11.5)
                                                .color(TEXT_SECONDARY),
                                        )
                                        .on_hover_text(&hover_detail);

                                        if let Some(warn) = &item.warning {
                                            ui.label(
                                                RichText::new(format!("· {}", warn))
                                                    .size(11.5)
                                                    .color(SPECTRAL_AMBER),
                                            );
                                        }
                                    });
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| match &item.status {
                                        ExtractStatus::Pending => {
                                            dark_badge(ui, "可提取", TEXT_SECONDARY);
                                        }
                                        ExtractStatus::AlreadyExists => {
                                            dark_badge(ui, "已有", FOCUS_SILVER);
                                        }
                                        ExtractStatus::Extracting => {
                                            dark_badge(ui, "提取中", FOCUS_SILVER);
                                        }
                                        ExtractStatus::Done => {
                                            dark_badge(ui, "已提取", SPECTRAL_GREEN);
                                        }
                                        ExtractStatus::Skipped => {
                                            dark_badge(ui, "已取消", SPECTRAL_AMBER);
                                        }
                                        ExtractStatus::Failed(err) => {
                                            dark_badge(ui, "失败", SPECTRAL_RED)
                                                .on_hover_text(err);
                                        }
                                    },
                                );
                            });
                        });

                    if item.selected || matches!(item.status, ExtractStatus::Extracting) {
                        let r = frame_resp.response.rect;
                        let strip = Rect::from_min_max(
                            Pos2::new(r.min.x + 2.0, r.min.y + 8.0),
                            Pos2::new(r.min.x + 5.0, r.max.y - 8.0),
                        );
                        draw_foil_accent_strip(ui.painter(), strip, lamp, 0.8);
                    }

                    ui.add_space(8.0);
                }
            });
    }
}

fn nav_tab(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let (bg, fg, border) = if active {
        (GLASS_PILL, FOIL_INK, GLASS_EDGE_BRIGHT)
    } else {
        (Color32::TRANSPARENT, TEXT_SECONDARY, Color32::TRANSPARENT)
    };
    let btn = egui::Button::new(RichText::new(label).size(13.0).strong().color(fg))
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(96.0, 29.0));
    ui.add(btn)
}

fn ghost_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(TEXT_PRIMARY))
        .fill(GLASS_INSET)
        .stroke(Stroke::new(1.0_f32, GLASS_EDGE_SUBTLE))
        .corner_radius(CornerRadius::same(10));
    ui.add(btn)
}

fn silver_outline_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.5).strong().color(FOIL_INK))
        .fill(GLASS_PILL)
        .stroke(Stroke::new(1.0_f32, FOCUS_SILVER))
        .corner_radius(CornerRadius::same(10));
    ui.add(btn)
}

fn danger_outline_button(ui: &mut egui::Ui, label: &str, color: Color32) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(13.0).strong().color(color))
        .fill(GLASS_PILL)
        .stroke(Stroke::new(1.0_f32, color))
        .corner_radius(CornerRadius::same(12))
        .min_size(Vec2::new(96.0, 38.0));
    ui.add(btn)
}

fn pill_filter(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let (bg, fg, border) = if active {
        (FOIL_INK, Color32::WHITE, FOIL_INK)
    } else {
        (GLASS_CARD, TEXT_PRIMARY, GLASS_EDGE_BRIGHT)
    };
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(fg))
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(99));
    ui.add(btn)
}

fn dark_badge(ui: &mut egui::Ui, text: &str, fg: Color32) -> egui::Response {
    egui::Frame::NONE
        .fill(GLASS_INSET)
        .corner_radius(CornerRadius::same(99))
        .stroke(Stroke::new(1.0_f32, GLASS_EDGE_SUBTLE))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| ui.label(RichText::new(text).size(11.0).color(fg)))
        .response
}

fn mono_badge(ui: &mut egui::Ui, text: &str, fg: Color32) -> egui::Response {
    egui::Frame::NONE
        .fill(GLASS_PILL)
        .corner_radius(CornerRadius::same(99))
        .stroke(Stroke::new(1.0_f32, GLASS_EDGE_BRIGHT))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).monospace().size(11.0).color(fg))
        })
        .response
}

/// 加载 Windows 系统自带中文字体，避免中文乱码或方块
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

fn configure_foil_dark_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.window_fill = GLASS_CARD;
    visuals.extreme_bg_color = GLASS_INSET;
    visuals.faint_bg_color = GLASS_CANVAS;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(138, 138, 156, 65);
    visuals.selection.stroke = Stroke::new(1.0_f32, FOCUS_SILVER);

    visuals.widgets.noninteractive.bg_fill = GLASS_CARD;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, GLASS_EDGE_SUBTLE);

    visuals.widgets.inactive.bg_fill = GLASS_INSET;
    visuals.widgets.inactive.weak_bg_fill = GLASS_INSET;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, GLASS_EDGE_SUBTLE);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(10);

    visuals.widgets.hovered.bg_fill = GLASS_PILL;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, FOIL_INK);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, FOCUS_SILVER);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(10);

    visuals.widgets.active.bg_fill = Color32::from_rgba_unmultiplied(255, 255, 255, 215);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, FOIL_INK);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, FOCUS_SILVER);
    visuals.widgets.active.corner_radius = CornerRadius::same(10);

    visuals.window_corner_radius = CornerRadius::same(16);
    visuals.text_cursor.stroke = Stroke::new(1.5_f32, FOIL_INK);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    ctx.set_style(style);
}
