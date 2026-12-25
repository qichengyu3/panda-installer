use crate::desktop::{
    scan_desktop_candidates, start_extract_queue, DesktopCandidate, DesktopSourceKind,
    ExtractEvent, ExtractHandle, ExtractStatus,
};
use crate::icon::load_panda_avatar_texture;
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

// 真实熊猫原色调色板（暖米白毛 + 浅燕麦绒 + 绒墨黑 + 自然竹林绿）
const PANDA_BG: Color32 = Color32::from_rgb(246, 244, 238); // 暖米白熊猫毛底色
const PANDA_CARD: Color32 = Color32::from_rgb(255, 255, 253); // 柔暖纯白卡片
const PANDA_INK: Color32 = Color32::from_rgb(31, 33, 36); // 绒墨黑（耳朵/手臂）
const PANDA_MUTED: Color32 = Color32::from_rgb(115, 112, 104); // 柔和暖石灰
const PANDA_BORDER: Color32 = Color32::from_rgb(225, 220, 209); // 浅燕麦边框
const BAMBOO_GREEN: Color32 = Color32::from_rgb(76, 139, 66); // 自然竹叶绿主色
const BAMBOO_LIGHT: Color32 = Color32::from_rgb(233, 243, 228); // 淡竹林底色
const OAT_TEXT: Color32 = Color32::from_rgb(138, 96, 52); // 熊猫浅棕肚皮暖色字
const OAT_LIGHT: Color32 = Color32::from_rgb(244, 236, 222); // 浅燕麦底色
const SKY_BLUE: Color32 = Color32::from_rgb(54, 120, 190);
const SKY_LIGHT: Color32 = Color32::from_rgb(234, 243, 252);
const WARN_AMBER: Color32 = Color32::from_rgb(194, 112, 24);
const WARN_LIGHT: Color32 = Color32::from_rgb(253, 245, 230);
const ERR_RED: Color32 = Color32::from_rgb(206, 66, 66);
const ERR_LIGHT: Color32 = Color32::from_rgb(253, 237, 237);
const LOG_BG: Color32 = Color32::from_rgb(240, 238, 231); // 浅暖竹纸日志底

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
        configure_panda_style(&cc.egui_ctx);

        let packages_dir = resolve_default_packages_dir();
        let cfg_path = config_path_for_packages_dir(&packages_dir);
        let saved = load_saved_config(&cfg_path);
        let items = scan_packages_dir(&packages_dir, &saved, &saved.install_dir);
        let panda_avatar = load_panda_avatar_texture(&cc.egui_ctx);

        let mut app = Self {
            active_tab: ActiveTab::InstallList,
            panda_avatar,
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
        self.toast_msg = Some(format!("扫描完成，发现 {} 个软件包", self.items.len()));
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
        self.toast_msg = Some("正在扫描桌面软件与安装包...".to_string());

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
                self.toast_msg = Some("配置已保存好啦".to_string());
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
            self.toast_msg = Some("请先勾选至少一个软件哦".to_string());
            return;
        }

        for item in &mut self.items {
            if item.selected {
                item.status = InstallStatus::Pending;
            }
        }

        self.total_to_install = selected_items.len();
        self.completed_count = 0;
        self.toast_msg = Some("正在安静地逐个安装中...".to_string());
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
            self.toast_msg = Some("请先勾选要提取的桌面软件或安装包哦".to_string());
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
        self.toast_msg = Some("正在把选中的软件提取到软件包目录...".to_string());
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
        // 1. 轮询桌面扫描结果
        if let Some(rx) = &self.desktop_scan_rx {
            if let Ok(list) = rx.try_recv() {
                let count = list.len();
                let inst_cnt = list.iter().filter(|i| i.kind.is_direct_installer()).count();
                let lnk_cnt = count.saturating_sub(inst_cnt);
                self.desktop_items = list;
                self.desktop_scan_rx = None;
                self.toast_msg = Some(format!(
                    "桌面扫描完成：{} 个原安装包 · {} 个桌面软件",
                    inst_cnt, lnk_cnt
                ));
                self.logs.push(format!(
                    "桌面扫描完成：发现 {} 个原安装包，{} 个快捷方式软件",
                    inst_cnt, lnk_cnt
                ));
            }
        }

        // 2. 轮询安装队列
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
                            "装完啦：成功 {} · 失败 {} · 跳过 {}",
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

        // 3. 轮询提取队列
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
                            "提取完成：成功 {} · 失败 {} · 跳过 {}（装机列表已同步更新）",
                            success, failed, skipped
                        ));
                        extract_finished = true;
                    }
                }
            }
        }
        if extract_finished {
            self.extract_worker = None;
            // 自动刷新主装机列表，立即可见新提取的软件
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
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        #[cfg(target_os = "windows")]
        let phys = crate::model::win_pos::get_physical_pos(&self.window_title)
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

        // 仅在启动首帧通过 Win32 物理坐标一次性恢复上次关闭前的显示器位置
        if let Some((px, py)) = self.pending_restore_pos.take() {
            #[cfg(target_os = "windows")]
            {
                let _ = crate::model::win_pos::restore_physical_pos(&self.window_title, px, py);
            }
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
                    // 还原为 100% 基准逻辑尺寸，避免乘除 zoom 漂移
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
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }

        let is_busy = self.is_busy();

        // 顶部柔和卡片栏（紧凑响应式布局，适配 1K/2K/4K 屏）
        egui::TopBottomPanel::top("top_panel")
            .frame(
                egui::Frame::NONE
                    .fill(PANDA_CARD)
                    .inner_margin(Margin::symmetric(14, 10))
                    .stroke(Stroke::new(1.0_f32, PANDA_BORDER)),
            )
            .show(ctx, |ui| {
                // 第一行：动漫熊猫头像 + 标题 + 页签切换 + 缩放控制
                ui.horizontal_wrapped(|ui| {
                    draw_panda_avatar(ui, &self.panda_avatar, 36.0);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("熊猫装机盒")
                                    .size(16.5)
                                    .strong()
                                    .color(PANDA_INK),
                            );
                            badge(
                                ui,
                                &format!("v{}", env!("CARGO_PKG_VERSION")),
                                OAT_LIGHT,
                                OAT_TEXT,
                            );
                        });
                        let sub = if self.worker.is_some() {
                            "正在努力啃竹子装软件中..."
                        } else if self.extract_worker.is_some() {
                            "正在把桌面软件收进小背包..."
                        } else {
                            "离线一键装机 · 桌面扫描提取"
                        };
                        ui.label(RichText::new(sub).size(11.0).color(PANDA_MUTED));
                    });

                    ui.add_space(12.0);

                    // 两个圆角胶囊页签
                    ui.add_enabled_ui(!is_busy, |ui| {
                        let tab1_active = self.active_tab == ActiveTab::InstallList;
                        let tab1_label = format!("装机列表 ({})", self.items.len());
                        if tab_button(ui, &tab1_label, tab1_active).clicked() {
                            self.active_tab = ActiveTab::InstallList;
                        }

                        ui.add_space(2.0);

                        let tab2_active = self.active_tab == ActiveTab::DesktopExtract;
                        let tab2_label = if self.desktop_scanned_once {
                            format!("桌面提取 ({})", self.desktop_items.len())
                        } else {
                            "桌面提取".to_string()
                        };
                        if tab_button(ui, &tab2_label, tab2_active).clicked() {
                            self.active_tab = ActiveTab::DesktopExtract;
                            if !self.desktop_scanned_once {
                                self.trigger_desktop_scan();
                            }
                        }
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // 紧凑缩放微调按钮（适配 4K/2K/1K 不同观感）
                        if pill_button(ui, "+", PANDA_BG, PANDA_INK)
                            .on_hover_text("放大界面")
                            .clicked()
                        {
                            self.ui_zoom = (self.ui_zoom + 0.08).min(1.25);
                        }
                        if pill_button(
                            ui,
                            &format!("{}%", (self.ui_zoom * 100.0).round() as i32),
                            PANDA_BG,
                            PANDA_MUTED,
                        )
                        .on_hover_text("点击重置默认缩放")
                        .clicked()
                        {
                            self.ui_zoom = 0.92;
                        }
                        if pill_button(ui, "-", PANDA_BG, PANDA_INK)
                            .on_hover_text("缩小界面")
                            .clicked()
                        {
                            self.ui_zoom = (self.ui_zoom - 0.08).max(0.70);
                        }

                        if let Some(msg) = &self.toast_msg {
                            ui.add_space(4.0);
                            egui::Frame::NONE
                                .fill(BAMBOO_LIGHT)
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(9, 3))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(msg)
                                                .size(11.0)
                                                .color(BAMBOO_GREEN)
                                                .strong(),
                                        )
                                        .truncate(),
                                    );
                                });
                        }
                    });
                });

                ui.add_space(7.0);

                // 第二行：软件包目录（两页共用）
                ui.horizontal(|ui| {
                    ui.label(RichText::new("软件包位置").size(11.5).color(PANDA_MUTED));
                    egui::Frame::NONE
                        .fill(PANDA_BG)
                        .corner_radius(CornerRadius::same(6))
                        .stroke(Stroke::new(1.0_f32, PANDA_BORDER))
                        .inner_margin(Margin::symmetric(8, 3))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.packages_dir.display().to_string())
                                        .size(11.5)
                                        .color(PANDA_INK),
                                )
                                .truncate(),
                            );
                        });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_enabled_ui(!is_busy, |ui| {
                            if self.active_tab == ActiveTab::InstallList {
                                if pill_button(ui, "保存配置", PANDA_BG, PANDA_INK).clicked() {
                                    self.save_current_config();
                                }
                                if pill_button(ui, "重新扫描", BAMBOO_LIGHT, BAMBOO_GREEN).clicked()
                                {
                                    self.rescan_packages();
                                }
                            } else if pill_button(ui, "重扫桌面", BAMBOO_LIGHT, BAMBOO_GREEN)
                                .clicked()
                            {
                                self.trigger_desktop_scan();
                            }

                            if pill_button(ui, "打开目录", PANDA_BG, PANDA_INK).clicked() {
                                let _ = std::fs::create_dir_all(&self.packages_dir);
                                let _ = Command::new("explorer").arg(&self.packages_dir).spawn();
                            }
                            if pill_button(ui, "切换目录", PANDA_BG, PANDA_INK).clicked() {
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

                ui.add_space(5.0);

                // 第三行：根据当前页签展示对应核心设置（自动换行防裁切）
                if self.active_tab == ActiveTab::InstallList {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("默认安装位置").size(11.5).color(PANDA_MUTED));
                        ui.add_enabled(
                            !is_busy,
                            egui::TextEdit::singleline(&mut self.install_dir)
                                .hint_text("例如 D:\\Software")
                                .desired_width(175.0)
                                .margin(Margin::symmetric(6, 3)),
                        );
                        ui.add_enabled_ui(!is_busy, |ui| {
                            if pill_button(ui, "选择位置", PANDA_BG, PANDA_INK).clicked() {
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
                        ui.add_space(4.0);
                        ui.add_enabled(
                            !is_busy,
                            egui::Checkbox::new(
                                &mut self.apply_install_dir,
                                RichText::new("自动套用安装路径")
                                    .size(11.5)
                                    .color(PANDA_INK),
                            ),
                        );
                        ui.add_enabled(
                            !is_busy,
                            egui::Checkbox::new(
                                &mut self.create_shortcut_for_zip,
                                RichText::new("ZIP 建桌面快捷方式")
                                    .size(11.5)
                                    .color(PANDA_INK),
                            ),
                        );
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled_ui(!is_busy && self.desktop_scan_rx.is_none(), |ui| {
                            let mut need_rescan = false;
                            if ui
                                .checkbox(
                                    &mut self.scan_include_installers,
                                    RichText::new("桌面安装包")
                                        .size(11.5)
                                        .color(PANDA_INK),
                                )
                                .changed()
                            {
                                need_rescan = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.scan_include_shortcuts,
                                    RichText::new("桌面软件(.lnk)")
                                        .size(11.5)
                                        .color(PANDA_INK),
                                )
                                .changed()
                            {
                                need_rescan = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.scan_include_downloads,
                                    RichText::new("含下载目录")
                                        .size(11.5)
                                        .color(PANDA_INK),
                                )
                                .changed()
                            {
                                need_rescan = true;
                            }
                            if need_rescan {
                                self.trigger_desktop_scan();
                            }
                        });

                        ui.add_space(6.0);
                        ui.label(RichText::new("分类:").size(11.5).color(PANDA_MUTED));
                        ui.add_enabled(
                            !is_busy,
                            egui::TextEdit::singleline(&mut self.extract_category)
                                .hint_text("留空放根目录")
                                .desired_width(82.0)
                                .margin(Margin::symmetric(6, 2)),
                        );

                        ui.add_space(4.0);
                        ui.add_enabled(
                            !is_busy,
                            egui::Checkbox::new(
                                &mut self.move_instead_of_copy,
                                RichText::new("原安装包移动(不留副本)")
                                    .size(11.5)
                                    .color(PANDA_INK),
                            ),
                        );
                    });
                }
            });

        // 底部柔和操作栏 + 可折叠日志
        egui::TopBottomPanel::bottom("bottom_panel")
            .frame(
                egui::Frame::NONE
                    .fill(PANDA_CARD)
                    .inner_margin(Margin::symmetric(14, 9))
                    .stroke(Stroke::new(1.0_f32, PANDA_BORDER)),
            )
            .show(ctx, |ui| {
                if self.active_tab == ActiveTab::InstallList {
                    self.render_install_bottom_bar(ui);
                } else {
                    self.render_extract_bottom_bar(ui);
                }

                if self.show_logs {
                    ui.add_space(7.0);
                    egui::Frame::NONE
                        .fill(LOG_BG)
                        .corner_radius(CornerRadius::same(8))
                        .stroke(Stroke::new(1.0_f32, PANDA_BORDER))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(74.0)
                                .stick_to_bottom(true)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for line in &self.logs {
                                        ui.label(
                                            RichText::new(line)
                                                .size(11.0)
                                                .color(Color32::from_rgb(72, 82, 92)),
                                        );
                                    }
                                });
                        });
                }
            });

        // 中间主体区
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(PANDA_BG)
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                if self.active_tab == ActiveTab::InstallList {
                    self.render_install_list(ui, is_busy);
                } else {
                    self.render_desktop_extract_list(ui, is_busy);
                }
            });
    }
}

