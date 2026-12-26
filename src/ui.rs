//! 熊猫装机盒 GUI 根模块：状态容器、后台任务轮询、窗口生命周期与子视图调度。
//!
//! 渲染职责拆分至子模块：
//! - `theme`: 极简纯白双色设计系统、阴影辅助、无状态控件与中文字体配置
//! - `main_view`: 主界面顶栏、筛选与选项条、软件包列表及底部装机操作栏
//! - `extract_modal`: 独立的「本地软件提取」弹窗及其列表与操作栏
//! - `modals`: 重扫进度/汇总弹窗、安装/提取完成弹窗与防覆盖安检弹窗

mod extract_modal;
mod main_view;
mod modals;
mod theme;

use crate::desktop::{
    scan_desktop_candidates, start_extract_queue, DesktopCandidate, DesktopScanEvent,
    ExtractEvent, ExtractHandle, ExtractStatus,
};
use crate::icon::load_panda_avatar_texture;
use crate::model::{
    ensure_valid_install_dir, AppItem, InstallRelation, InstallStatus, InstallerKind, WindowState,
};
use crate::runner::{start_install_queue, InstallHandle, WorkerEvent};
use crate::scanner::{
    config_path_for_packages_dir, load_saved_config, resolve_default_packages_dir, save_config,
    scan_packages_dir_with_progress, PackageScanEvent,
};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use theme::*;

