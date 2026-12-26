use crate::desktop::{
    scan_desktop_candidates, start_extract_queue, DesktopCandidate, DesktopScanEvent,
    DesktopSourceKind, ExtractEvent, ExtractHandle, ExtractStatus,
};
use crate::icon::load_panda_avatar_texture;
use crate::model::{
    ensure_valid_install_dir, AppItem, InstallRelation, InstallStatus, InstallerKind, WindowState,
};
use crate::runner::{start_install_queue, InstallHandle, WorkerEvent};
use crate::scanner::{
    config_path_for_packages_dir, load_saved_config, rename_packages_with_versions,
    resolve_default_packages_dir, save_config, scan_packages_dir_with_progress, PackageScanEvent,
};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Shadow, Stroke, Vec2};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const MAX_LOGS: usize = 500;

// 极简纯白双色设计系统（主色调统一为：浅蓝色 + 浅红色）
const UI_WHITE: Color32 = Color32::from_rgb(255, 255, 255); // 纯白主画布 #FFFFFF
const UI_SURFACE_SUBTLE: Color32 = Color32::from_rgb(247, 248, 252); // 极轻悬停灰 #F7F8FC
const UI_SELECTED_BG: Color32 = Color32::from_rgb(241, 247, 255); // 勾选行柔和浅蓝底 #F1F7FF
const UI_BORDER: Color32 = Color32::from_rgb(228, 231, 240); // 极细描边 #E4E7F0
const UI_TRACK: Color32 = Color32::from_rgb(232, 235, 244); // 进度条底轨 #E8EBF4
const UI_INK: Color32 = Color32::from_rgb(29, 32, 42); // #1D202A 主标题与深墨字
const UI_SLATE: Color32 = Color32::from_rgb(78, 84, 98); // #4E5462 次级正文
const UI_MUTED: Color32 = Color32::from_rgb(112, 120, 138); // #70788A 清晰柔和的次级说明文字
const UI_ACTIVE_ROW_BG: Color32 = Color32::from_rgb(239, 246, 255); // #EFF6FF 运行中行卡清爽浅蓝底
const UI_BLUE: Color32 = Color32::from_rgb(96, 165, 250); // #60A5FA 清爽浅蓝色主色
const UI_BLUE_HOVER: Color32 = Color32::from_rgb(59, 130, 246); // #3B82F6 浅蓝悬停加深
const UI_BLUE_SOFT: Color32 = Color32::from_rgb(236, 244, 255); // #ECF4FF 浅蓝徽章底
const UI_BLUE_TEXT: Color32 = Color32::from_rgb(59, 130, 246); // #3B82F6 浅蓝徽章文字
const UI_CORAL: Color32 = Color32::from_rgb(248, 113, 128); // #F87180 柔和浅红色强调
const UI_CORAL_HOVER: Color32 = Color32::from_rgb(239, 86, 104); // #EF5668 浅红悬停加深
const UI_CORAL_SOFT: Color32 = Color32::from_rgb(255, 240, 242); // #FFF0F2 浅红徽章底
const UI_CORAL_TEXT: Color32 = Color32::from_rgb(225, 76, 94); // #E14C5E 浅红徽章文字
const UI_CORAL_BORDER: Color32 = Color32::from_rgb(253, 207, 212); // #FDCFD4 浅红细描边

fn royal_blue_shadow() -> Shadow {
    Shadow {
        offset: [0, 7],
        blur: 18,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(96, 165, 250, 86),
    }
}

fn soft_red_shadow() -> Shadow {
    Shadow {
        offset: [0, 6],
        blur: 16,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(248, 113, 128, 86),
    }
}