impl InstallerApp {
    fn render_install_bottom_bar(&mut self, ui: &mut egui::Ui) {
        let is_running = self.worker.is_some();
        let selected_count = self.items.iter().filter(|i| i.selected).count();

        ui.horizontal(|ui| {
            if !is_running {
                let btn = egui::Button::new(
                    RichText::new(format!("一键安装选中软件 ({})", selected_count))
                        .size(13.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(if selected_count > 0 && !self.is_busy() {
                    PANDA_INK
                } else {
                    Color32::from_rgb(185, 190, 196)
                })
                .corner_radius(CornerRadius::same(15))
                .min_size(Vec2::new(172.0, 30.0));

                if ui
                    .add_enabled(selected_count > 0 && !self.is_busy(), btn)
                    .clicked()
                {
                    self.start_install();
                }
            } else if let Some(handle) = &self.worker {
                let skip_btn =
                    egui::Button::new(RichText::new("跳过当前").strong().color(WARN_AMBER))
                        .fill(WARN_LIGHT)
                        .stroke(Stroke::new(1.0_f32, WARN_AMBER))
                        .corner_radius(CornerRadius::same(18))
                        .min_size(Vec2::new(96.0, 36.0));
                if ui.add(skip_btn).clicked() {
                    handle.skip_current.store(true, Ordering::SeqCst);
                }

                let stop_btn = egui::Button::new(RichText::new("停止队列").strong().color(ERR_RED))
                    .fill(ERR_LIGHT)
                    .stroke(Stroke::new(1.0_f32, ERR_RED))
                    .corner_radius(CornerRadius::same(18))
                    .min_size(Vec2::new(96.0, 36.0));
                if ui.add(stop_btn).clicked() {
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
                format!("已完成 {} / {}", self.completed_count, self.total_to_install)
            } else {
                format!(
                    "共 {} 个软件包，已勾选 {} 个",
                    self.items.len(),
                    selected_count
                )
            };

            let bar_w = (ui.available_width() - 125.0).max(120.0);
            ui.add(
                egui::ProgressBar::new(progress)
                    .desired_width(bar_w)
                    .fill(BAMBOO_GREEN)
                    .corner_radius(CornerRadius::same(8))
                    .text(RichText::new(progress_text).size(11.5).color(PANDA_INK))
                    .animate(is_running),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let toggle_text = if self.show_logs { "收起日志" } else { "展开日志" };
                if pill_button(ui, toggle_text, PANDA_BG, PANDA_MUTED).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if self.show_logs && pill_button(ui, "清空", PANDA_BG, PANDA_MUTED).clicked() {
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
                let btn = egui::Button::new(
                    RichText::new(format!("提取选中项到软件包 ({})", selected_count))
                        .size(13.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(if selected_count > 0 && !self.is_busy() {
                    BAMBOO_GREEN
                } else {
                    Color32::from_rgb(185, 190, 196)
                })
                .corner_radius(CornerRadius::same(15))
                .min_size(Vec2::new(186.0, 30.0));

                if ui
                    .add_enabled(selected_count > 0 && !self.is_busy(), btn)
                    .clicked()
                {
                    self.start_extract();
                }
            } else if let Some(handle) = &self.extract_worker {
                let stop_btn = egui::Button::new(RichText::new("停止提取").strong().color(ERR_RED))
                    .fill(ERR_LIGHT)
                    .stroke(Stroke::new(1.0_f32, ERR_RED))
                    .corner_radius(CornerRadius::same(18))
                    .min_size(Vec2::new(110.0, 36.0));
                if ui.add(stop_btn).clicked() {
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
                format!("已提取 {} / {}", self.extracted_count, self.total_to_extract)
            } else {
                format!(
                    "桌面扫描到 {} 项，已勾选 {} 项",
                    self.desktop_items.len(),
                    selected_count
                )
            };

            let bar_w = (ui.available_width() - 125.0).max(120.0);
            ui.add(
                egui::ProgressBar::new(progress)
                    .desired_width(bar_w)
                    .fill(BAMBOO_GREEN)
                    .corner_radius(CornerRadius::same(8))
                    .text(RichText::new(progress_text).size(11.5).color(PANDA_INK))
                    .animate(is_extracting),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let toggle_text = if self.show_logs { "收起日志" } else { "展开日志" };
                if pill_button(ui, toggle_text, PANDA_BG, PANDA_MUTED).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if self.show_logs && pill_button(ui, "清空", PANDA_BG, PANDA_MUTED).clicked() {
                    self.logs.clear();
                }
            });
        });
    }

    fn render_install_list(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        // 快捷选择 & 分类筛选栏
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!is_busy, |ui| {
                if pill_button(ui, "全选", PANDA_CARD, PANDA_INK).clicked() {
                    for item in &mut self.items {
                        item.selected = true;
                    }
                }
                if pill_button(ui, "全不选", PANDA_CARD, PANDA_INK).clicked() {
                    for item in &mut self.items {
                        item.selected = false;
                    }
                }
                if pill_button(ui, "仅选未装", PANDA_CARD, SKY_BLUE).clicked() {
                    for item in &mut self.items {
                        item.selected = !item.installed_locally;
                    }
                }
                if pill_button(ui, "仅选可静默", PANDA_CARD, BAMBOO_GREEN).clicked() {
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
                    && pill_button(
                        ui,
                        &format!("补全文件名版本号 ({})", missing_ver_cnt),
                        OAT_LIGHT,
                        OAT_TEXT,
                    )
                    .clicked()
                {
                    let (renamed, rename_logs) = rename_packages_with_versions(&self.items);
                    self.logs.extend(rename_logs);
                    if renamed > 0 {
                        self.rescan_packages();
                        self.toast_msg =
                            Some(format!("已为 {} 个软件包文件名补全版本号", renamed));
                    } else {
                        self.toast_msg = Some("没有需要补全版本号的文件".to_string());
                    }
                }
            });

            ui.add_space(8.0);

            let cats = self.categories();
            for cat in cats {
                let active = self.selected_category == cat;
                let (bg, fg) = if active {
                    (PANDA_INK, Color32::WHITE)
                } else {
                    (PANDA_CARD, PANDA_MUTED)
                };
                if pill_button(ui, &cat, bg, fg).clicked() {
                    self.selected_category = cat;
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.search_query)
                        .hint_text("搜索软件名...")
                        .desired_width(170.0)
                        .margin(Margin::symmetric(10, 5)),
                );
            });
        });

        ui.add_space(12.0);

        if self.items.is_empty() {
            ui.centered_and_justified(|ui| {
                egui::Frame::NONE
                    .fill(PANDA_CARD)
                    .corner_radius(CornerRadius::same(18))
                    .stroke(Stroke::new(1.0_f32, PANDA_BORDER))
                    .inner_margin(Margin::symmetric(36, 30))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            draw_panda_avatar(ui, &self.panda_avatar, 80.0);
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new("文件夹里还是空空的呢")
                                    .size(18.0)
                                    .strong()
                                    .color(PANDA_INK),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(format!(
                                    "把你准备好的 .exe / .msi / .zip 放进：\n{}",
                                    self.packages_dir.display()
                                ))
                                .size(13.0)
                                .color(PANDA_MUTED),
                            );
                            ui.add_space(16.0);
                            ui.horizontal(|ui| {
                                if pill_button(ui, "直接扫描桌面提取", BAMBOO_GREEN, Color32::WHITE)
                                    .clicked()
                                {
                                    self.active_tab = ActiveTab::DesktopExtract;
                                    self.trigger_desktop_scan();
                                }
                                ui.add_space(8.0);
                                if pill_button(ui, "打开软件包目录", PANDA_INK, Color32::WHITE)
                                    .clicked()
                                {
                                    let _ = std::fs::create_dir_all(&self.packages_dir);
                                    let _ =
                                        Command::new("explorer").arg(&self.packages_dir).spawn();
                                }
                            });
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

                    let border_color = match item.status {
                        InstallStatus::Installing => BAMBOO_GREEN,
                        InstallStatus::Failed(_) => ERR_RED,
                        _ if item.selected => Color32::from_rgb(198, 214, 202),
                        _ => PANDA_BORDER,
                    };

                    egui::Frame::NONE
                        .fill(PANDA_CARD)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(Stroke::new(1.0_f32, border_color))
                        .inner_margin(Margin::symmetric(10, 7))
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
                                                .size(13.0)
                                                .strong()
                                                .color(PANDA_INK),
                                        )
                                        .on_hover_text(item.full_path.display().to_string());

                                        badge(ui, &item.category, OAT_LIGHT, OAT_TEXT);

                                        if let Some(ref ver) = item.version {
                                            badge(
                                                ui,
                                                &format!("v{}", ver),
                                                PANDA_BG,
                                                PANDA_INK,
                                            );
                                        }

                                        let (k_bg, k_fg) = if item.kind.is_auto_silent() {
                                            (BAMBOO_LIGHT, BAMBOO_GREEN)
                                        } else {
                                            (WARN_LIGHT, WARN_AMBER)
                                        };
                                        badge(ui, item.kind.label(), k_bg, k_fg);

                                        if item.installed_locally {
                                            badge(ui, "本机已有", SKY_LIGHT, SKY_BLUE)
                                                .on_hover_text(
                                                    "检测到本机已安装同名软件（默认取消勾选防重复装，需要重装可手动勾选）",
                                                );
                                        }

                                        ui.label(
                                            RichText::new(item.size_display())
                                                .size(11.5)
                                                .color(PANDA_MUTED),
                                        );
                                    });
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        match &item.status {
                                            InstallStatus::Pending => {
                                                badge(ui, "待安装", PANDA_BG, PANDA_MUTED);
                                            }
                                            InstallStatus::Installing => {
                                                badge(ui, "安装中...", BAMBOO_LIGHT, BAMBOO_GREEN);
                                            }
                                            InstallStatus::Success => {
                                                badge(ui, "已完成", BAMBOO_GREEN, Color32::WHITE);
                                            }
                                            InstallStatus::Skipped => {
                                                badge(ui, "已跳过", WARN_LIGHT, WARN_AMBER);
                                            }
                                            InstallStatus::Failed(err) => {
                                                badge(ui, "失败", ERR_LIGHT, ERR_RED)
                                                    .on_hover_text(err);
                                            }
                                        }

                                        ui.add_space(10.0);

                                        ui.add_enabled(
                                            !is_busy,
                                            egui::TextEdit::singleline(&mut item.silent_args)
                                                .hint_text("静默参数（留空=手动装）")
                                                .desired_width(175.0)
                                                .margin(Margin::symmetric(6, 3)),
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
        // 筛选 & 快捷选择条
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!is_busy, |ui| {
                if pill_button(ui, "全选原安装包", PANDA_CARD, BAMBOO_GREEN).clicked() {
                    for it in &mut self.desktop_items {
                        if it.kind.is_direct_installer()
                            && !matches!(it.status, ExtractStatus::AlreadyExists)
                        {
                            it.selected = true;
                        }
                    }
                }
                if pill_button(ui, "全不选", PANDA_CARD, PANDA_INK).clicked() {
                    for it in &mut self.desktop_items {
                        it.selected = false;
                    }
                }
            });

            ui.add_space(8.0);

            for (flt, label) in [
                (DesktopFilter::All, "全部"),
                (DesktopFilter::InstallersOnly, "仅看原安装包"),
                (DesktopFilter::ShortcutsOnly, "仅看桌面软件 (.lnk)"),
            ] {
                let active = self.desktop_filter == flt;
                let (bg, fg) = if active {
                    (PANDA_INK, Color32::WHITE)
                } else {
                    (PANDA_CARD, PANDA_MUTED)
                };
                if pill_button(ui, label, bg, fg).clicked() {
                    self.desktop_filter = flt;
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.desktop_search)
                        .hint_text("搜索桌面软件...")
                        .desired_width(170.0)
                        .margin(Margin::symmetric(10, 5)),
                );
            });
        });

        ui.add_space(10.0);

        if self.desktop_scan_rx.is_some() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    draw_panda_avatar(ui, &self.panda_avatar, 68.0);
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("小熊猫正在翻看桌面快捷方式和安装包...")
                            .size(14.0)
                            .color(PANDA_INK),
                    );
                    ui.add_space(10.0);
                    ui.add(
                        egui::ProgressBar::new(0.6)
                            .desired_width(240.0)
                            .fill(BAMBOO_GREEN)
                            .corner_radius(CornerRadius::same(8))
                            .text(RichText::new("扫描中...").size(11.5).color(PANDA_INK))
                            .animate(true),
                    );
                });
            });
            return;
        }

        if self.desktop_items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    draw_panda_avatar(ui, &self.panda_avatar, 72.0);
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("桌面上没有发现可提取的安装包或软件快捷方式")
                            .size(15.0)
                            .color(PANDA_MUTED),
                    );
                });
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

                    let border_color = match item.status {
                        ExtractStatus::Extracting => BAMBOO_GREEN,
                        ExtractStatus::Failed(_) => ERR_RED,
                        _ if item.selected => Color32::from_rgb(176, 218, 191),
                        _ => PANDA_BORDER,
                    };

                    let hover_detail = match &item.kind {
                        DesktopSourceKind::ShortcutAppDir { app_dir, .. } => {
                            format!(
                                "启动程序: {}\n打包目录: {}\n提取为: {}",
                                item.source_path.display(),
                                app_dir.display(),
                                item.output_filename()
                            )
                        }
                        _ => format!(
                            "源文件: {}\n提取为: {}",
                            item.source_path.display(),
                            item.output_filename()
                        ),
                    };

                    egui::Frame::NONE
                        .fill(PANDA_CARD)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(Stroke::new(1.0_f32, border_color))
                        .inner_margin(Margin::symmetric(10, 7))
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
                                                .size(13.0)
                                                .strong()
                                                .color(PANDA_INK),
                                        )
                                        .on_hover_text(&hover_detail);

                                        badge(ui, &item.source_location, OAT_LIGHT, OAT_TEXT);

                                        if let Some(ref ver) = item.version {
                                            badge(
                                                ui,
                                                &format!("v{}", ver),
                                                PANDA_BG,
                                                PANDA_INK,
                                            );
                                        }

                                        let (k_bg, k_fg) = if item.kind.is_direct_installer() {
                                            (BAMBOO_LIGHT, BAMBOO_GREEN)
                                        } else {
                                            (SKY_LIGHT, SKY_BLUE)
                                        };
                                        badge(ui, &item.kind.badge_label(), k_bg, k_fg);

                                        ui.label(
                                            RichText::new(item.size_display())
                                                .size(11.5)
                                                .color(PANDA_MUTED),
                                        );
                                    });

                                    // 第二小行：提取结果文件名 + 温和提示
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format!("-> {}", item.output_filename()))
                                                .size(11.5)
                                                .color(PANDA_MUTED),
                                        )
                                        .on_hover_text(&hover_detail);

                                        if let Some(warn) = &item.warning {
                                            ui.label(
                                                RichText::new(format!("· {}", warn))
                                                    .size(11.5)
                                                    .color(WARN_AMBER),
                                            );
                                        }
                                    });
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| match &item.status {
                                        ExtractStatus::Pending => {
                                            badge(ui, "可提取", PANDA_BG, PANDA_MUTED);
                                        }
                                        ExtractStatus::AlreadyExists => {
                                            badge(ui, "软件包已有", SKY_LIGHT, SKY_BLUE);
                                        }
                                        ExtractStatus::Extracting => {
                                            badge(ui, "提取中...", BAMBOO_LIGHT, BAMBOO_GREEN);
                                        }
                                        ExtractStatus::Done => {
                                            badge(ui, "已提取", BAMBOO_GREEN, Color32::WHITE);
                                        }
                                        ExtractStatus::Skipped => {
                                            badge(ui, "已取消", WARN_LIGHT, WARN_AMBER);
                                        }
                                        ExtractStatus::Failed(err) => {
                                            badge(ui, "失败", ERR_LIGHT, ERR_RED)
                                                .on_hover_text(err);
                                        }
                                    },
                                );
                            });
                        });

                    ui.add_space(7.0);
                }
            });
    }
}