const MAX_LOGS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopFilter {
    All,
    ExtractableOnly,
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
    reboot_items: Vec<String>,
    is_extract: bool,
    failed_details: Vec<(String, String)>,
    report_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct ConflictEntry {
    name: String,
    relation: InstallRelation,
    pkg_ver: Option<String>,
    local_ver: Option<String>,
    source: String,
    is_zip: bool,
}

#[derive(Debug, Clone)]
struct ConflictGuardModal {
    conflicts: Vec<ConflictEntry>,
    safe_uninstalled_count: usize,
    /// 打开弹窗瞬间快照的待装清单，杜绝穿透修改或并发刷新导致确认项与实装项错位
    snapshot_items: Vec<AppItem>,
}

#[derive(Debug, Clone)]
struct RescanSummary {
    total: usize,
    installable: usize,
    installed: usize,
    upgradable: usize,
    downgrade_risk: usize,
    exe_cnt: usize,
    msi_cnt: usize,
    zip_cnt: usize,
    added: usize,
    removed: usize,
    status_changed: usize,
    elapsed_ms: u128,
}

#[derive(Debug, Clone)]
enum RescanModalState {
    Scanning {
        target_frac: f32,
        display_frac: f32,
        detail: String,
        started_at: Instant,
        prev_snapshot: HashMap<String, bool>,
        finished_pending: Option<RescanSummary>,
    },
    Summary(RescanSummary),
}

pub struct InstallerApp {
    show_extract_modal: bool,
    panda_avatar: egui::TextureHandle,

    // 装机列表状态
    packages_dir: PathBuf,
    install_dir: String,
    apply_install_dir: bool,
    create_shortcut_for_zip: bool,
    zip_concurrency: usize,
    items: Vec<AppItem>,
    pkg_scan_gen: u64,
    pkg_scan_rx: Option<Receiver<(u64, PackageScanEvent)>>,
    rescan_modal: Option<RescanModalState>,
    search_query: String,
    selected_category: String,
    worker: Option<InstallHandle>,
    total_to_install: usize,
    completed_count: usize,

    // 桌面扫描提取状态
    desktop_items: Vec<DesktopCandidate>,
    desktop_scanned_once: bool,
    desktop_scan_gen: u64,
    desktop_scan_rx: Option<Receiver<(u64, DesktopScanEvent)>>,
    desktop_scan_target_frac: f32,
    desktop_scan_display_frac: f32,
    desktop_scan_detail: String,
    desktop_scan_started_at: Option<Instant>,
    scan_include_installers: bool,
    scan_include_shortcuts: bool,
    scan_include_downloads: bool,
    desktop_filter: DesktopFilter,
    desktop_search: String,
    extract_category: String,
    move_instead_of_copy: bool,
    fast_pack_store: bool,
    extract_concurrency: usize,
    extract_worker: Option<ExtractHandle>,
    total_to_extract: usize,
    extracted_count: usize,
    current_extract_frac: f32,
    current_extract_detail: String,

    // 共用状态
    window_title: String,
    window_state_path: PathBuf,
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
    conflict_guard_modal: Option<ConflictGuardModal>,
    last_pos_check: Option<Instant>,
    exit_saved: bool,
    last_report_path: Option<PathBuf>,
    cached_disk_free: Option<u64>,
    last_disk_check: Option<Instant>,
    show_logs: bool,
    uac_identity_notice: Option<String>,
}

impl InstallerApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        window_title: String,
        window_state_path: PathBuf,
        initial_logical_size: [f32; 2],
        initial_zoom: f32,
        pending_restore_pos: Option<(i32, i32)>,
    ) -> Self {
        setup_chinese_fonts(&cc.egui_ctx);
        configure_pure_white_style(&cc.egui_ctx);

        let packages_dir = resolve_default_packages_dir();
        let cfg_path = config_path_for_packages_dir(&packages_dir);
        let saved = load_saved_config(&cfg_path);
        let (valid_install_dir, install_dir_adjusted) =
            ensure_valid_install_dir(&saved.install_dir);
        let uac_identity_notice = crate::model::detect_uac_identity_mismatch();
        let panda_avatar = load_panda_avatar_texture(&cc.egui_ctx);

        let mut app = Self {
            show_extract_modal: false,
            panda_avatar,
            packages_dir,
            install_dir: valid_install_dir,
            apply_install_dir: saved.apply_install_dir,
            create_shortcut_for_zip: saved.create_desktop_shortcut_for_zip,
            zip_concurrency: saved.zip_concurrency.clamp(1, 4),
            items: Vec::new(),
            pkg_scan_gen: 0,
            pkg_scan_rx: None,
            rescan_modal: None,
            search_query: String::new(),
            selected_category: "全部".to_string(),
            worker: None,
            total_to_install: 0,
            completed_count: 0,

            desktop_items: Vec::new(),
            desktop_scanned_once: false,
            desktop_scan_gen: 0,
            desktop_scan_rx: None,
            desktop_scan_target_frac: 0.0,
            desktop_scan_display_frac: 0.0,
            desktop_scan_detail: String::new(),
            desktop_scan_started_at: None,
            scan_include_installers: true,
            scan_include_shortcuts: true,
            scan_include_downloads: true,
            desktop_filter: DesktopFilter::All,
            desktop_search: String::new(),
            extract_category: "本地软件提取".to_string(),
            move_instead_of_copy: false,
            fast_pack_store: false,
            extract_concurrency: 3,
            extract_worker: None,
            total_to_extract: 0,
            extracted_count: 0,
            current_extract_frac: 0.0,
            current_extract_detail: String::new(),

            logs: VecDeque::with_capacity(64),
            toast_msg: None,
            completion_modal: None,
            conflict_guard_modal: None,
            last_pos_check: None,
            exit_saved: false,
            last_report_path: None,
            cached_disk_free: None,
            last_disk_check: None,
            show_logs: false,
            uac_identity_notice: uac_identity_notice.clone(),
            window_title,
            window_state_path,
            cached_hwnd: None,
            titlebar_applied: false,
            pending_restore_pos,
            last_phys_pos: None,
            last_logical_size: Some(initial_logical_size),
            preferred_logical_size: initial_logical_size,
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
        if let Some(notice) = uac_identity_notice {
            app.push_log(notice);
        }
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

    fn rescan_packages_with_modal(&mut self) {
        let prev_snapshot: HashMap<String, bool> = self
            .items
            .iter()
            .map(|i| (i.rel_path.clone(), i.installed_locally))
            .collect();
        self.rescan_modal = Some(RescanModalState::Scanning {
            target_frac: 0.05,
            display_frac: 0.0,
            detail: "正在初始化扫描环境...".to_string(),
            started_at: Instant::now(),
            prev_snapshot,
            finished_pending: None,
        });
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
            let tx_prog = tx.clone();
            let list = scan_packages_dir_with_progress(
                &dir,
                &saved,
                &install_dir,
                move |frac, detail| {
                    let _ = tx_prog.send((gen, PackageScanEvent::Progress { frac, detail }));
                },
            );
            let _ = tx.send((gen, PackageScanEvent::Finished(list)));
        });
    }

    fn trigger_desktop_scan(&mut self) {
        self.desktop_scanned_once = true;
        self.desktop_scan_gen = self.desktop_scan_gen.wrapping_add(1);
        let gen = self.desktop_scan_gen;
        let include_installers = self.scan_include_installers;
        let include_shortcuts = self.scan_include_shortcuts;
        let include_downloads = self.scan_include_downloads;

        let packages_dir = self.packages_dir.clone();

        let (tx, rx) = mpsc::channel();
        self.desktop_scan_rx = Some(rx);
        self.desktop_scan_target_frac = 0.02;
        self.desktop_scan_display_frac = 0.0;
        self.desktop_scan_detail = "正在准备扫描桌面...".to_string();
        self.desktop_scan_started_at = Some(Instant::now());
        self.toast_msg = Some("正在扫描桌面...".to_string());

        thread::spawn(move || {
            let tx_prog = tx.clone();
            // 实时从磁盘读取 packages/ 当前真实文件列表，避免用户手动删除软件包后仍按旧内存缓存误判「已有」
            let existing_names = collect_existing_package_filenames(&packages_dir);
            let list = scan_desktop_candidates(
                include_installers,
                include_shortcuts,
                include_downloads,
                &existing_names,
                move |frac, detail| {
                    let _ = tx_prog.send((gen, DesktopScanEvent::Progress { frac, detail }));
                },
            );
            let _ = tx.send((gen, DesktopScanEvent::Finished(list)));
        });
    }

    /// 静默自动持久化配置（无需手动点保存；若仍在初始扫描中则跳过，若列表为空则保留原 apps 清单仅更新全局目录/开关）
    fn auto_save_config(&self) {
        if self.pkg_scan_rx.is_some() {
            return;
        }
        let cfg_path = config_path_for_packages_dir(&self.packages_dir);
        if self.items.is_empty() {
            let mut saved = load_saved_config(&cfg_path);
            saved.install_dir = self.install_dir.clone();
            saved.apply_install_dir = self.apply_install_dir;
            saved.create_desktop_shortcut_for_zip = self.create_shortcut_for_zip;
            saved.zip_concurrency = self.zip_concurrency.clamp(1, 4);
            if let Ok(text) = toml::to_string_pretty(&saved) {
                let _ = crate::model::atomic_write_text(&cfg_path, &text);
            }
            return;
        }
        let _ = save_config(
            &cfg_path,
            &self.install_dir,
            self.apply_install_dir,
            self.create_shortcut_for_zip,
            self.zip_concurrency,
            &self.items,
        );
    }

    fn item_matches_current_filter(&self, item: &AppItem) -> bool {
        match self.selected_category.as_str() {
            "全部" => {}
            "可安装" if item.installed_locally => return false,
            "已安装" if !item.installed_locally => return false,
            "可安装" | "已安装" => {}
            other if item.category != other => return false,
            _ => {}
        }
        let query_lower = self.search_query.trim().to_lowercase();
        if !query_lower.is_empty()
            && !item.name.to_lowercase().contains(&query_lower)
            && !item.rel_path.to_lowercase().contains(&query_lower)
        {
            return false;
        }
        true
    }

    fn desktop_item_matches_current_filter(&self, item: &DesktopCandidate) -> bool {
        match self.desktop_filter {
            DesktopFilter::All => {}
            DesktopFilter::ExtractableOnly
                if matches!(
                    item.status,
                    ExtractStatus::AlreadyExists | ExtractStatus::Done
                ) =>
            {
                return false;
            }
            DesktopFilter::InstallersOnly if !item.kind.is_direct_installer() => return false,
            DesktopFilter::ShortcutsOnly if item.kind.is_direct_installer() => return false,
            _ => {}
        }
        let query_lower = self.desktop_search.trim().to_lowercase();
        if !query_lower.is_empty()
            && !item.name.to_lowercase().contains(&query_lower)
            && !item
                .source_path
                .display()
                .to_string()
                .to_lowercase()
                .contains(&query_lower)
        {
            return false;
        }
        true
    }

    fn pick_install_dir(&mut self) {
        let start_dir = PathBuf::from(&self.install_dir);
        let mut dlg = rfd::FileDialog::new();
        if start_dir.exists() {
            dlg = dlg.set_directory(start_dir);
        }
        if let Some(dir) = dlg.pick_folder() {
            let raw_dir = dir.display().to_string();
            let (new_dir, normalized) = crate::model::normalize_drive_root_dir(&raw_dir);
            self.install_dir = new_dir.clone();
            self.auto_save_config();
            self.refresh_disk_free(true);
            if normalized {
                self.push_log(format!(
                    "提示：已自动将盘符根目录 {} 规范化为 {}，避免软件散落盘符根",
                    raw_dir, new_dir
                ));
                self.toast_msg = Some(format!("已自动规范化安装目录为 {}", new_dir));
            } else {
                self.toast_msg = Some(format!("安装目录已更改为 {}", new_dir));
            }
            self.trigger_packages_scan(false);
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

        // 商用级防覆盖二次安检：若勾选队列中包含本机已安装或降级风险软件，先弹出确认弹窗
        let mut conflicts = Vec::new();
        let mut safe_uninstalled_count = 0usize;
        for item in &selected_items {
            if item.installed_locally {
                conflicts.push(ConflictEntry {
                    name: item.name.clone(),
                    relation: item.install_relation,
                    pkg_ver: item.version.clone(),
                    local_ver: item.installed_version.clone(),
                    source: item
                        .installed_source
                        .clone()
                        .unwrap_or_else(|| "本机已存在".to_string()),
                    is_zip: matches!(item.kind, InstallerKind::ZipPortable),
                });
            } else {
                safe_uninstalled_count += 1;
            }
        }
        if !conflicts.is_empty() {
            self.conflict_guard_modal = Some(ConflictGuardModal {
                conflicts,
                safe_uninstalled_count,
                snapshot_items: selected_items,
            });
            return;
        }

        self.launch_install_queue(selected_items);
    }

    fn launch_install_queue(&mut self, selected_items: Vec<AppItem>) {
        if selected_items.is_empty() {
            self.toast_msg = Some("没有需要安装的未装软件".to_string());
            return;
        }

        self.auto_save_config();

        let selected_keys: HashSet<&str> = selected_items
            .iter()
            .map(|i| i.rel_path.as_str())
            .collect();
        for item in &mut self.items {
            if selected_keys.contains(item.rel_path.as_str()) {
                item.status = InstallStatus::Pending;
            }
        }

        self.total_to_install = selected_items.len();
        self.completed_count = 0;
        self.toast_msg = Some(format!(
            "两阶段安装中（先 ZIP {} 并发解压，再 EXE/MSI 串行安装）...",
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
            .filter(|i| i.selected && self.desktop_item_matches_current_filter(i))
            .cloned()
            .collect();

        if selected.is_empty() {
            self.toast_msg = Some("请先勾选要提取的项目".to_string());
            return;
        }

        let selected_ids: HashSet<&str> = selected.iter().map(|i| i.id.as_str()).collect();
        for item in &mut self.desktop_items {
            if selected_ids.contains(item.id.as_str()) {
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
            self.extract_concurrency,
        );
        self.extract_worker = Some(handle);
    }

    fn poll_background_tasks(&mut self) {
        let mut new_logs: Vec<String> = Vec::new();

        let mut pkg_scan_done = false;
        if let Some(rx) = &self.pkg_scan_rx {
            loop {
                match rx.try_recv() {
                    Ok((gen, ev)) => {
                        if gen != self.pkg_scan_gen {
                            continue;
                        }
                        match ev {
                            PackageScanEvent::Progress { frac, detail } => {
                                if let Some(RescanModalState::Scanning {
                                    target_frac,
                                    detail: cur_detail,
                                    ..
                                }) = &mut self.rescan_modal
                                {
                                    *target_frac = target_frac.max(frac.clamp(0.0, 0.98));
                                    *cur_detail = detail;
                                }
                            }
                            PackageScanEvent::Finished(list) => {
                                let total = list.len();
                                let installed = list.iter().filter(|i| i.installed_locally).count();
                                let installable = total.saturating_sub(installed);
                                let upgradable = list
                                    .iter()
                                    .filter(|i| {
                                        matches!(i.install_relation, InstallRelation::CanUpgrade)
                                    })
                                    .count();
                                let downgrade_risk = list
                                    .iter()
                                    .filter(|i| {
                                        matches!(i.install_relation, InstallRelation::DowngradeRisk)
                                    })
                                    .count();
                                let zip_cnt = list
                                    .iter()
                                    .filter(|i| matches!(i.kind, InstallerKind::ZipPortable))
                                    .count();
                                let msi_cnt = list
                                    .iter()
                                    .filter(|i| matches!(i.kind, InstallerKind::Msi))
                                    .count();
                                let exe_cnt = total.saturating_sub(zip_cnt + msi_cnt);

                                if let Some(RescanModalState::Scanning {
                                    target_frac,
                                    detail,
                                    started_at,
                                    prev_snapshot,
                                    finished_pending,
                                    ..
                                }) = &mut self.rescan_modal
                                {
                                    let mut added = 0usize;
                                    let mut status_changed = 0usize;
                                    let mut new_keys: HashSet<&str> =
                                        HashSet::with_capacity(total);
                                    for it in &list {
                                        new_keys.insert(it.rel_path.as_str());
                                        match prev_snapshot.get(&it.rel_path) {
                                            None => added += 1,
                                            Some(&was_installed)
                                                if was_installed != it.installed_locally =>
                                            {
                                                status_changed += 1;
                                            }
                                            _ => {}
                                        }
                                    }
                                    let removed = prev_snapshot
                                        .keys()
                                        .filter(|k| !new_keys.contains(k.as_str()))
                                        .count();

                                    *target_frac = 1.0;
                                    *detail = "扫描完成，正在汇总结果...".to_string();
                                    *finished_pending = Some(RescanSummary {
                                        total,
                                        installable,
                                        installed,
                                        upgradable,
                                        downgrade_risk,
                                        exe_cnt,
                                        msi_cnt,
                                        zip_cnt,
                                        added,
                                        removed,
                                        status_changed,
                                        elapsed_ms: started_at.elapsed().as_millis(),
                                    });
                                }

                                self.items = list;
                                // 同步更新已加载的桌面提取候选状态，防止主界面重扫后弹窗内「已有/可提取」过期
                                if !self.desktop_items.is_empty() {
                                    let fresh_names: HashSet<String> = self
                                        .items
                                        .iter()
                                        .filter_map(|it| {
                                            it.full_path
                                                .file_name()
                                                .and_then(|s| s.to_str())
                                                .map(|s| s.to_lowercase())
                                        })
                                        .collect();
                                    for cand in &mut self.desktop_items {
                                        let out_low = cand.output_filename().to_lowercase();
                                        let raw_low = cand
                                            .source_path
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or_default()
                                            .to_lowercase();
                                        let exists_now = fresh_names.contains(&out_low)
                                            || (cand.kind.is_direct_installer()
                                                && fresh_names.contains(&raw_low));
                                        if exists_now
                                            && matches!(cand.status, ExtractStatus::Pending)
                                        {
                                            cand.status = ExtractStatus::AlreadyExists;
                                        } else if !exists_now
                                            && matches!(
                                                cand.status,
                                                ExtractStatus::AlreadyExists | ExtractStatus::Done
                                            )
                                        {
                                            cand.status = ExtractStatus::Pending;
                                        }
                                    }
                                }
                                self.selected_category = "全部".to_string();
                                pkg_scan_done = true;
                                new_logs.push(format!(
                                    "已加载目录: {}（共 {} 个：可安装 {} · 已安装 {}）",
                                    self.packages_dir.display(),
                                    total,
                                    installable,
                                    installed
                                ));
                                if self.toast_msg.as_deref() == Some("正在扫描软件包...") {
                                    self.toast_msg = Some(format!(
                                        "扫描完成：共 {} 个（可装 {} · 已装 {}）",
                                        total, installable, installed
                                    ));
                                }
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if !pkg_scan_done {
                            if matches!(self.rescan_modal, Some(RescanModalState::Scanning { .. })) {
                                self.rescan_modal = None;
                            }
                            new_logs.push(
                                "[异常] 后台软件包扫描线程意外断开，已自动恢复界面状态"
                                    .to_string(),
                            );
                            self.toast_msg =
                                Some("后台软件包扫描异常中断，已恢复状态".to_string());
                            pkg_scan_done = true;
                        }
                        break;
                    }
                }
            }
        }
        if pkg_scan_done {
            self.pkg_scan_rx = None;
        }

        let mut desktop_scan_done = false;
        if let Some(rx) = &self.desktop_scan_rx {
            loop {
                match rx.try_recv() {
                    Ok((gen, ev)) => {
                        if gen != self.desktop_scan_gen {
                            continue;
                        }
                        match ev {
                            DesktopScanEvent::Progress { frac, detail } => {
                                self.desktop_scan_target_frac =
                                    self.desktop_scan_target_frac.max(frac.clamp(0.0, 1.0));
                                self.desktop_scan_detail = detail;
                            }
                            DesktopScanEvent::Finished(list) => {
                                let count = list.len();
                                let inst_cnt =
                                    list.iter().filter(|i| i.kind.is_direct_installer()).count();
                                let lnk_cnt = count.saturating_sub(inst_cnt);
                                self.desktop_items = list;
                                self.desktop_scan_target_frac = 1.0;
                                self.desktop_scan_display_frac = 1.0;
                                self.desktop_scan_detail.clear();
                                self.desktop_scan_started_at = None;
                                self.toast_msg = Some(format!(
                                    "发现 {} 原安装包 · {} 桌面软件",
                                    inst_cnt, lnk_cnt
                                ));
                                new_logs.push(format!(
                                    "桌面扫描完成：发现 {} 个原安装包，{} 个快捷方式软件",
                                    inst_cnt, lnk_cnt
                                ));
                                desktop_scan_done = true;
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if !desktop_scan_done {
                            self.desktop_scan_detail.clear();
                            self.desktop_scan_started_at = None;
                            new_logs.push(
                                "[异常] 后台桌面扫描线程意外断开，已自动恢复界面状态".to_string(),
                            );
                            self.toast_msg =
                                Some("后台桌面扫描异常中断，已恢复状态".to_string());
                            desktop_scan_done = true;
                        }
                        break;
                    }
                }
            }
        }
        if desktop_scan_done {
            self.desktop_scan_rx = None;
        }

        let mut install_finished = false;
        if let Some(handle) = &self.worker {
            loop {
                match handle.rx.try_recv() {
                    Ok(ev) => match ev {
                        WorkerEvent::ItemStatus { rel_path, status } => {
                            let is_done = matches!(
                                status,
                                InstallStatus::Success
                                    | InstallStatus::SuccessRebootRequired
                                    | InstallStatus::SuccessWithWarning(_)
                                    | InstallStatus::Failed(_)
                                    | InstallStatus::Skipped
                            );
                            if is_done {
                                self.completed_count += 1;
                            }
                            if let Some(item) =
                                self.items.iter_mut().find(|i| i.rel_path == rel_path)
                            {
                                if matches!(
                                    status,
                                    InstallStatus::Success
                                        | InstallStatus::SuccessRebootRequired
                                        | InstallStatus::SuccessWithWarning(_)
                                ) {
                                    item.installed_locally = true;
                                    item.installed_version = item.version.clone();
                                    item.installed_source = Some(format!(
                                        "本次已安装至 {}",
                                        self.install_dir
                                    ));
                                    item.install_relation =
                                        crate::model::compute_install_relation(
                                            true,
                                            item.version.as_deref(),
                                            item.installed_version.as_deref(),
                                        );
                                }
                                item.status = status;
                            }
                        }
                        WorkerEvent::Log(line) => new_logs.push(line),
                        WorkerEvent::Finished {
                            success,
                            failed,
                            skipped,
                            reboot_items,
                            failed_details,
                            report_path,
                        } => {
                            self.last_report_path = report_path.clone();
                            self.toast_msg = Some(if reboot_items.is_empty() {
                                format!(
                                    "安装完成：成功 {} · 失败 {} · 跳过 {}",
                                    success, failed, skipped
                                )
                            } else {
                                format!(
                                    "安装完成：成功 {}（{} 项需重启）· 失败 {} · 跳过 {}",
                                    success,
                                    reboot_items.len(),
                                    failed,
                                    skipped
                                )
                            });
                            self.completion_modal = Some(CompletionModal {
                                title: if failed > 0 {
                                    format!("批量安装结束（{} 项失败）", failed)
                                } else if !reboot_items.is_empty() {
                                    format!("批量安装完成（{} 项需重启生效）", reboot_items.len())
                                } else {
                                    "批量安装全部完成！".to_string()
                                },
                                subtitle: format!("安装目标目录：{}", self.install_dir),
                                success,
                                failed,
                                skipped,
                                reboot_items,
                                is_extract: false,
                                failed_details,
                                report_path,
                            });
                            install_finished = true;
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if !install_finished {
                            new_logs.push(
                                "[异常] 后台安装线程意外断开，已自动恢复界面状态".to_string(),
                            );
                            self.toast_msg = Some("后台安装线程异常中断，已恢复窗口状态".to_string());
                            install_finished = true;
                        }
                        break;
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
            loop {
                match handle.rx.try_recv() {
                    Ok(ev) => match ev {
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
                                title: "本地软件提取完成！".to_string(),
                                subtitle: format!("已收录到：{}", dest_display),
                                success,
                                failed,
                                skipped,
                                reboot_items: Vec::new(),
                                is_extract: true,
                                failed_details: Vec::new(),
                                report_path: None,
                            });
                            extract_finished = true;
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if !extract_finished {
                            self.current_extract_frac = 0.0;
                            self.current_extract_detail.clear();
                            new_logs.push(
                                "[异常] 后台提取线程意外断开，已自动恢复界面状态".to_string(),
                            );
                            self.toast_msg = Some("后台提取线程异常中断，已恢复窗口状态".to_string());
                            extract_finished = true;
                        }
                        break;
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

    fn persist_state_on_exit(&mut self) {
        if self.exit_saved {
            return;
        }
        self.exit_saved = true;

        self.auto_save_config();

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
}

impl eframe::App for InstallerApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        UI_WHITE.to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.persist_state_on_exit();
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // 点击右上角 X 时：若正有安装/提取任务运行，阻止强制退出避免孤儿进程与残留文件；空闲态则 0ms 隐藏并保存
        if ctx.input(|i| i.viewport().close_requested()) {
            if self.is_busy() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.toast_msg =
                    Some("正在执行安装或提取，请先点击「停止」后再关闭窗口".to_string());
            } else {
                self.persist_state_on_exit();
                #[cfg(target_os = "windows")]
                if let Some(hwnd) = self.cached_hwnd {
                    crate::model::win_pos::hide_window(hwnd);
                }
                return;
            }
        }
        if (ctx.zoom_factor() - self.ui_zoom).abs() > 0.005 {
            ctx.set_zoom_factor(self.ui_zoom);
        }

        #[cfg(target_os = "windows")]
        if self.cached_hwnd.is_none() {
            self.cached_hwnd = crate::model::win_pos::find_window_handle(&self.window_title);
        }

        if !self.titlebar_applied {
            #[cfg(target_os = "windows")]
            if let Some(hwnd) = self.cached_hwnd {
                if crate::model::win_pos::apply_daylight_window_chrome(hwnd) {
                    self.titlebar_applied = true;
                }
            }
            #[cfg(not(target_os = "windows"))]
            {
                self.titlebar_applied = true;
            }
        }

        #[cfg(target_os = "windows")]
        if let (Some(hwnd), Some((px, py))) = (self.cached_hwnd, self.pending_restore_pos) {
            self.pending_restore_pos = None;
            let _ = crate::model::win_pos::restore_physical_pos(hwnd, px, py);
        }

        // 跨屏异 DPI 防抖自适应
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
        {
            let pos_stale = self
                .last_pos_check
                .map(|t| t.elapsed() >= Duration::from_millis(250))
                .unwrap_or(true);
            if pos_stale {
                self.last_pos_check = Some(Instant::now());
                if let Some(hwnd) = self.cached_hwnd {
                    if let Some(pos) = crate::model::win_pos::get_physical_pos(hwnd) {
                        self.last_phys_pos = Some(pos);
                    }
                }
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
        let rescan_animating = matches!(self.rescan_modal, Some(RescanModalState::Scanning { .. }));
        if self.is_busy()
            || self.desktop_scan_rx.is_some()
            || self.pkg_scan_rx.is_some()
            || rescan_animating
        {
            ctx.request_repaint_after(Duration::from_millis(25));
        }

        let is_busy = self.is_busy();

        // 1. 顶部纯白极简头栏（左品牌 + 中间药丸搜索 + 右侧安装目录/重扫/独立提取弹窗入口）
        egui::TopBottomPanel::top("pure_topbar")
            .frame(
                egui::Frame::NONE
                    .fill(UI_WHITE)
                    .inner_margin(Margin {
                        left: 36,
                        right: 36,
                        top: 20,
                        bottom: 14,
                    }),
            )
            .show(ctx, |ui| {
                self.render_topbar(ui, is_busy);
            });

        // 2. 底部播放器风格悬浮操作条（始终专属于主界面装机安装）
        egui::TopBottomPanel::bottom("pure_bottom_dock")
            .frame(
                egui::Frame::NONE
                    .fill(UI_WHITE)
                    .shadow(dock_upward_shadow())
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(242, 242, 248)))
                    .inner_margin(Margin {
                        left: 36,
                        right: 36,
                        top: 16,
                        bottom: 16,
                    }),
            )
            .show(ctx, |ui| {
                self.render_install_bottom_bar(ui);

                if self.show_logs {
                    ui.add_space(10.0);
                    egui::Frame::NONE
                        .fill(UI_SURFACE_SUBTLE)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(Stroke::new(1.0_f32, UI_BORDER))
                        .inner_margin(Margin::symmetric(14, 9))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(88.0)
                                .stick_to_bottom(true)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for line in &self.logs {
                                        ui.label(
                                            RichText::new(line)
                                                .monospace()
                                                .size(11.5)
                                                .color(UI_SLATE),
                                        );
                                    }
                                });
                        });
                }
            });

        // 3. 主内容区（始终专注装机列表：全部 / 可安装 / 已安装 + 皇室蓝运行高光卡）
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(UI_WHITE)
                    .inner_margin(Margin {
                        left: 36,
                        right: 36,
                        top: 8,
                        bottom: 14,
                    }),
            )
            .show(ctx, |ui| {
                self.render_top_filter_and_options(ui, is_busy);
                ui.add_space(12.0);
                self.render_install_list(ui, is_busy);
            });

        self.render_extract_modal(ctx, is_busy);
        self.render_rescan_modal(ctx);
        self.render_completion_modal(ctx);
        self.render_conflict_guard_modal(ctx);
    }
}

/// 实时从磁盘扫描 `packages/`（根目录 + 一层分类子目录）当前存在的安装包文件名（小写），
/// 确保用户手动删除本地软件包后，桌面提取「重新扫描」立刻反映最新状态而非旧内存缓存。
fn collect_existing_package_filenames(packages_dir: &std::path::Path) -> HashSet<String> {
    let mut names = HashSet::new();
    let Ok(entries) = std::fs::read_dir(packages_dir) else {
        return names;
    };
    let mut collect_file = |p: &std::path::Path| {
        if !p.is_file() {
            return;
        }
        let is_pkg = p
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("exe")
                    || ext.eq_ignore_ascii_case("msi")
                    || ext.eq_ignore_ascii_case("zip")
            });
        if is_pkg {
            if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
                names.insert(fname.to_lowercase());
            }
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Ok(sub_entries) = std::fs::read_dir(&path) {
                for sub in sub_entries.flatten() {
                    collect_file(&sub.path());
                }
            }
        } else {
            collect_file(&path);
        }
    }
    names
}