fn dock_upward_shadow() -> Shadow {
    Shadow {
        offset: [0, -4],
        blur: 22,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(52, 52, 96, 14),
    }
}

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
            scan_include_downloads: false,
            desktop_filter: DesktopFilter::All,
            desktop_search: String::new(),
            extract_category: "本地软件提取".to_string(),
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
            conflict_guard_modal: None,
            last_pos_check: None,
            exit_saved: false,
            last_report_path: None,
            cached_disk_free: None,
            last_disk_check: None,
            show_logs: false,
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
        self.desktop_scan_target_frac = 0.02;
        self.desktop_scan_display_frac = 0.0;
        self.desktop_scan_detail = "正在准备扫描桌面...".to_string();
        self.desktop_scan_started_at = Some(Instant::now());
        self.toast_msg = Some("正在扫描桌面...".to_string());

        thread::spawn(move || {
            let tx_prog = tx.clone();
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
            let new_dir = dir.display().to_string();
            self.install_dir = new_dir.clone();
            self.auto_save_config();
            self.refresh_disk_free(true);
            self.toast_msg = Some(format!("安装目录已更改为 {}", new_dir));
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

        let mut pkg_scan_done = false;
        if let Some(rx) = &self.pkg_scan_rx {
            while let Ok((gen, ev)) = rx.try_recv() {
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
                            .filter(|i| matches!(i.install_relation, InstallRelation::CanUpgrade))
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
                            let mut new_keys: HashSet<&str> = HashSet::with_capacity(total);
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
        }
        if pkg_scan_done {
            self.pkg_scan_rx = None;
        }

        let mut desktop_scan_done = false;
        if let Some(rx) = &self.desktop_scan_rx {
            while let Ok((gen, ev)) = rx.try_recv() {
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
                        let inst_cnt = list.iter().filter(|i| i.kind.is_direct_installer()).count();
                        let lnk_cnt = count.saturating_sub(inst_cnt);
                        self.desktop_items = list;
                        self.desktop_scan_target_frac = 1.0;
                        self.desktop_scan_display_frac = 1.0;
                        self.desktop_scan_detail.clear();
                        self.desktop_scan_started_at = None;
                        self.toast_msg =
                            Some(format!("发现 {} 原安装包 · {} 桌面软件", inst_cnt, lnk_cnt));
                        new_logs.push(format!(
                            "桌面扫描完成：发现 {} 个原安装包，{} 个快捷方式软件",
                            inst_cnt, lnk_cnt
                        ));
                        desktop_scan_done = true;
                    }
                }
            }
        }
        if desktop_scan_done {
            self.desktop_scan_rx = None;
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
                                item.installed_version = item.version.clone();
                                item.installed_source = Some(format!(
                                    "本次已安装至 {}",
                                    self.install_dir
                                ));
                                item.install_relation = crate::model::compute_install_relation(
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
                            title: "本地软件提取完成！".to_string(),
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

impl InstallerApp {
    fn render_topbar(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        ui.horizontal(|ui| {
            // 左侧品牌区（与左栏对齐）
            ui.add(egui::Image::new((
                self.panda_avatar.id(),
                Vec2::splat(30.0),
            )));
            ui.add_space(6.0);
            ui.label(RichText::new("熊猫装机盒").size(15.5).strong().color(UI_INK));
            ui.label(
                RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                    .size(11.0)
                    .color(UI_MUTED),
            );

            ui.add_space(28.0);

            // 中左：标志性极简圆角药丸搜索框（1px 淡灰描边 + 纯白底）
            let search_w = (ui.available_width() * 0.34).clamp(180.0, 290.0);
            egui::Frame::NONE
                .fill(UI_WHITE)
                .corner_radius(CornerRadius::same(99))
                .stroke(Stroke::new(1.0_f32, UI_BORDER))
                .inner_margin(Margin::symmetric(14, 6))
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .frame(false)
                            .hint_text(RichText::new("搜索软件包名称或文件名...").color(UI_MUTED))
                            .text_color(UI_INK)
                            .font(egui::FontId::proportional(13.0))
                            .desired_width(search_w),
                    );
                });

            // 最右侧：醒目的橙色「本地软件提取」独立弹窗入口在最右上角，其左侧为「重新扫描」「安装到」
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(!is_busy, |ui| {
                    let extract_label = if self.desktop_scanned_once {
                        format!("本地软件提取 ({})", self.desktop_items.len())
                    } else {
                        "本地软件提取".to_string()
                    };
                    if top_extract_action_btn(ui, &extract_label, self.show_extract_modal)
                        .on_hover_text("打开独立提取窗口：从本机桌面收集安装包或打包已装软件到 packages 目录")
                        .clicked()
                    {
                        self.show_extract_modal = true;
                        if !self.desktop_scanned_once {
                            self.trigger_desktop_scan();
                        }
                    }

                    ui.add_space(10.0);

                    if subtle_text_btn(ui, "重新扫描")
                        .on_hover_text("重新扫描当前软件包目录中的安装包、版本号与本机已安装状态")
                        .clicked()
                    {
                        self.rescan_packages_with_modal();
                    }
                    ui.add_space(6.0);
                    let dir_btn_label = format!("安装到: {}", self.install_dir);
                    let dir_btn = egui::Button::new(
                        RichText::new(dir_btn_label)
                            .size(12.0)
                            .color(UI_INK),
                    )
                    .fill(UI_SURFACE_SUBTLE)
                    .stroke(Stroke::new(1.0_f32, UI_BORDER))
                    .corner_radius(CornerRadius::same(99));
                    if ui
                        .add(dir_btn)
                        .on_hover_text(format!(
                            "点击更改软件默认安装目录\n当前目标位置：{}",
                            self.install_dir
                        ))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.pick_install_dir();
                    }
                });
            });
        });
    }

    /// 主界面顶部两行极简控制条（第1行：全部 / 可安装 / 已安装 + 快捷勾选；第2行：极简圆点选项开关）
    fn render_top_filter_and_options(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        // 第 1 行：分类/筛选（皇室蓝蓝光激活条）+ 右侧快捷选择
        ui.horizontal(|ui| {
            // 单次遍历汇总各状态与子目录分组数量，避免每帧重复克隆与多轮扫描
            let total_cnt = self.items.len();
            let mut installed_cnt = 0usize;
            let mut folder_counts: BTreeMap<String, usize> = BTreeMap::new();
            for item in &self.items {
                if item.installed_locally {
                    installed_cnt += 1;
                }
                if item.category != "默认"
                    && item.category != "桌面提取"
                    && item.category != "本地软件提取"
                {
                    *folder_counts.entry(item.category.clone()).or_insert(0) += 1;
                }
            }
            let installable_cnt = total_cnt.saturating_sub(installed_cnt);

            for (cat, count, tip) in [
                ("全部", total_cnt, "显示软件包目录中的全部安装包"),
                ("可安装", installable_cnt, "本机尚未安装，可直接一键安装的软件包"),
                ("已安装", installed_cnt, "软件包与本机已安装软件重合的项目"),
            ] {
                let active = self.selected_category == cat;
                if top_cat_pill(ui, &format!("{} ({})", cat, count), active)
                    .on_hover_text(tip)
                    .clicked()
                {
                    self.selected_category = cat.to_string();
                }
                ui.add_space(4.0);
            }

            if !folder_counts.is_empty() {
                ui.add_space(4.0);
                let (sep_rect, _) =
                    ui.allocate_exact_size(Vec2::new(1.0, 16.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(sep_rect, CornerRadius::ZERO, UI_BORDER);
                ui.add_space(6.0);

                for (cat, count) in folder_counts {
                    let active = self.selected_category == cat;
                    if top_cat_pill(ui, &format!("分组·{} ({})", cat, count), active).clicked() {
                        self.selected_category = cat;
                    }
                    ui.add_space(4.0);
                }
            }

            if let Some(ref msg) = self.toast_msg {
                ui.add_space(10.0);
                ui.label(RichText::new(msg).size(12.0).color(UI_BLUE));
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(!is_busy, |ui| {
                    let visible_keys: HashSet<String> = self
                        .items
                        .iter()
                        .filter(|i| self.item_matches_current_filter(i))
                        .map(|i| i.rel_path.clone())
                        .collect();

                    if subtle_text_btn(ui, "全不选")
                        .on_hover_text("取消当前筛选列表中的所有勾选")
                        .clicked()
                    {
                        for i in &mut self.items {
                            if visible_keys.contains(&i.rel_path) {
                                i.selected = false;
                            }
                        }
                    }
                    if subtle_text_btn(ui, "仅选可装")
                        .on_hover_text("仅勾选当前筛选列表中尚未安装的软件")
                        .clicked()
                    {
                        for i in &mut self.items {
                            if visible_keys.contains(&i.rel_path) {
                                i.selected = !i.installed_locally;
                            }
                        }
                    }
                    if subtle_text_btn(ui, "全选")
                        .on_hover_text("全选当前筛选列表中的所有软件")
                        .clicked()
                    {
                        for i in &mut self.items {
                            if visible_keys.contains(&i.rel_path) {
                                i.selected = true;
                            }
                        }
                    }
                    let missing_ver_cnt = self
                        .items
                        .iter()
                        .filter(|i| i.filename_missing_version())
                        .count();
                    if missing_ver_cnt > 0 {
                        ui.add_space(4.0);
                        if top_soft_action(ui, &format!("补全版本号 ({})", missing_ver_cnt))
                            .clicked()
                        {
                            let (renamed, renamed_pairs, rename_logs) =
                                rename_packages_with_versions(&self.items);
                            for l in rename_logs {
                                self.push_log(l);
                            }
                            if renamed > 0 {
                                // 先原地同步 rel_path 并写入 apps.toml，保证手写静默参数与勾选状态不因重命名丢失
                                let rename_map: HashMap<String, String> =
                                    renamed_pairs.into_iter().collect();
                                for it in &mut self.items {
                                    if let Some(new_rel) = rename_map.get(&it.rel_path) {
                                        it.rel_path = new_rel.clone();
                                    }
                                }
                                self.auto_save_config();
                                self.trigger_packages_scan(false);
                                self.toast_msg =
                                    Some(format!("已补全 {} 个文件名版本号", renamed));
                            }
                        }
                    }
                });
            });
        });

        ui.add_space(8.0);

        // 第 2 行：极简无框圆点选项行（整齐排布在上方，干净清爽）
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!is_busy, |ui| {
                if inline_dot_toggle(ui, "自动写入路径", self.apply_install_dir)
                    .on_hover_text("自动向 Inno / NSIS / MSI 传入统一安装目录")
                    .clicked()
                {
                    self.apply_install_dir = !self.apply_install_dir;
                    self.auto_save_config();
                }
                ui.add_space(10.0);
                if inline_dot_toggle(ui, "ZIP 建快捷方式", self.create_shortcut_for_zip)
                    .on_hover_text("解压绿色包后自动批量生成桌面快捷方式")
                    .clicked()
                {
                    self.create_shortcut_for_zip = !self.create_shortcut_for_zip;
                    self.auto_save_config();
                }
                ui.add_space(10.0);
                if inline_dot_toggle(
                    ui,
                    &format!("并发解压 · {} 线程", self.zip_concurrency),
                    self.zip_concurrency > 1,
                )
                .on_hover_text(
                    "点击切换 ZIP 并发解压线程数（1~4；虚拟机推荐 2，NVMe 推荐 3~4）",
                )
                .clicked()
                {
                    self.zip_concurrency = (self.zip_concurrency % 4) + 1;
                    self.auto_save_config();
                }
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let pkg_label = format!("包仓库: {}", self.packages_dir.display());
                let resp = ui
                    .add(
                        egui::Label::new(
                            RichText::new(pkg_label)
                                .monospace()
                                .size(11.0)
                                .color(UI_MUTED),
                        )
                        .truncate()
                        .sense(egui::Sense::click()),
                    )
                    .on_hover_text("安装包来源目录（存放待装软件包的 packages 文件夹，点击打开）")
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if resp.clicked() {
                    let _ = Command::new(crate::model::win_system_exe("explorer.exe"))
                        .arg(&self.packages_dir)
                        .spawn();
                }
            });
        });

        ui.add_space(8.0);
        let line_rect = ui.available_rect_before_wrap();
        ui.painter().line_segment(
            [
                egui::pos2(line_rect.min.x, line_rect.min.y),
                egui::pos2(line_rect.max.x, line_rect.min.y),
            ],
            Stroke::new(1.0_f32, Color32::from_rgb(240, 241, 247)),
        );
    }

    fn render_install_list(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        if self.items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((
                        self.panda_avatar.id(),
                        Vec2::splat(64.0),
                    )));
                    ui.add_space(12.0);
                    ui.label(RichText::new("当前软件包目录为空").size(16.0).strong().color(UI_INK));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(self.packages_dir.display().to_string())
                            .monospace()
                            .size(12.0)
                            .color(UI_MUTED),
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
                    match active_cat.as_str() {
                        "全部" => {}
                        "可安装" if item.installed_locally => continue,
                        "已安装" if !item.installed_locally => continue,
                        "可安装" | "已安装" => {}
                        other if item.category != other => continue,
                        _ => {}
                    }
                    if !query_lower.is_empty()
                        && !item.name.to_lowercase().contains(&query_lower)
                        && !item.rel_path.to_lowercase().contains(&query_lower)
                    {
                        continue;
                    }

                    let is_active_blue = matches!(item.status, InstallStatus::Installing);
                    let is_failed = matches!(item.status, InstallStatus::Failed(_));

                    let (row_bg, row_stroke, row_shadow) = if is_active_blue {
                        (
                            UI_ACTIVE_ROW_BG,
                            Stroke::new(1.5_f32, UI_BLUE),
                            Shadow {
                                offset: [0, 4],
                                blur: 14,
                                spread: 0,
                                color: Color32::from_rgba_unmultiplied(96, 165, 250, 52),
                            },
                        )
                    } else if is_failed {
                        (
                            UI_CORAL_SOFT,
                            Stroke::new(1.0_f32, UI_CORAL_BORDER),
                            Shadow::NONE,
                        )
                    } else if item.selected {
                        (
                            UI_SELECTED_BG,
                            Stroke::new(1.0_f32, Color32::from_rgb(214, 229, 255)),
                            Shadow::NONE,
                        )
                    } else {
                        (UI_WHITE, Stroke::NONE, Shadow::NONE)
                    };

                    let title_col = UI_INK;
                    let meta_col = if is_active_blue { UI_SLATE } else { UI_MUTED };

                    let card_resp = egui::Frame::NONE
                        .fill(row_bg)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(row_stroke)
                        .shadow(row_shadow)
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_enabled(
                                    !is_busy,
                                    egui::Checkbox::new(&mut item.selected, ""),
                                );
                                ui.add_space(4.0);

                                // 圆角类型缩略图标（运行中转为实心浅蓝白字高亮，绝不发青发糊）
                                kind_thumb_badge(ui, &item.kind, is_active_blue);
                                ui.add_space(8.0);

                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(&item.name)
                                                .size(14.0)
                                                .strong()
                                                .color(title_col),
                                        )
                                        .on_hover_text(item.full_path.display().to_string());

                                        if let Some(ref ver) = item.version {
                                            ui.label(
                                                RichText::new(format!("v{}", ver))
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(UI_BLUE_TEXT),
                                            );
                                        }
                                        if item.installed_locally && !is_active_blue {
                                            let (badge_text, bg, fg) = match item.install_relation {
                                                InstallRelation::CanUpgrade => (
                                                    match &item.installed_version {
                                                        Some(lv) => format!("可升级 (本机 v{})", lv),
                                                        None => "可升级".to_string(),
                                                    },
                                                    UI_BLUE_SOFT,
                                                    UI_BLUE_TEXT,
                                                ),
                                                InstallRelation::DowngradeRisk => (
                                                    match &item.installed_version {
                                                        Some(lv) => format!("⚠ 本机更新 v{}", lv),
                                                        None => "⚠ 降级风险".to_string(),
                                                    },
                                                    UI_CORAL_SOFT,
                                                    UI_CORAL_TEXT,
                                                ),
                                                InstallRelation::SameVersion => (
                                                    "本机已装同版".to_string(),
                                                    UI_CORAL_SOFT,
                                                    UI_CORAL_TEXT,
                                                ),
                                                _ => (
                                                    "本机已有".to_string(),
                                                    UI_CORAL_SOFT,
                                                    UI_CORAL_TEXT,
                                                ),
                                            };
                                            let tip = item
                                                .installed_source
                                                .as_deref()
                                                .unwrap_or("检测到本机已安装该软件");
                                            let badge_resp =
                                                egui::Frame::NONE
                                                    .fill(bg)
                                                    .corner_radius(CornerRadius::same(99))
                                                    .inner_margin(Margin::symmetric(8, 2))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(badge_text)
                                                                .size(10.5)
                                                                .strong()
                                                                .color(fg),
                                                        );
                                                    })
                                                    .response;
                                            badge_resp.on_hover_text(format!("检测依据：{}", tip));
                                        }
                                    });

                                    ui.add_space(2.0);
                                    let meta_line = if item.category == "默认" {
                                        format!("{}  ·  {}", item.kind.label(), item.size_display())
                                    } else {
                                        format!(
                                            "{}  ·  {}  ·  {}",
                                            item.category,
                                            item.kind.label(),
                                            item.size_display()
                                        )
                                    };
                                    ui.label(
                                        RichText::new(meta_line)
                                            .size(11.5)
                                            .color(meta_col),
                                    );

                                    if let InstallStatus::Failed(ref err) = item.status {
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(format!("失败原因：{}", err))
                                                .size(11.5)
                                                .strong()
                                                .color(UI_CORAL),
                                        );
                                    }
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        match &item.status {
                                            InstallStatus::Pending => {
                                                ui.label(
                                                    RichText::new("待安装")
                                                        .size(12.0)
                                                        .color(UI_MUTED),
                                                );
                                            }
                                            InstallStatus::Installing => {
                                                if let Some(ref handle) = self.worker {
                                                    if inline_coral_pill_btn(ui, "跳过")
                                                        .on_hover_text("仅跳过此项，不影响其它并发解压任务")
                                                        .clicked()
                                                    {
                                                        if let Ok(mut set) =
                                                            handle.skip_targets.lock()
                                                        {
                                                            set.insert(item.rel_path.clone());
                                                        }
                                                    }
                                                    ui.add_space(6.0);
                                                }
                                                soft_badge(ui, "安装中", UI_BLUE, UI_WHITE);
                                            }
                                            InstallStatus::Success => {
                                                soft_badge(ui, "已完成", UI_BLUE_SOFT, UI_BLUE_TEXT);
                                            }
                                            InstallStatus::Skipped => {
                                                soft_badge(ui, "已跳过", UI_CORAL_SOFT, UI_CORAL_TEXT);
                                            }
                                            InstallStatus::Failed(err) => {
                                                soft_badge(ui, "失败", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                                    .on_hover_text(err);
                                            }
                                        }

                                        ui.add_space(12.0);

                                        // 固定 26px 纤细纯白圆角静默参数槽（杜绝被行高撑胖或禁用发灰发青）
                                        let slot_stroke = if is_active_blue {
                                            Stroke::new(1.0_f32, Color32::from_rgb(191, 219, 254))
                                        } else {
                                            Stroke::new(1.0_f32, UI_BORDER)
                                        };
                                        if is_busy {
                                            let (slot_rect, _) = ui.allocate_exact_size(
                                                Vec2::new(148.0, 26.0),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().rect_filled(
                                                slot_rect,
                                                CornerRadius::same(99),
                                                UI_WHITE,
                                            );
                                            ui.painter().rect_stroke(
                                                slot_rect,
                                                CornerRadius::same(99),
                                                slot_stroke,
                                                egui::StrokeKind::Inside,
                                            );
                                            let (disp, col) = if item.silent_args.trim().is_empty() {
                                                ("静默参数（留空=手动）", UI_MUTED)
                                            } else {
                                                (item.silent_args.as_str(), UI_INK)
                                            };
                                            let clipped = ui
                                                .painter()
                                                .with_clip_rect(slot_rect.shrink2(Vec2::new(10.0, 2.0)));
                                            clipped.text(
                                                egui::pos2(slot_rect.min.x + 11.0, slot_rect.center().y),
                                                egui::Align2::LEFT_CENTER,
                                                disp,
                                                egui::FontId::monospace(11.0),
                                                col,
                                            );
                                        } else {
                                            ui.allocate_ui_with_layout(
                                                Vec2::new(148.0, 26.0),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    egui::Frame::NONE
                                                        .fill(UI_WHITE)
                                                        .corner_radius(CornerRadius::same(99))
                                                        .stroke(slot_stroke)
                                                        .inner_margin(Margin::symmetric(10, 4))
                                                        .show(ui, |ui| {
                                                            ui.add(
                                                                egui::TextEdit::singleline(
                                                                    &mut item.silent_args,
                                                                )
                                                                .frame(false)
                                                                .text_color(UI_SLATE)
                                                                .hint_text(
                                                                    RichText::new(
                                                                        "静默参数（留空=手动）",
                                                                    )
                                                                    .color(UI_MUTED),
                                                                )
                                                                .font(egui::FontId::monospace(11.0))
                                                                .desired_width(126.0),
                                                            );
                                                        });
                                                },
                                            );
                                        }
                                    },
                                );
                            });
                        });

                    if is_active_blue {
                        let r = card_resp.response.rect;
                        let accent = egui::Rect::from_min_max(
                            egui::pos2(r.min.x + 2.0, r.min.y + 8.0),
                            egui::pos2(r.min.x + 5.5, r.max.y - 8.0),
                        );
                        ui.painter()
                            .rect_filled(accent, CornerRadius::same(99), UI_BLUE_HOVER);
                    }

                    // 极淡行间呼吸缝隙与微弱底线（未选中且非蓝卡时）
                    if !is_active_blue && !item.selected && !is_failed {
                        let rect = ui.available_rect_before_wrap();
                        ui.painter().line_segment(
                            [
                                egui::pos2(rect.min.x + 14.0, rect.min.y),
                                egui::pos2(rect.max.x - 14.0, rect.min.y),
                            ],
                            Stroke::new(1.0_f32, Color32::from_rgb(243, 245, 249)),
                        );
                    }
                    ui.add_space(4.0);
                }
            });
    }

    fn render_desktop_extract_list(&mut self, ui: &mut egui::Ui, is_busy: bool) {
        if self.desktop_scan_rx.is_some() {
            // 在解析 .lnk 快捷方式的短暂等待期轻微平滑推进（上限 0.30，不越过真实进度阶段）
            let mut effective_target = self.desktop_scan_target_frac;
            if effective_target < 0.31 {
                if let Some(started) = self.desktop_scan_started_at {
                    let elapsed = started.elapsed().as_secs_f32();
                    let gentle_creep = (0.04 + elapsed * 0.14).min(0.30);
                    effective_target = effective_target.max(gentle_creep);
                }
            }
            let diff = effective_target - self.desktop_scan_display_frac;
            if diff > 0.001 {
                self.desktop_scan_display_frac =
                    (self.desktop_scan_display_frac + (diff * 0.22).max(0.004)).min(effective_target);
            }
            let bar_frac = self.desktop_scan_display_frac.clamp(0.0, 0.99);
            let detail_text = if self.desktop_scan_detail.is_empty() {
                "正在扫描桌面软件与安装包...".to_string()
            } else {
                self.desktop_scan_detail.clone()
            };

            ui.centered_and_justified(|ui| {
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
                            .color(UI_INK),
                    );
                    ui.add_space(14.0);
                    player_progress_bar(ui, bar_frac, 360.0, &detail_text, true);
                });
            });
            return;
        }

        if self.desktop_items.is_empty() {
            ui.centered_and_justified(|ui| {
                ui.label(
                    RichText::new("桌面上没有发现可提取的安装包或快捷方式")
                        .size(14.0)
                        .color(UI_MUTED),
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
                        DesktopFilter::ExtractableOnly
                            if matches!(
                                item.status,
                                ExtractStatus::AlreadyExists | ExtractStatus::Done
                            ) =>
                        {
                            continue
                        }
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

                    let is_active_blue = matches!(item.status, ExtractStatus::Extracting);
                    let is_failed = matches!(item.status, ExtractStatus::Failed(_));

                    let (row_bg, row_stroke, row_shadow) = if is_active_blue {
                        (
                            UI_ACTIVE_ROW_BG,
                            Stroke::new(1.5_f32, UI_BLUE),
                            Shadow {
                                offset: [0, 4],
                                blur: 14,
                                spread: 0,
                                color: Color32::from_rgba_unmultiplied(96, 165, 250, 52),
                            },
                        )
                    } else if is_failed {
                        (
                            UI_CORAL_SOFT,
                            Stroke::new(1.0_f32, UI_CORAL_BORDER),
                            Shadow::NONE,
                        )
                    } else if item.selected {
                        (
                            UI_SELECTED_BG,
                            Stroke::new(1.0_f32, Color32::from_rgb(214, 229, 255)),
                            Shadow::NONE,
                        )
                    } else {
                        (UI_WHITE, Stroke::NONE, Shadow::NONE)
                    };

                    let title_col = UI_INK;
                    let meta_col = if is_active_blue { UI_SLATE } else { UI_MUTED };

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

                    let card_resp = egui::Frame::NONE
                        .fill(row_bg)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(row_stroke)
                        .shadow(row_shadow)
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add_enabled(
                                    !is_busy,
                                    egui::Checkbox::new(&mut item.selected, ""),
                                );
                                ui.add_space(4.0);

                                let (badge_txt, badge_bg, badge_fg) = if is_active_blue {
                                    (
                                        if item.kind.is_direct_installer() {
                                            "PKG"
                                        } else {
                                            "LNK"
                                        },
                                        UI_BLUE,
                                        UI_WHITE,
                                    )
                                } else if item.kind.is_direct_installer() {
                                    ("PKG", UI_BLUE_SOFT, UI_BLUE_TEXT)
                                } else {
                                    ("LNK", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                };
                                mini_thumb(ui, badge_txt, badge_bg, badge_fg);
                                ui.add_space(8.0);

                                ui.vertical(|ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(&item.name)
                                                .size(14.0)
                                                .strong()
                                                .color(title_col),
                                        )
                                        .on_hover_text(&hover_detail);

                                        if let Some(ref ver) = item.version {
                                            ui.label(
                                                RichText::new(format!("v{}", ver))
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(UI_BLUE_TEXT),
                                            );
                                        }
                                    });

                                    ui.add_space(2.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "{}  ·  {}  ·  {}  ->  {}",
                                                item.source_location,
                                                item.kind.badge_label(),
                                                item.size_display(),
                                                item.output_filename()
                                            ))
                                            .size(11.5)
                                            .color(meta_col),
                                        )
                                        .on_hover_text(&hover_detail);

                                        if let Some(warn) = &item.warning {
                                            ui.label(
                                                RichText::new(format!("· {}", warn))
                                                    .size(11.5)
                                                    .color(UI_CORAL_TEXT),
                                            );
                                        }
                                    });

                                    if let ExtractStatus::Failed(ref err) = item.status {
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(format!("失败原因：{}", err))
                                                .size(11.5)
                                                .strong()
                                                .color(UI_CORAL_TEXT),
                                        );
                                    }
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| match &item.status {
                                        ExtractStatus::Pending => {
                                            soft_badge(ui, "可提取", UI_BLUE_SOFT, UI_BLUE_TEXT);
                                        }
                                        ExtractStatus::AlreadyExists => {
                                            soft_badge(ui, "已有", UI_CORAL_SOFT, UI_CORAL_TEXT);
                                        }
                                        ExtractStatus::Extracting => {
                                            soft_badge(ui, "提取中", UI_BLUE, UI_WHITE);
                                        }
                                        ExtractStatus::Done => {
                                            soft_badge(ui, "已提取", UI_BLUE_SOFT, UI_BLUE_TEXT);
                                        }
                                        ExtractStatus::Skipped => {
                                            soft_badge(ui, "已取消", UI_SURFACE_SUBTLE, UI_MUTED);
                                        }
                                        ExtractStatus::Failed(err) => {
                                            soft_badge(ui, "失败", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                                .on_hover_text(err);
                                        }
                                    },
                                );
                            });
                        });

                    if is_active_blue {
                        let r = card_resp.response.rect;
                        let accent = egui::Rect::from_min_max(
                            egui::pos2(r.min.x + 2.0, r.min.y + 8.0),
                            egui::pos2(r.min.x + 5.5, r.max.y - 8.0),
                        );
                        ui.painter()
                            .rect_filled(accent, CornerRadius::same(99), UI_BLUE_HOVER);
                    }

                    if !is_active_blue && !item.selected && !is_failed {
                        let rect = ui.available_rect_before_wrap();
                        ui.painter().line_segment(
                            [
                                egui::pos2(rect.min.x + 14.0, rect.min.y),
                                egui::pos2(rect.max.x - 14.0, rect.min.y),
                            ],
                            Stroke::new(1.0_f32, Color32::from_rgb(243, 245, 249)),
                        );
                    }
                    ui.add_space(4.0);
                }
            });
    }

    /// 底部播放器风格装机操作条：左目标盘信息 + 中皇室蓝按钮与极细进度时间轴 + 右报告与日志
    fn render_install_bottom_bar(&mut self, ui: &mut egui::Ui) {
        let is_running = self.worker.is_some();
        let selected_count = self.items.iter().filter(|i| i.selected).count();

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

        ui.horizontal(|ui| {
            // 左侧：目标盘符与剩余空间（类似播放器左下角当前曲目+歌手）
            let mut pick_clicked = false;
            ui.add_enabled_ui(!is_running, |ui| {
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(178.0, 34.0), egui::Sense::click());
                if resp.hovered() {
                    ui.painter()
                        .rect_filled(rect, CornerRadius::same(8), UI_SURFACE_SUBTLE);
                }
                let clipped = ui.painter().with_clip_rect(rect.shrink2(Vec2::new(4.0, 0.0)));
                let dot_col = if disk_low { UI_CORAL } else { UI_BLUE };
                clipped.circle_filled(
                    egui::pos2(rect.min.x + 10.0, rect.center().y),
                    4.0,
                    dot_col,
                );
                clipped.text(
                    egui::pos2(rect.min.x + 22.0, rect.min.y + 9.0),
                    egui::Align2::LEFT_CENTER,
                    &self.install_dir,
                    egui::FontId::proportional(12.5),
                    UI_INK,
                );
                let sub = match self.cached_disk_free {
                    Some(avail) if disk_low => format!(
                        "空间紧张 · 剩 {}",
                        crate::model::format_bytes_human(avail)
                    ),
                    Some(avail) => format!("剩余 {}", crate::model::format_bytes_human(avail)),
                    None => "点击更换安装位置".to_string(),
                };
                clipped.text(
                    egui::pos2(rect.min.x + 22.0, rect.min.y + 25.0),
                    egui::Align2::LEFT_CENTER,
                    sub,
                    egui::FontId::proportional(11.0),
                    if disk_low { UI_CORAL } else { UI_MUTED },
                );
                if resp
                    .on_hover_text("点击切换软件默认安装目录")
                    .clicked()
                {
                    pick_clicked = true;
                }
            });
            if pick_clicked {
                self.pick_install_dir();
            }

            ui.add_space(12.0);

            // 中间：皇室蓝蓝光浮起主按钮 + 播放器风格极细时间轴进度条
            if !is_running {
                let enabled = selected_count > 0 && !self.is_busy();
                if royal_primary_btn(
                    ui,
                    &format!("一键安装 ({})", selected_count),
                    enabled,
                )
                .clicked()
                {
                    self.start_install();
                }
            } else if let Some(handle) = &self.worker {
                if subtle_border_btn(ui, "跳过安装器")
                    .on_hover_text("仅跳过当前阻塞的 EXE/MSI 安装程序，不影响并行解压中的 ZIP；如需跳过单个 ZIP 请点该行右侧「跳过」")
                    .clicked()
                {
                    handle.skip_gen.fetch_add(1, Ordering::SeqCst);
                }
                if danger_btn(ui, "停止").clicked() {
                    handle.stop_all.store(true, Ordering::SeqCst);
                }
            }

            ui.add_space(16.0);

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
                        "并行 {} 项  ·  {} / {}",
                        active_now, self.completed_count, self.total_to_install
                    )
                } else {
                    format!("{} / {}", self.completed_count, self.total_to_install)
                }
            } else if self.total_to_install > 0 {
                format!("已完成 {} / {}", self.completed_count, self.total_to_install)
            } else {
                format!("共 {} 项  ·  已选 {} 项", self.items.len(), selected_count)
            };

            let bar_w = (ui.available_width() - 175.0).max(120.0);
            player_progress_bar(ui, progress, bar_w, &text, is_running);

            // 右侧：报告与日志开关
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let t = if self.show_logs { "收起日志" } else { "日志" };
                if subtle_text_btn(ui, t).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if let Some(ref rp) = self.last_report_path {
                    if subtle_text_btn(ui, "排查报告")
                        .on_hover_text(format!("打开独立排查报告: {}", rp.display()))
                        .clicked()
                    {
                        let _ = Command::new(crate::model::win_system_exe(r"System32\notepad.exe"))
                            .arg(rp)
                            .spawn();
                    }
                }
                if self.show_logs && subtle_text_btn(ui, "清空").clicked() {
                    self.logs.clear();
                }
            });
        });
    }

    fn render_extract_bottom_bar(&mut self, ui: &mut egui::Ui) {
        let is_extracting = self.extract_worker.is_some();
        let selected_count = self.desktop_items.iter().filter(|i| i.selected).count();

        ui.horizontal(|ui| {
            // 左侧目标目录预览
            ui.vertical(|ui| {
                ui.label(RichText::new("提取入库").size(12.5).strong().color(UI_INK));
                let dest = if self.extract_category.trim().is_empty() {
                    "packages/ 根目录".to_string()
                } else {
                    format!("packages/{}", self.extract_category.trim())
                };
                ui.label(RichText::new(dest).size(11.0).color(UI_MUTED));
            });

            ui.add_space(18.0);

            if !is_extracting {
                let enabled = selected_count > 0 && !self.is_busy();
                if royal_primary_btn(
                    ui,
                    &format!("提取到软件包 ({})", selected_count),
                    enabled,
                )
                .clicked()
                {
                    self.start_extract();
                }
            } else if let Some(handle) = &self.extract_worker {
                if danger_btn(ui, "停止提取").clicked() {
                    handle.stop_all.store(true, Ordering::SeqCst);
                }
            }

            ui.add_space(16.0);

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

            let bar_w = (ui.available_width() - 135.0).max(120.0);
            player_progress_bar(ui, progress, bar_w, &text, is_extracting);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let t = if self.show_logs { "收起日志" } else { "日志" };
                if subtle_text_btn(ui, t).clicked() {
                    self.show_logs = !self.show_logs;
                }
                if self.show_logs && subtle_text_btn(ui, "清空").clicked() {
                    self.logs.clear();
                }
            });
        });
    }

    /// 独立的「本地软件提取」大弹窗（点击右上角橙色按钮打开，关闭即回到主装机界面，彻底不混淆）
    fn render_extract_modal(&mut self, ctx: &egui::Context, is_busy: bool) {
        if !self.show_extract_modal {
            return;
        }

        let is_extracting = self.extract_worker.is_some();
        let has_top_modal = self.completion_modal.is_some()
            || self.rescan_modal.is_some()
            || self.conflict_guard_modal.is_some();
        let mut close_now = false;

        if !is_extracting && !has_top_modal && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close_now = true;
        }

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("extract_modal_backdrop"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(20, 28, 46, 88),
                );
                if resp.clicked() && !is_extracting && !has_top_modal {
                    close_now = true;
                }
            });

        let modal_w = (screen.width() * 0.88)
            .clamp(620.0, 1080.0)
            .min((screen.width() - 32.0).max(400.0));
        let modal_h = (screen.height() * 0.84)
            .clamp(420.0, 740.0)
            .min((screen.height() - 32.0).max(320.0));

        egui::Window::new("extract_modal_window")
            .order(egui::Order::Foreground)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, modal_h))
            .frame(
                egui::Frame::NONE
                    .fill(UI_WHITE)
                    .corner_radius(CornerRadius::same(16))
                    .stroke(Stroke::new(1.0_f32, UI_BORDER))
                    .shadow(Shadow {
                        offset: [0, 18],
                        blur: 44,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(20, 28, 52, 46),
                    })
                    .inner_margin(Margin::symmetric(24, 18)),
            )
            .show(ctx, |ui| {
                ui.add_enabled_ui(!has_top_modal, |ui| {
                    // 1. 弹窗顶栏：标题 + 搜索框 + 重新扫描 + 关闭按钮
                    ui.horizontal(|ui| {
                        soft_badge(ui, "辅助工具", UI_CORAL_SOFT, UI_CORAL_TEXT);
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("本地软件提取")
                                .size(16.0)
                                .strong()
                                .color(UI_INK),
                        );
                        ui.label(
                            RichText::new("从本机桌面收集安装包或绿色软件入库")
                                .size(12.0)
                                .color(UI_MUTED),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(!is_extracting, |ui| {
                                if subtle_border_btn(ui, "关闭").clicked() {
                                    close_now = true;
                                }
                            });
                            ui.add_space(6.0);
                            ui.add_enabled_ui(!is_busy && self.desktop_scan_rx.is_none(), |ui| {
                                if subtle_text_btn(ui, "重新扫描")
                                    .on_hover_text("重新扫描桌面上的安装包与软件快捷方式")
                                    .clicked()
                                {
                                    self.trigger_desktop_scan();
                                }
                            });
                            ui.add_space(8.0);
                            egui::Frame::NONE
                                .fill(UI_WHITE)
                                .corner_radius(CornerRadius::same(99))
                                .stroke(Stroke::new(1.0_f32, UI_BORDER))
                                .inner_margin(Margin::symmetric(12, 5))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.desktop_search)
                                            .frame(false)
                                            .hint_text(
                                                RichText::new("搜索桌面安装包或应用...")
                                                    .color(UI_MUTED),
                                            )
                                            .text_color(UI_INK)
                                            .font(egui::FontId::proportional(12.5))
                                            .desired_width(180.0),
                                    );
                                });
                        });
                    });

                    ui.add_space(12.0);

                    // 2. 筛选标签行 + 快捷选择
                    let total_cnt = self.desktop_items.len();
                    let extractable_cnt = self
                        .desktop_items
                        .iter()
                        .filter(|i| {
                            !matches!(
                                i.status,
                                ExtractStatus::AlreadyExists | ExtractStatus::Done
                            )
                        })
                        .count();
                    let inst_cnt = self
                        .desktop_items
                        .iter()
                        .filter(|i| i.kind.is_direct_installer())
                        .count();
                    let sc_cnt = total_cnt.saturating_sub(inst_cnt);

                    ui.horizontal(|ui| {
                        for (flt, label) in [
                            (DesktopFilter::All, format!("全部 ({})", total_cnt)),
                            (
                                DesktopFilter::ExtractableOnly,
                                format!("可提取 ({})", extractable_cnt),
                            ),
                            (DesktopFilter::InstallersOnly, format!("原安装包 ({})", inst_cnt)),
                            (DesktopFilter::ShortcutsOnly, format!("桌面软件 ({})", sc_cnt)),
                        ] {
                            if top_cat_pill(ui, &label, self.desktop_filter == flt).clicked() {
                                self.desktop_filter = flt;
                            }
                            ui.add_space(4.0);
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.add_enabled_ui(!is_busy, |ui| {
                                let visible_ids: HashSet<String> = self
                                    .desktop_items
                                    .iter()
                                    .filter(|i| self.desktop_item_matches_current_filter(i))
                                    .map(|i| i.id.clone())
                                    .collect();
                                if subtle_text_btn(ui, "全不选").clicked() {
                                    for i in &mut self.desktop_items {
                                        if visible_ids.contains(&i.id) {
                                            i.selected = false;
                                        }
                                    }
                                }
                                if subtle_text_btn(ui, "全选原包").clicked() {
                                    for i in &mut self.desktop_items {
                                        if visible_ids.contains(&i.id)
                                            && i.kind.is_direct_installer()
                                            && !matches!(i.status, ExtractStatus::AlreadyExists)
                                        {
                                            i.selected = true;
                                        }
                                    }
                                }
                                if subtle_text_btn(ui, "全选可提").clicked() {
                                    for i in &mut self.desktop_items {
                                        if visible_ids.contains(&i.id)
                                            && !matches!(
                                                i.status,
                                                ExtractStatus::AlreadyExists | ExtractStatus::Done
                                            )
                                        {
                                            i.selected = true;
                                        }
                                    }
                                }
                            });
                        });
                    });

                    ui.add_space(8.0);

                    // 3. 扫描范围与打包选项行
                    ui.horizontal_wrapped(|ui| {
                        ui.add_enabled_ui(!is_busy && self.desktop_scan_rx.is_none(), |ui| {
                            let mut need_rescan = false;
                            if inline_dot_toggle(ui, "桌面安装包", self.scan_include_installers)
                                .clicked()
                            {
                                self.scan_include_installers = !self.scan_include_installers;
                                need_rescan = true;
                            }
                            ui.add_space(8.0);
                            if inline_dot_toggle(ui, "桌面软件(.lnk)", self.scan_include_shortcuts)
                                .clicked()
                            {
                                self.scan_include_shortcuts = !self.scan_include_shortcuts;
                                need_rescan = true;
                            }
                            ui.add_space(8.0);
                            if inline_dot_toggle(ui, "含下载目录", self.scan_include_downloads)
                                .clicked()
                            {
                                self.scan_include_downloads = !self.scan_include_downloads;
                                need_rescan = true;
                            }
                            if need_rescan {
                                self.trigger_desktop_scan();
                            }
                        });

                        ui.add_space(12.0);

                        ui.add_enabled_ui(!is_busy, |ui| {
                            if inline_dot_toggle(
                                ui,
                                if self.fast_pack_store {
                                    "极速归档"
                                } else {
                                    "省空间压缩"
                                },
                                self.fast_pack_store,
                            )
                            .clicked()
                            {
                                self.fast_pack_store = !self.fast_pack_store;
                            }
                            ui.add_space(8.0);
                            if inline_dot_toggle(
                                ui,
                                if self.move_instead_of_copy {
                                    "原包: 移动"
                                } else {
                                    "原包: 复制"
                                },
                                self.move_instead_of_copy,
                            )
                            .clicked()
                            {
                                self.move_instead_of_copy = !self.move_instead_of_copy;
                            }
                            ui.add_space(10.0);
                            ui.label(RichText::new("入库分类:").size(12.0).color(UI_MUTED));
                            egui::Frame::NONE
                                .fill(UI_WHITE)
                                .corner_radius(CornerRadius::same(99))
                                .stroke(Stroke::new(1.0_f32, UI_BORDER))
                                .inner_margin(Margin::symmetric(10, 3))
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.extract_category)
                                            .frame(false)
                                            .hint_text(RichText::new("留空放根目录").color(UI_MUTED))
                                            .text_color(UI_INK)
                                            .font(egui::FontId::proportional(11.5))
                                            .desired_width(82.0),
                                    );
                                });
                        });
                    });

                    ui.add_space(8.0);
                    let top_sep = ui.available_rect_before_wrap();
                    ui.painter().line_segment(
                        [
                            egui::pos2(top_sep.min.x, top_sep.min.y),
                            egui::pos2(top_sep.max.x, top_sep.min.y),
                        ],
                        Stroke::new(1.0_f32, Color32::from_rgb(240, 241, 247)),
                    );
                    ui.add_space(8.0);

                    // 4. 中间可滚动列表区（给底部操作栏预留固定高度）
                    let footer_reserve = 58.0;
                    let list_h = (ui.available_height() - footer_reserve).max(160.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), list_h),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            self.render_desktop_extract_list(ui, is_busy);
                        },
                    );

                    ui.add_space(8.0);
                    let bot_sep = ui.available_rect_before_wrap();
                    ui.painter().line_segment(
                        [
                            egui::pos2(bot_sep.min.x, bot_sep.min.y),
                            egui::pos2(bot_sep.max.x, bot_sep.min.y),
                        ],
                        Stroke::new(1.0_f32, Color32::from_rgb(240, 241, 247)),
                    );
                    ui.add_space(10.0);

                    // 5. 底部提取操作栏
                    self.render_extract_bottom_bar(ui);
                });
            });

        if close_now {
            self.show_extract_modal = false;
        }
    }

    /// 「重新扫描」专属加载与扫描情况汇总弹窗（磨砂玻璃风格 + 浅蓝/浅红双色）
    fn render_rescan_modal(&mut self, ctx: &egui::Context) {
        if self.rescan_modal.is_none() {
            return;
        }

        // 先处理扫描中的平滑进度推进与阶段切换
        let mut promote_summary: Option<RescanSummary> = None;
        let is_scanning = matches!(self.rescan_modal, Some(RescanModalState::Scanning { .. }));
        if let Some(RescanModalState::Scanning {
            target_frac,
            display_frac,
            started_at,
            finished_pending,
            ..
        }) = &mut self.rescan_modal
        {
            let elapsed = started_at.elapsed().as_secs_f32();
            if finished_pending.is_some() {
                // 扫描已完成：用约 0.36s 丝滑跑满到 100%，既有清晰进度反馈又不拖慢操作
                let time_frac = (elapsed / 0.36).clamp(0.0, 1.0);
                let step_target = time_frac.max(*display_frac);
                *display_frac = (*display_frac + ((step_target - *display_frac) * 0.35).max(0.035))
                    .min(1.0);
                if *display_frac >= 0.995 && elapsed >= 0.34 {
                    promote_summary = finished_pending.take();
                }
            } else {
                let effective = target_frac.max((0.06 + elapsed * 0.35).min(0.88));
                let diff = effective - *display_frac;
                if diff > 0.001 {
                    *display_frac = (*display_frac + (diff * 0.25).max(0.01)).min(effective);
                }
            }
        }
        if let Some(summary) = promote_summary {
            self.rescan_modal = Some(RescanModalState::Summary(summary));
        }

        let Some(state_snapshot) = self.rescan_modal.clone() else {
            return;
        };

        let mut close_now = false;
        if !is_scanning
            && ctx.input(|i| i.key_pressed(egui::Key::Escape) || i.key_pressed(egui::Key::Enter))
        {
            close_now = true;
        }

        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("rescan_modal_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(24, 34, 56, 76),
                );
                if resp.clicked() && !is_scanning {
                    close_now = true;
                }
            });

        let modal_frame = egui::Frame::NONE
            .fill(UI_WHITE)
            .corner_radius(CornerRadius::same(16))
            .stroke(Stroke::new(1.0_f32, UI_BORDER))
            .shadow(Shadow {
                offset: [0, 16],
                blur: 40,
                spread: 0,
                color: Color32::from_rgba_unmultiplied(20, 30, 60, 42),
            })
            .inner_margin(Margin::symmetric(26, 22));

        match state_snapshot {
            RescanModalState::Scanning {
                display_frac,
                detail,
                ..
            } => {
                egui::Window::new("rescan_modal_card")
                    .order(egui::Order::Tooltip)
                    .title_bar(false)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .fixed_size(Vec2::new(430.0, 210.0))
                    .frame(modal_frame)
                    .show(ctx, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add(egui::Image::new((
                                self.panda_avatar.id(),
                                Vec2::splat(48.0),
                            )));
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new("正在重新扫描软件包...")
                                    .size(16.5)
                                    .strong()
                                    .color(UI_INK),
                            );
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.packages_dir.display().to_string())
                                        .monospace()
                                        .size(11.0)
                                        .color(UI_MUTED),
                                )
                                .truncate(),
                            );
                            ui.add_space(16.0);
                            player_progress_bar(ui, display_frac, 360.0, &detail, true);
                        });
                    });
            }
            RescanModalState::Summary(s) => {
                let has_ver_hints = s.upgradable > 0 || s.downgrade_risk > 0;
                let modal_h = if has_ver_hints { 316.0 } else { 286.0 };

                egui::Window::new("rescan_modal_card")
                    .order(egui::Order::Tooltip)
                    .title_bar(false)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .fixed_size(Vec2::new(450.0, modal_h))
                    .frame(modal_frame)
                    .show(ctx, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add(egui::Image::new((
                                self.panda_avatar.id(),
                                Vec2::splat(46.0),
                            )));
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("重新扫描完成")
                                    .size(17.5)
                                    .strong()
                                    .color(UI_INK),
                            );
                            ui.add_space(3.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.packages_dir.display().to_string())
                                        .monospace()
                                        .size(11.0)
                                        .color(UI_MUTED),
                                )
                                .truncate(),
                            );
                            ui.add_space(14.0);

                            // 核心三项扫描统计（浅蓝 / 浅红双色）
                            ui.horizontal(|ui| {
                                let row_w = 278.0;
                                let pad = ((ui.available_width() - row_w) * 0.5).max(0.0);
                                ui.add_space(pad);
                                soft_badge(
                                    ui,
                                    &format!("共发现 {} 个", s.total),
                                    UI_BLUE_SOFT,
                                    UI_BLUE_TEXT,
                                );
                                soft_badge(
                                    ui,
                                    &format!("可安装 {} 个", s.installable),
                                    UI_BLUE_SOFT,
                                    UI_BLUE_TEXT,
                                );
                                soft_badge(
                                    ui,
                                    &format!("已安装 {} 个", s.installed),
                                    UI_CORAL_SOFT,
                                    UI_CORAL_TEXT,
                                );
                            });

                            if has_ver_hints {
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    let badges_cnt = usize::from(s.upgradable > 0)
                                        + usize::from(s.downgrade_risk > 0);
                                    let row_w = badges_cnt as f32 * 116.0;
                                    let pad = ((ui.available_width() - row_w) * 0.5).max(0.0);
                                    ui.add_space(pad);
                                    if s.upgradable > 0 {
                                        soft_badge(
                                            ui,
                                            &format!("可升级 {} 个", s.upgradable),
                                            UI_BLUE_SOFT,
                                            UI_BLUE_TEXT,
                                        );
                                    }
                                    if s.downgrade_risk > 0 {
                                        soft_badge(
                                            ui,
                                            &format!("⚠ 本机更新 {} 个", s.downgrade_risk),
                                            UI_CORAL_SOFT,
                                            UI_CORAL_TEXT,
                                        );
                                    }
                                });
                            }

                            ui.add_space(14.0);

                            // 详细情况卡片：变动情况 + 包格式统计 + 耗时
                            egui::Frame::NONE
                                .fill(UI_SURFACE_SUBTLE)
                                .corner_radius(CornerRadius::same(10))
                                .stroke(Stroke::new(1.0_f32, UI_BORDER))
                                .inner_margin(Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.with_layout(
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            let mut delta_parts: Vec<String> = Vec::new();
                                            if s.added > 0 {
                                                delta_parts.push(format!("新增 +{}", s.added));
                                            }
                                            if s.removed > 0 {
                                                delta_parts.push(format!("移除 -{}", s.removed));
                                            }
                                            if s.status_changed > 0 {
                                                delta_parts.push(format!(
                                                    "状态更新 {} 项",
                                                    s.status_changed
                                                ));
                                            }
                                            let delta_line = if delta_parts.is_empty() {
                                                "本次变化：安装包与本机状态无变动（已是最新）"
                                                    .to_string()
                                            } else {
                                                format!("本次变化：{}", delta_parts.join(" · "))
                                            };
                                            ui.label(
                                                RichText::new(delta_line)
                                                    .size(12.0)
                                                    .color(UI_INK),
                                            );
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "格式分布：EXE {} 个 · MSI {} 个 · ZIP 绿色包 {} 个（耗时 {} ms）",
                                                    s.exe_cnt, s.msi_cnt, s.zip_cnt, s.elapsed_ms
                                                ))
                                                .size(11.5)
                                                .color(UI_SLATE),
                                            );
                                        },
                                    );
                                });

                            ui.add_space(16.0);

                            if royal_primary_btn(ui, "知道了", true).clicked() {
                                close_now = true;
                            }
                        });
                    });
            }
        }

        if close_now {
            self.rescan_modal = None;
        }
    }

    fn render_completion_modal(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.completion_modal.clone() else {
            return;
        };

        let mut close_now = ctx.input(|i| i.key_pressed(egui::Key::Escape));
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
                    Color32::from_rgba_unmultiplied(30, 34, 43, 85),
                );
                if resp.clicked() {
                    close_now = true;
                }
            });

        let has_failures = !modal.failed_details.is_empty();
        let modal_w = if has_failures { 520.0 } else { 400.0 };
        let modal_h = if has_failures { 375.0 } else { 240.0 };

        egui::Window::new("completion_modal_card")
            .order(egui::Order::Tooltip)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(modal_w, modal_h))
            .frame(
                egui::Frame::NONE
                    .fill(UI_WHITE)
                    .corner_radius(CornerRadius::same(16))
                    .shadow(Shadow {
                        offset: [0, 16],
                        blur: 40,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(20, 30, 60, 42),
                    })
                    .stroke(Stroke::new(1.0_f32, UI_BORDER))
                    .inner_margin(Margin::symmetric(26, 22)),
            )
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add(egui::Image::new((
                        self.panda_avatar.id(),
                        Vec2::splat(48.0),
                    )));
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new(&modal.title)
                            .size(18.0)
                            .strong()
                            .color(if has_failures { UI_CORAL } else { UI_INK }),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&modal.subtitle)
                                .monospace()
                                .size(11.5)
                                .color(UI_MUTED),
                        )
                        .truncate(),
                    );
                    ui.add_space(14.0);

                    ui.horizontal(|ui| {
                        let row_w = 225.0;
                        let pad = ((ui.available_width() - row_w) * 0.5).max(0.0);
                        ui.add_space(pad);
                        soft_badge(ui, &format!("成功 {}", modal.success), UI_BLUE_SOFT, UI_BLUE_TEXT);
                        soft_badge(ui, &format!("失败 {}", modal.failed), UI_CORAL_SOFT, UI_CORAL_TEXT);
                        soft_badge(ui, &format!("跳过 {}", modal.skipped), UI_SURFACE_SUBTLE, UI_SLATE);
                    });

                    if has_failures {
                        ui.add_space(12.0);
                        egui::Frame::NONE
                            .fill(UI_CORAL_SOFT)
                            .corner_radius(CornerRadius::same(10))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(252, 202, 202)))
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
                                                            .color(UI_INK),
                                                    );
                                                    ui.label(
                                                        RichText::new(format!("  {}", reason))
                                                            .size(11.5)
                                                            .color(UI_CORAL),
                                                    );
                                                    ui.add_space(4.0);
                                                }
                                            },
                                        );
                                    });
                            });
                    }

                    ui.add_space(16.0);

                    ui.horizontal(|ui| {
                        let btn_row_w = if modal.is_extract {
                            290.0
                        } else if modal.report_path.is_some() {
                            315.0
                        } else {
                            180.0
                        };
                        let pad = ((ui.available_width() - btn_row_w) * 0.5).max(0.0);
                        ui.add_space(pad);
                        if modal.is_extract && royal_primary_btn(ui, "去装机列表", true).clicked() {
                            goto_install = true;
                            close_now = true;
                        }
                        if modal.report_path.is_some()
                            && royal_primary_btn(ui, "查看排查报告", true).clicked()
                        {
                            open_report = true;
                        }
                        if subtle_border_btn(ui, "打开目录").clicked() {
                            open_dir = true;
                        }
                        if subtle_border_btn(ui, "知道了").clicked() {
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
            self.show_extract_modal = false;
        }
        if close_now {
            self.completion_modal = None;
        }
    }

    fn render_conflict_guard_modal(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.conflict_guard_modal.clone() else {
            return;
        };

        let mut action: Option<&'static str> = if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            Some("cancel")
        } else {
            None
        };

        // 全屏点击拦截遮罩（Foreground）+ 弹窗主体（Tooltip），杜绝穿透修改主列表导致确认清单与实装队列错位
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("conflict_guard_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (_, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter().rect_filled(
                    screen,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(30, 34, 43, 88),
                );
                if resp.clicked() {
                    action = Some("cancel");
                }
            });

        egui::Window::new("conflict_guard_modal")
            .order(egui::Order::Tooltip)
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(500.0, 0.0))
            .frame(
                egui::Frame::NONE
                    .fill(UI_WHITE)
                    .corner_radius(CornerRadius::same(16))
                    .stroke(Stroke::new(1.0_f32, UI_BORDER))
                    .shadow(Shadow {
                        offset: [0, 16],
                        blur: 40,
                        spread: 0,
                        color: Color32::from_rgba_unmultiplied(20, 24, 48, 42),
                    })
                    .inner_margin(Margin::same(24)),
            )
            .show(ctx, |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        soft_badge(ui, "商用防覆盖保护", UI_CORAL_SOFT, UI_CORAL_TEXT);
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(format!(
                                "检测到 {} 款已勾选软件在本机已存在",
                                modal.conflicts.len()
                            ))
                            .size(15.5)
                            .strong()
                            .color(UI_INK),
                        );
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "为防止覆盖已有用户数据或发生版本降级，请确认处理方式（ZIP 便携包即使强制覆盖也会先自动备份原目录为 .bak）。",
                        )
                        .size(12.0)
                        .color(UI_SLATE),
                    );
                    ui.add_space(12.0);

                    egui::Frame::NONE
                        .fill(UI_SURFACE_SUBTLE)
                        .corner_radius(CornerRadius::same(10))
                        .stroke(Stroke::new(1.0_f32, UI_BORDER))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for c in &modal.conflicts {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(&c.name)
                                                    .size(12.5)
                                                    .strong()
                                                    .color(UI_INK),
                                            );
                                            let (tag, bg, fg) = match c.relation {
                                                InstallRelation::DowngradeRisk => {
                                                    ("⚠ 降级风险", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                                }
                                                InstallRelation::CanUpgrade => {
                                                    ("可升级", UI_BLUE_SOFT, UI_BLUE_TEXT)
                                                }
                                                InstallRelation::SameVersion => {
                                                    ("同版本", UI_CORAL_SOFT, UI_CORAL_TEXT)
                                                }
                                                _ => ("本机已有", UI_CORAL_SOFT, UI_CORAL_TEXT),
                                            };
                                            soft_badge(ui, tag, bg, fg);
                                            if c.is_zip {
                                                ui.label(
                                                    RichText::new("覆盖前自动备份旧目录")
                                                        .size(11.0)
                                                        .color(UI_MUTED),
                                                );
                                            }
                                        });
                                        let ver_line = match (&c.local_ver, &c.pkg_ver) {
                                            (Some(lv), Some(pv)) => {
                                                format!("本机 v{}  →  安装包 v{}  ·  {}", lv, pv, c.source)
                                            }
                                            (Some(lv), None) => {
                                                format!("本机 v{}  ·  {}", lv, c.source)
                                            }
                                            (None, Some(pv)) => {
                                                format!("安装包 v{}  ·  {}", pv, c.source)
                                            }
                                            (None, None) => c.source.clone(),
                                        };
                                        ui.label(
                                            RichText::new(ver_line).size(11.0).color(UI_SLATE),
                                        );
                                        ui.add_space(6.0);
                                    }
                                });
                        });

                    ui.add_space(16.0);

                    ui.horizontal(|ui| {
                        if modal.safe_uninstalled_count > 0 {
                            let safe_label =
                                format!("仅装未装 ({} 款)", modal.safe_uninstalled_count);
                            if royal_primary_btn(ui, &safe_label, true).clicked() {
                                action = Some("skip_installed");
                            }
                            ui.add_space(8.0);
                        }
                        if subtle_border_btn(ui, "仍要覆盖/升级").clicked() {
                            action = Some("force_all");
                        }
                        ui.add_space(8.0);
                        if subtle_border_btn(ui, "取消").clicked() {
                            action = Some("cancel");
                        }
                    });
                });
            });

        match action {
            Some("skip_installed") => {
                self.conflict_guard_modal = None;
                let safe_list: Vec<AppItem> = modal
                    .snapshot_items
                    .into_iter()
                    .filter(|i| !i.installed_locally)
                    .collect();
                let safe_keys: HashSet<&str> =
                    safe_list.iter().map(|i| i.rel_path.as_str()).collect();
                for item in &mut self.items {
                    if item.installed_locally && !safe_keys.contains(item.rel_path.as_str()) {
                        item.selected = false;
                    }
                }
                self.launch_install_queue(safe_list);
            }
            Some("force_all") => {
                self.conflict_guard_modal = None;
                self.launch_install_queue(modal.snapshot_items);
            }
            Some("cancel") => {
                self.conflict_guard_modal = None;
            }
            _ => {}
        }
    }
}