/// 展示真实熊猫圆形头像纹理
fn draw_panda_avatar(ui: &mut egui::Ui, tex: &egui::TextureHandle, size: f32) {
    ui.add(egui::Image::new((tex.id(), Vec2::splat(size))));
}

fn tab_button(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let (bg, fg, border) = if active {
        (PANDA_INK, Color32::WHITE, PANDA_INK)
    } else {
        (PANDA_BG, PANDA_INK, PANDA_BORDER)
    };
    let btn = egui::Button::new(RichText::new(label).size(12.0).strong().color(fg))
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(14))
        .min_size(Vec2::new(98.0, 28.0));
    ui.add(btn)
}

fn pill_button(ui: &mut egui::Ui, label: &str, bg: Color32, fg: Color32) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(11.5).color(fg))
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, PANDA_BORDER))
        .corner_radius(CornerRadius::same(12));
    ui.add(btn)
}

fn badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) -> egui::Response {
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| ui.label(RichText::new(text).size(10.5).color(fg)))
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

fn configure_panda_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = PANDA_BG;
    visuals.window_fill = PANDA_CARD;
    visuals.extreme_bg_color = Color32::WHITE;
    visuals.faint_bg_color = PANDA_BG;
    visuals.selection.bg_fill = BAMBOO_LIGHT;
    visuals.selection.stroke = Stroke::new(1.0_f32, BAMBOO_GREEN);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, PANDA_INK);
    visuals.widgets.inactive.bg_fill = PANDA_CARD;
    visuals.widgets.inactive.weak_bg_fill = PANDA_CARD;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, PANDA_BORDER);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
    visuals.widgets.hovered.bg_fill = BAMBOO_LIGHT;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BAMBOO_GREEN);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
    visuals.widgets.active.bg_fill = BAMBOO_GREEN;
    visuals.widgets.active.corner_radius = CornerRadius::same(8);
    visuals.window_corner_radius = CornerRadius::same(12);
    ctx.set_visuals(visuals);
}