/// 右上角醒目「本地软件提取」独立胶囊按钮（柔和浅红色 + 柔光投影，与浅蓝主按钮形成双色和谐配对）
fn top_extract_action_btn(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let font = egui::FontId::proportional(13.0);
    let text = format!("⬆ {}", label);
    let galley = ui
        .painter()
        .layout_no_wrap(text.clone(), font.clone(), UI_WHITE);
    let desired = Vec2::new(galley.size().x + 28.0, 32.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());

    let fill = if active || resp.hovered() {
        UI_CORAL_HOVER
    } else {
        UI_CORAL
    };

    ui.painter()
        .add(soft_red_shadow().as_shape(rect, CornerRadius::same(99)));
    ui.painter()
        .rect_filled(rect, CornerRadius::same(99), fill);
    if active {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(99),
            Stroke::new(1.5_f32, UI_CORAL_SOFT),
            egui::StrokeKind::Inside,
        );
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        UI_WHITE,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 顶部分类标签（激活态对齐原版 #3C7BF6 皇室蓝 + 蓝光浮起阴影）
fn top_cat_pill(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let font = egui::FontId::proportional(12.5);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), UI_WHITE);
    let desired = Vec2::new(galley.size().x + 24.0, 29.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if active {
        ui.painter()
            .add(royal_blue_shadow().as_shape(rect, CornerRadius::same(6)));
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), UI_BLUE);
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), UI_SURFACE_SUBTLE);
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        font,
        if active { UI_WHITE } else { UI_SLATE },
    );
    resp
}

/// 顶部紧凑圆点开关（皇室蓝点 + 清晰文字，无杂乱边框）
fn inline_dot_toggle(ui: &mut egui::Ui, label: &str, on: bool) -> egui::Response {
    let font = egui::FontId::proportional(12.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), UI_INK);
    let desired = Vec2::new(galley.size().x + 26.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), UI_SURFACE_SUBTLE);
    }
    let dot_col = if on {
        UI_BLUE
    } else {
        Color32::from_rgb(203, 213, 225)
    };
    ui.painter()
        .circle_filled(egui::pos2(rect.min.x + 10.0, rect.center().y), 3.5, dot_col);
    ui.painter().text(
        egui::pos2(rect.min.x + 20.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        if on { UI_INK } else { UI_MUTED },
    );
    resp
}

fn top_soft_action(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(11.5).strong().color(UI_BLUE_TEXT))
        .fill(UI_BLUE_SOFT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(99));
    ui.add(btn)
}

fn subtle_text_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.0).color(UI_SLATE))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6));
    ui.add(btn)
}

fn subtle_border_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(UI_INK))
        .fill(UI_WHITE)
        .stroke(Stroke::new(1.0_f32, UI_BORDER))
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(80.0, 34.0));
    ui.add(btn)
}

/// 浅蓝色柔和浮起主按钮
fn royal_primary_btn(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    let desired = Vec2::new(146.0, 36.0);
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);
    if enabled {
        ui.painter()
            .add(royal_blue_shadow().as_shape(rect, CornerRadius::same(99)));
        let bg = if resp.hovered() {
            UI_BLUE_HOVER
        } else {
            UI_BLUE
        };
        ui.painter()
            .rect_filled(rect, CornerRadius::same(99), bg);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            UI_WHITE,
        );
    } else {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(99), UI_TRACK);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            UI_MUTED,
        );
    }
    resp
}

fn danger_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.5).strong().color(UI_CORAL_TEXT))
        .fill(UI_CORAL_SOFT)
        .stroke(Stroke::new(1.0_f32, UI_CORAL_BORDER))
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(82.0, 34.0));
    ui.add(btn)
}

fn kind_thumb_badge(ui: &mut egui::Ui, kind: &InstallerKind, is_active: bool) {
    let (code, bg, fg) = if is_active {
        let label = match kind {
            InstallerKind::ZipPortable => "ZIP",
            InstallerKind::Msi => "MSI",
            _ => "EXE",
        };
        (label, UI_BLUE, UI_WHITE)
    } else {
        match kind {
            InstallerKind::ZipPortable => ("ZIP", UI_BLUE_SOFT, UI_BLUE_TEXT),
            InstallerKind::Msi => ("MSI", UI_BLUE_SOFT, UI_BLUE_TEXT),
            _ if kind.is_auto_silent() => ("EXE", UI_BLUE_SOFT, UI_BLUE_TEXT),
            _ => ("EXE", UI_CORAL_SOFT, UI_CORAL_TEXT),
        }
    };
    mini_thumb(ui, code, bg, fg);
}

fn mini_thumb(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(36.0, 24.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::monospace(10.5),
        fg,
    );
}

/// 固定 22px 精致胶囊状态标签（直接绘制，绝不会被多行列表的交叉轴高度拉伸成臃肿大气泡）
fn soft_badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) -> egui::Response {
    let font = egui::FontId::proportional(11.0);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font.clone(), fg);
    let desired = Vec2::new((galley.size().x + 18.0).max(46.0), 22.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(99), bg);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        fg,
    );
    resp
}

/// 固定 22px 浅红描边行内小操作胶囊按钮（用于运行中单行精准「跳过」）
fn inline_coral_pill_btn(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let font = egui::FontId::proportional(11.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), UI_CORAL_TEXT);
    let desired = Vec2::new((galley.size().x + 18.0).max(46.0), 22.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let (bg, fg, stroke_col) = if resp.hovered() {
        (UI_CORAL, UI_WHITE, UI_CORAL)
    } else {
        (UI_CORAL_SOFT, UI_CORAL_TEXT, UI_CORAL_BORDER)
    };
    ui.painter().rect_filled(rect, CornerRadius::same(99), bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(99),
        Stroke::new(1.0_f32, stroke_col),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 极简音乐播放器风格时间轴进度条（细轨 + 皇室蓝填充 + 圆形指示点 + 清晰进度文字）
fn player_progress_bar(
    ui: &mut egui::Ui,
    progress: f32,
    width: f32,
    text: &str,
    active: bool,
) {
    let desired = Vec2::new(width.max(130.0), 32.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter();

    // 上方简洁进度文案
    painter.text(
        egui::pos2(rect.min.x, rect.min.y + 7.0),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(11.5),
        if active { UI_INK } else { UI_SLATE },
    );

    let clamped = progress.clamp(0.0, 1.0);
    if active || clamped > 0.0 {
        painter.text(
            egui::pos2(rect.max.x, rect.min.y + 7.0),
            egui::Align2::RIGHT_CENTER,
            format!("{}%", (clamped * 100.0).round() as i32),
            egui::FontId::monospace(11.0),
            UI_BLUE,
        );
    }

    // 下方极细时间轴轨道（对齐 .bar 3px 优雅细线）
    let track_y = rect.max.y - 8.0;
    let track_rect = egui::Rect::from_min_max(
        egui::pos2(rect.min.x, track_y - 1.5),
        egui::pos2(rect.max.x, track_y + 1.5),
    );
    painter.rect_filled(track_rect, CornerRadius::same(99), UI_TRACK);

    if clamped > 0.005 {
        let fill_x = rect.min.x + rect.width() * clamped;
        let fill_rect = egui::Rect::from_min_max(
            egui::pos2(rect.min.x, track_y - 1.5),
            egui::pos2(fill_x, track_y + 1.5),
        );
        painter.rect_filled(fill_rect, CornerRadius::same(99), UI_BLUE);

        if active {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
            let t = ui.ctx().input(|i| i.time) as f32;
            let pulse = (t * 4.0).sin() * 0.5 + 0.5;
            painter.circle_filled(
                egui::pos2(fill_x, track_y),
                6.5 + pulse * 2.5,
                Color32::from_rgba_unmultiplied(60, 123, 246, 54),
            );
        }
        painter.circle_filled(egui::pos2(fill_x, track_y), 4.0, UI_BLUE);
        painter.circle_filled(egui::pos2(fill_x, track_y), 1.8, UI_WHITE);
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

fn configure_pure_white_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = UI_WHITE;
    visuals.window_fill = UI_WHITE;
    visuals.extreme_bg_color = UI_WHITE;
    visuals.faint_bg_color = UI_SURFACE_SUBTLE;
    visuals.override_text_color = Some(UI_INK);
    visuals.selection.bg_fill = Color32::from_rgb(219, 234, 254);
    visuals.selection.stroke = Stroke::new(1.0_f32, UI_BLUE);

    visuals.widgets.noninteractive.bg_fill = UI_WHITE;
    visuals.widgets.noninteractive.weak_bg_fill = UI_SURFACE_SUBTLE;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, UI_INK);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, UI_BORDER);

    visuals.widgets.inactive.bg_fill = UI_WHITE;
    visuals.widgets.inactive.weak_bg_fill = UI_SURFACE_SUBTLE;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, UI_SLATE);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, UI_BORDER);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = UI_SURFACE_SUBTLE;
    visuals.widgets.hovered.weak_bg_fill = UI_SURFACE_SUBTLE;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, UI_INK);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, UI_BLUE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = UI_BLUE_SOFT;
    visuals.widgets.active.weak_bg_fill = UI_BLUE_SOFT;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, UI_BLUE);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, UI_BLUE);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.text_cursor.stroke = Stroke::new(1.5_f32, UI_BLUE);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);

    // 锁定纯白白天主题并同时覆写 Light / Dark，保证任何系统主题下都干净通透一致
    ctx.set_theme(egui::Theme::Light);
    ctx.set_style_of(egui::Theme::Light, style.clone());
    ctx.set_style_of(egui::Theme::Dark, style);
}
