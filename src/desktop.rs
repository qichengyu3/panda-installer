use crate::model::{append_version_to_stem, extract_version_from_name, normalize_version_str};
use crate::scanner::query_exe_versions_batch;
use chrono::Local;
use serde::Deserialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use zip::write::SimpleFileOptions;
use zip::CompressionMethod;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 写入 ZIP 根目录的入口标记文件，重装解压时据此精准创建桌面快捷方式
pub const PANDA_MAIN_MARKER: &str = ".panda-main.txt";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopSourceKind {
    /// 桌面/下载目录里原本就是安装包 (.exe / .msi / .zip)
    InstallerFile { ext: String },
    /// 桌面 .lnk 指向一个独立软件目录，可打包成 .zip 提取
    ShortcutAppDir {
        app_dir: PathBuf,
        main_exe_rel: String,
    },
    /// 桌面 .lnk 指向公共目录/盘符根目录下的单个 .exe（仅打包该单文件）
    ShortcutSingleExe,
}

impl DesktopSourceKind {
    pub fn badge_label(&self) -> String {
        match self {
            DesktopSourceKind::InstallerFile { ext } => {
                format!("原安装包 (.{})", ext.to_ascii_lowercase())
            }
            DesktopSourceKind::ShortcutAppDir { .. } => "快捷方式 -> 打ZIP".to_string(),
            DesktopSourceKind::ShortcutSingleExe => "快捷方式 (单文件)".to_string(),
        }
    }

    pub fn is_direct_installer(&self) -> bool {
        matches!(self, DesktopSourceKind::InstallerFile { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractStatus {
    Pending,
    Extracting,
    Done,
    AlreadyExists,
    Skipped,
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct DesktopCandidate {
    pub id: String,
    pub name: String,
    pub version: Option<String>,
    pub source_path: PathBuf,
    pub source_location: String,
    pub kind: DesktopSourceKind,
    pub size_bytes: u64,
    pub size_capped: bool,
    pub has_direct_installer: bool,
    pub warning: Option<String>,
    pub selected: bool,
    pub status: ExtractStatus,
}

impl DesktopCandidate {
    pub fn size_display(&self) -> String {
        const GB: f64 = 1024.0 * 1024.0 * 1024.0;
        const MB: f64 = 1024.0 * 1024.0;
        const KB: f64 = 1024.0;
        let b = self.size_bytes as f64;
        let prefix = if self.size_capped { ">" } else { "" };
        if b >= GB {
            format!("{}{:.2} GB", prefix, b / GB)
        } else if b >= MB {
            format!("{}{:.1} MB", prefix, b / MB)
        } else if b >= KB {
            format!("{}{:.0} KB", prefix, b / KB)
        } else {
            format!("{}{} B", prefix, self.size_bytes)
        }
    }

    pub fn output_filename(&self) -> String {
        match &self.kind {
            DesktopSourceKind::InstallerFile { ext } => {
                let raw_stem = self
                    .source_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&self.name);
                let stem_with_ver = append_version_to_stem(raw_stem, self.version.as_deref());
                format!("{}.{}", sanitize_filename(&stem_with_ver), ext)
            }
            DesktopSourceKind::ShortcutAppDir { .. } | DesktopSourceKind::ShortcutSingleExe => {
                let stem_with_ver = append_version_to_stem(&self.name, self.version.as_deref());
                format!("{}.zip", sanitize_filename(&stem_with_ver))
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum DesktopScanEvent {
    Progress { frac: f32, detail: String },
    Finished(Vec<DesktopCandidate>),
}

#[derive(Debug, Clone)]
pub enum ExtractEvent {
    Status { id: String, status: ExtractStatus },
    Progress { item_frac: f32, detail: String },
    Log(String),
    Finished { success: usize, failed: usize, skipped: usize },
}

pub struct ExtractHandle {
    pub rx: Receiver<ExtractEvent>,
    pub stop_all: Arc<AtomicBool>,
}

#[derive(Debug, Deserialize)]
struct RawShortcut {
    name: String,
    target: String,
    location: String,
    prod_ver: Option<String>,
    file_ver: Option<String>,
}

/// 扫描桌面（当前用户桌面 + 公共桌面）以及可选的下载目录，并实时汇报各阶段真实进度
pub fn scan_desktop_candidates<F>(
    include_installers: bool,
    include_shortcuts: bool,
    include_downloads: bool,
    existing_package_names: &HashSet<String>,
    mut on_progress: F,
) -> Vec<DesktopCandidate>
where
    F: FnMut(f32, String),
{
    let mut results = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    on_progress(0.04, "正在定位桌面与目录...".to_string());
    let (user_desktop, public_desktop, downloads_dir) = resolve_windows_known_dirs();

    // 1. 扫描直接放在桌面 / 下载目录的安装包 (.exe / .msi / .zip)
    if include_installers {
        let mut scan_roots: Vec<(PathBuf, &str)> = Vec::new();
        if let Some(ref d) = user_desktop {
            scan_roots.push((d.clone(), "用户桌面"));
        }
        if let Some(ref d) = public_desktop {
            if user_desktop.as_ref() != Some(d) {
                scan_roots.push((d.clone(), "公共桌面"));
            }
        }
        if include_downloads {
            if let Some(ref d) = downloads_dir {
                scan_roots.push((d.clone(), "下载目录"));
            }
        }

        let installer_span = if include_shortcuts { 0.14 } else { 0.78 };
        let root_total = scan_roots.len().max(1);
        for (r_idx, (dir, loc_label)) in scan_roots.into_iter().enumerate() {
            let stage_frac = 0.06 + installer_span * (r_idx as f32 / root_total as f32);
            on_progress(stage_frac, format!("正在扫描{}中的安装包...", loc_label));
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
                    continue;
                };
                let ext_lower = ext.to_ascii_lowercase();
                if !matches!(ext_lower.as_str(), "exe" | "msi" | "zip") {
                    continue;
                }
                let file_name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                if file_name.contains("熊猫装机盒") || file_name.eq_ignore_ascii_case("win-installer.exe")
                {
                    continue;
                }

                let key = path.display().to_string().to_lowercase();
                if !seen_keys.insert(key.clone()) {
                    continue;
                }

                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&file_name)
                    .to_string();
                let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let version = extract_version_from_name(&stem);

                let warning = if size_bytes > 1024 * 1024 * 1024 {
                    Some("体积超过 1 GB，提取耗时稍长".to_string())
                } else {
                    None
                };

                results.push(DesktopCandidate {
                    id: key,
                    name: stem,
                    version,
                    source_path: path,
                    source_location: loc_label.to_string(),
                    kind: DesktopSourceKind::InstallerFile { ext: ext_lower },
                    size_bytes,
                    size_capped: false,
                    has_direct_installer: false,
                    warning,
                    selected: false,
                    status: ExtractStatus::Pending,
                });
            }
        }

        // 为文件名里不含版本号的 .exe 桌面安装包批量补充 PE 版本号
        let need_ver_exes: Vec<PathBuf> = results
            .iter()
            .filter(|c| {
                c.version.is_none()
                    && matches!(&c.kind, DesktopSourceKind::InstallerFile { ext } if ext == "exe")
            })
            .map(|c| c.source_path.clone())
            .collect();
        if !need_ver_exes.is_empty() {
            on_progress(
                0.06 + installer_span * 0.85,
                format!("正在读取 {} 个安装包的版本号...", need_ver_exes.len()),
            );
            let ver_map = query_exe_versions_batch(&need_ver_exes);
            for item in &mut results {
                if item.version.is_none() {
                    if let Some(v) =
                        ver_map.get(&item.source_path.display().to_string().to_lowercase())
                    {
                        item.version = Some(v.clone());
                    }
                }
            }
        }

        for item in &mut results {
            let out_low = item.output_filename().to_lowercase();
            let raw_low = item
                .source_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_lowercase();
            if existing_package_names.contains(&out_low)
                || existing_package_names.contains(&raw_low)
            {
                item.status = ExtractStatus::AlreadyExists;
            }
        }
    }

    // 收集已扫描到的原安装包规范名，用于提醒快捷方式项「已有原安装包，优先提取原包」
    let installer_norm_names: Vec<String> = results
        .iter()
        .filter(|c| c.kind.is_direct_installer())
        .map(|c| {
            crate::model::install_subdir_name(&c.name)
                .to_ascii_lowercase()
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>()
        })
        .filter(|s| s.len() >= 3)
        .collect();

    // 2. 扫描桌面快捷方式 (.lnk) 对应的真实软件程序
    if include_shortcuts {
        on_progress(0.20, "正在解析桌面快捷方式 (.lnk)...".to_string());
        let raw_shortcuts = enumerate_desktop_shortcuts();
        let total_sc = raw_shortcuts.len();
        if total_sc > 0 {
            on_progress(
                0.32,
                format!("发现 {} 个快捷方式，正在分析软件目录...", total_sc),
            );
        }
        for (idx, sc) in raw_shortcuts.into_iter().enumerate() {
            let short_name: String = sc.name.chars().take(18).collect();
            let step_start = 0.32 + 0.64 * (idx as f32 / total_sc.max(1) as f32);
            on_progress(
                step_start,
                format!("正在分析 ({}/{})：{}", idx + 1, total_sc, short_name),
            );

            let target_path = PathBuf::from(sc.target.trim());
            if !target_path.is_file() {
                continue;
            }
            let is_exe = target_path
                .extension()
                .and_then(|s| s.to_str())
                .map(|e| e.eq_ignore_ascii_case("exe"))
                .unwrap_or(false);
            if !is_exe {
                continue;
            }
            if is_system_binary(&target_path) {
                continue;
            }
            if sc.name.contains("熊猫装机盒") {
                continue;
            }

            let target_key = format!("lnk:{}", target_path.display().to_string().to_lowercase());
            if !seen_keys.insert(target_key.clone()) {
                continue;
            }

            let version = sc
                .prod_ver
                .as_deref()
                .and_then(normalize_version_str)
                .or_else(|| sc.file_ver.as_deref().and_then(normalize_version_str))
                .or_else(|| extract_version_from_name(&sc.name));

            let out_zip_ver = format!(
                "{}.zip",
                sanitize_filename(&append_version_to_stem(&sc.name, version.as_deref()))
            )
            .to_lowercase();
            let out_zip_plain = format!("{}.zip", sanitize_filename(&sc.name)).to_lowercase();
            let already = existing_package_names.contains(&out_zip_ver)
                || existing_package_names.contains(&out_zip_plain);

            if let Some((app_dir, main_rel)) = resolve_safe_app_dir(&target_path) {
                // 扫描目录体积（上限 1.2GB 截断，保证瞬间响应不卡顿）
                let cap_bytes = 1200 * 1024 * 1024;
                let (size_bytes, capped) = estimate_dir_size(&app_dir, cap_bytes);

                let in_program_files = {
                    let p_low = app_dir.display().to_string().to_lowercase();
                    p_low.contains("\\program files")
                };

                let sc_norm: String = crate::model::install_subdir_name(&sc.name)
                    .to_ascii_lowercase()
                    .chars()
                    .filter(|ch| ch.is_ascii_alphanumeric())
                    .collect();
                let has_direct_installer = sc_norm.len() >= 3
                    && installer_norm_names
                        .iter()
                        .any(|ins| ins.contains(&sc_norm) || sc_norm.contains(ins.as_str()));

                let warning = if has_direct_installer {
                    Some("已有原安装包，建议优先提取原包（体积更小更稳）".to_string())
                } else if size_bytes >= cap_bytes {
                    Some("目录超过 1.2 GB，打包耗时稍长".to_string())
                } else if in_program_files {
                    Some("位于 Program Files，若依赖系统服务/注册表建议用原安装包".to_string())
                } else if size_bytes > 500 * 1024 * 1024 {
                    Some("目录较大 (>500MB)，打包需要一点时间".to_string())
                } else {
                    None
                };

                results.push(DesktopCandidate {
                    id: target_key,
                    name: sc.name,
                    version,
                    source_path: target_path,
                    source_location: sc.location,
                    kind: DesktopSourceKind::ShortcutAppDir {
                        app_dir,
                        main_exe_rel: main_rel,
                    },
                    size_bytes,
                    size_capped: capped,
                    has_direct_installer,
                    warning,
                    selected: false,
                    status: if already {
                        ExtractStatus::AlreadyExists
                    } else {
                        ExtractStatus::Pending
                    },
                });
            } else {
                // 位于公共目录或盘符根目录（如 E:\vmware.exe、D:\apps\QQ.exe），防止误打包整个盘
                let size_bytes = fs::metadata(&target_path).map(|m| m.len()).unwrap_or(0);
                let sc_norm: String = crate::model::install_subdir_name(&sc.name)
                    .to_ascii_lowercase()
                    .chars()
                    .filter(|ch| ch.is_ascii_alphanumeric())
                    .collect();
                let has_direct_installer = sc_norm.len() >= 3
                    && installer_norm_names
                        .iter()
                        .any(|ins| ins.contains(&sc_norm) || sc_norm.contains(ins.as_str()));
                results.push(DesktopCandidate {
                    id: target_key,
                    name: sc.name,
                    version,
                    source_path: target_path,
                    source_location: sc.location,
                    kind: DesktopSourceKind::ShortcutSingleExe,
                    size_bytes,
                    size_capped: false,
                    has_direct_installer,
                    warning: Some(if has_direct_installer {
                        "已有原安装包，建议优先提取原包（体积更小更稳）".to_string()
                    } else {
                        "位于盘符/公共根目录，仅打包单文件；若非单文件软件请用原安装包".to_string()
                    }),
                    selected: false,
                    status: if already {
                        ExtractStatus::AlreadyExists
                    } else {
                        ExtractStatus::Pending
                    },
                });
            }

            let step_end = 0.32 + 0.64 * ((idx + 1) as f32 / total_sc.max(1) as f32);
            on_progress(
                step_end,
                format!("已分析 ({}/{})：{}", idx + 1, total_sc, short_name),
            );
        }
    }

    on_progress(0.98, "正在去重与整理扫描结果...".to_string());

    // 同名软件自动去重：每个软件仅保留 1 条（官方原安装包优先于快捷方式；同类重复项保留最后修改/添加时间最新的那一个）
    let mut results = deduplicate_desktop_candidates(results);

    // 排序：原安装包优先，再按名称排
    results.sort_by(|a, b| {
        b.kind
            .is_direct_installer()
            .cmp(&a.kind.is_direct_installer())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    on_progress(1.0, "桌面扫描完成".to_string());
    results
}

/// 桌面提取候选列表自动去重：
/// 同一个软件只加载 1 条——优先级：官方 `.exe`/`.msi` 原安装包 > `.zip` 原包 > 桌面快捷方式（LNK）；
/// 同级别重复项保留最后修改/添加时间最新的那一个。
fn deduplicate_desktop_candidates(candidates: Vec<DesktopCandidate>) -> Vec<DesktopCandidate> {
    let mut best: HashMap<String, (u8, std::time::SystemTime, DesktopCandidate)> = HashMap::new();
    for cand in candidates {
        let key = crate::model::canonical_dedup_key(&cand.name);
        let tier: u8 = match &cand.kind {
            DesktopSourceKind::InstallerFile { ext }
                if ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("msi") =>
            {
                3
            }
            DesktopSourceKind::InstallerFile { .. } => 2,
            DesktopSourceKind::ShortcutAppDir { .. } | DesktopSourceKind::ShortcutSingleExe => 1,
        };
        let mtime = fs::metadata(&cand.source_path)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        match best.get(&key) {
            None => {
                best.insert(key, (tier, mtime, cand));
            }
            Some((prev_tier, prev_mtime, _)) => {
                let replace = if tier != *prev_tier {
                    tier > *prev_tier
                } else {
                    mtime > *prev_mtime
                };
                if replace {
                    best.insert(key, (tier, mtime, cand));
                }
            }
        }
    }
    best.into_values().map(|(_, _, c)| c).collect()
}

/// 启动后台多线程提取队列（默认 3 线程并行复制/移动安装包或打包 .zip 放入 packages/）
pub fn start_extract_queue(
    items: Vec<DesktopCandidate>,
    packages_dir: PathBuf,
    category_subdir: String,
    move_installers: bool,
    fast_pack_store: bool,
    concurrency: usize,
) -> ExtractHandle {
    let (tx, rx) = mpsc::channel();
    let stop_all = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop_all);
    let worker_threads = concurrency.clamp(1, 4).min(items.len().max(1));

    thread::spawn(move || {
        let dest_dir = if category_subdir.trim().is_empty() {
            packages_dir.clone()
        } else {
            packages_dir.join(sanitize_filename(category_subdir.trim()))
        };

        if let Err(e) = fs::create_dir_all(&dest_dir) {
            send_log(&tx, format!("无法创建目标目录 {}: {}", dest_dir.display(), e));
            let _ = tx.send(ExtractEvent::Finished {
                success: 0,
                failed: items.len(),
                skipped: 0,
            });
            return;
        }

        let total_items = items.len();
        send_log(
            &tx,
            format!(
                "开始并发提取共 {} 项（{} 线程并行）到: {}",
                total_items,
                worker_threads,
                dest_dir.display()
            ),
        );

        let queue = Arc::new(Mutex::new(VecDeque::from(items)));
        let counters = Arc::new(Mutex::new((0usize, 0usize, 0usize))); // (success, failed, skipped)
        let out_locks: Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let dest_dir_arc = Arc::new(dest_dir);
        let mut handles = Vec::with_capacity(worker_threads);

        for _ in 0..worker_threads {
            let q = Arc::clone(&queue);
            let cnt = Arc::clone(&counters);
            let locks = Arc::clone(&out_locks);
            let dst = Arc::clone(&dest_dir_arc);
            let st = Arc::clone(&stop_flag);
            let tx_w = tx.clone();

            let h = thread::spawn(move || loop {
                let next_item = q.lock().ok().and_then(|mut guard| guard.pop_front());
                let Some(item) = next_item else {
                    break;
                };

                if st.load(Ordering::SeqCst) {
                    let _ = tx_w.send(ExtractEvent::Status {
                        id: item.id,
                        status: ExtractStatus::Skipped,
                    });
                    if let Ok(mut c) = cnt.lock() {
                        c.2 += 1;
                    }
                    continue;
                }

                let _ = tx_w.send(ExtractEvent::Status {
                    id: item.id.clone(),
                    status: ExtractStatus::Extracting,
                });

                // 提取前先校验 packages 目标盘剩余空间，防止把 U 盘或系统盘写爆
                #[cfg(target_os = "windows")]
                if let Some((avail, _)) = crate::model::win_pos::disk_space_for_path(&dst) {
                    let needed = item
                        .size_bytes
                        .min(MAX_PACK_DIR_BYTES)
                        .saturating_add(64 * 1024 * 1024);
                    let is_same_drive_move = move_installers
                        && item.kind.is_direct_installer()
                        && item
                            .source_path
                            .to_string_lossy()
                            .get(..2)
                            .zip(dst.to_string_lossy().get(..2))
                            .is_some_and(|(a, b)| a.ends_with(':') && a.eq_ignore_ascii_case(b));
                    if !is_same_drive_move && avail < needed {
                        let msg = format!(
                            "目标盘空间不足：当前仅剩 {}，提取 [{}] 预计需要 {}",
                            crate::model::format_bytes_human(avail),
                            item.name,
                            crate::model::format_bytes_human(needed)
                        );
                        if let Ok(mut c) = cnt.lock() {
                            c.1 += 1;
                        }
                        send_log(&tx_w, format!("[{}] 提取失败: {}", item.name, msg));
                        let _ = tx_w.send(ExtractEvent::Status {
                            id: item.id,
                            status: ExtractStatus::Failed(msg),
                        });
                        continue;
                    }
                }

                let mut out_name = item.output_filename();
                // 若原包为「套壳 ZIP」（内部仅含 1 个 .exe/.msi 且不含任何 .dll / .panda-main.txt），
                // 提取入库时直接抽出内部 .exe/.msi 存盘，不再保留多余的 .zip 外壳
                let wrapped_inner = match &item.kind {
                    DesktopSourceKind::InstallerFile { ext }
                        if ext.eq_ignore_ascii_case("zip") =>
                    {
                        inspect_wrapped_installer_in_zip(&item.source_path)
                    }
                    _ => None,
                };
                if let Some((_, ref inner_name, _)) = wrapped_inner {
                    out_name = sanitize_filename(inner_name);
                }

                // 同名输出文件互斥锁，防止并发线程同时写入同一个 .part 文件
                let lock_key = out_name.to_lowercase();
                let file_mutex = locks.lock().ok().map(|mut map| {
                    map.entry(lock_key)
                        .or_insert_with(|| Arc::new(Mutex::new(())))
                        .clone()
                });
                let _file_guard = file_mutex.as_ref().and_then(|m| m.lock().ok());

                let dest_path = dst.join(&out_name);
                // 原子写入保护：先写入 .part 临时文件，全部完成后再重命名，防止中断留下损坏包
                let part_path = dst.join(format!("{}.part", out_name));
                let _ = fs::remove_file(&part_path);

                let res = if let Some((entry_idx, ref inner_name, inner_size)) = wrapped_inner {
                    extract_wrapped_installer_from_zip(
                        &item.source_path,
                        entry_idx,
                        inner_name,
                        inner_size,
                        &part_path,
                        &dest_path,
                        move_installers,
                        &st,
                        &tx_w,
                    )
                } else {
                    match &item.kind {
                        DesktopSourceKind::InstallerFile { .. } => extract_installer_file(
                            &item.source_path,
                            &part_path,
                            &dest_path,
                            item.size_bytes,
                            move_installers,
                            &st,
                            &tx_w,
                        ),
                        DesktopSourceKind::ShortcutAppDir {
                            app_dir,
                            main_exe_rel,
                        } => pack_dir_to_zip(
                            app_dir,
                            main_exe_rel,
                            item.size_bytes,
                            &part_path,
                            fast_pack_store,
                            &st,
                            &tx_w,
                        )
                        .and_then(|()| replace_file_safely(&part_path, &dest_path)),
                        DesktopSourceKind::ShortcutSingleExe => pack_single_exe_to_zip(
                            &item.source_path,
                            &part_path,
                            item.size_bytes,
                            &st,
                            &tx_w,
                        )
                        .and_then(|()| replace_file_safely(&part_path, &dest_path)),
                    }
                };

                match res {
                    Ok(()) => {
                        if let Ok(mut c) = cnt.lock() {
                            c.0 += 1;
                        }
                        send_log(&tx_w, format!("[{}] 提取成功 -> {}", item.name, out_name));
                        let _ = tx_w.send(ExtractEvent::Status {
                            id: item.id,
                            status: ExtractStatus::Done,
                        });
                    }
                    Err(e) if e == "__STOPPED__" => {
                        if let Ok(mut c) = cnt.lock() {
                            c.2 += 1;
                        }
                        let _ = fs::remove_file(&part_path);
                        send_log(&tx_w, format!("[{}] 已取消提取", item.name));
                        let _ = tx_w.send(ExtractEvent::Status {
                            id: item.id,
                            status: ExtractStatus::Skipped,
                        });
                    }
                    Err(e) => {
                        if let Ok(mut c) = cnt.lock() {
                            c.1 += 1;
                        }
                        let _ = fs::remove_file(&part_path);
                        send_log(&tx_w, format!("[{}] 提取失败: {}", item.name, e));
                        let _ = tx_w.send(ExtractEvent::Status {
                            id: item.id,
                            status: ExtractStatus::Failed(e),
                        });
                    }
                }
            });
            handles.push(h);
        }

        for h in handles {
            let _ = h.join();
        }

        let (success, failed, skipped) = counters.lock().map(|c| *c).unwrap_or((0, 0, 0));
        send_log(
            &tx,
            format!(
                "提取结束：成功 {}，失败 {}，跳过 {}",
                success, failed, skipped
            ),
        );
        let _ = tx.send(ExtractEvent::Finished {
            success,
            failed,
            skipped,
        });
    });

    ExtractHandle { rx, stop_all }
}

fn extract_installer_file(
    src: &Path,
    part_dest: &Path,
    final_dest: &Path,
    total_bytes: u64,
    move_file: bool,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<ExtractEvent>,
) -> Result<(), String> {
    if src == final_dest {
        return Ok(());
    }
    let fname = src
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let verb = if move_file { "移动" } else { "复制" };
    send_log(tx, format!("正在{}原安装包: {}", verb, fname));

    // 同盘极速移动：仅当目标尚不存在时才直接 rename；若目标已存在则先完整写 .part 再原子替换，绝不提前误删旧包
    if move_file && !final_dest.exists() && fs::rename(src, final_dest).is_ok() {
        let _ = tx.send(ExtractEvent::Progress {
            item_frac: 1.0,
            detail: format!("已移动 {}", fname),
        });
        return Ok(());
    }

    // 分块 1MB 写入 .part 临时文件：支持实时进度条、随时取消与原子替换
    let mut reader = File::open(src).map_err(|e| format!("打开源文件失败: {}", e))?;
    let mut writer = File::create(part_dest).map_err(|e| format!("创建临时文件失败: {}", e))?;
    let mut buf = vec![0u8; 1024 * 1024];
    let mut copied = 0u64;
    let total = total_bytes.max(1);
    let mut last_report = std::time::Instant::now();

    loop {
        if stop_flag.load(Ordering::SeqCst) {
            return Err("__STOPPED__".to_string());
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("读取源文件失败: {}", e))?;
        if n == 0 {
            break;
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("写入目标文件失败: {}", e))?;
        copied += n as u64;

        if last_report.elapsed().as_millis() >= 100 || copied >= total {
            let frac = (copied as f32 / total as f32).clamp(0.0, 1.0);
            let _ = tx.send(ExtractEvent::Progress {
                item_frac: frac,
                detail: format!(
                    "{} {} ({:.1}/{:.1} MB)",
                    verb,
                    fname,
                    copied as f64 / (1024.0 * 1024.0),
                    total as f64 / (1024.0 * 1024.0)
                ),
            });
            last_report = std::time::Instant::now();
        }
    }

    writer
        .flush()
        .map_err(|e| format!("刷盘写入失败: {}", e))?;
    drop(writer);
    drop(reader);

    replace_file_safely(part_dest, final_dest)?;

    if move_file {
        fs::remove_file(src).map_err(|e| format!("已复制到软件包，但删除原文件失败: {}", e))?;
    }
    Ok(())
}

/// 快速探测一个 `.zip` 是否为「套壳安装包」（内部仅含 1 个 `.exe` 或 `.msi`，无 `.dll` 与 `.panda-main.txt`，
/// 且文件总数 <= 6，排除绿色便携软件目录）。命中时返回 `(entry_index, file_name, uncompressed_size)`。
fn inspect_wrapped_installer_in_zip(zip_path: &Path) -> Option<(usize, String, u64)> {
    let f = File::open(zip_path).ok()?;
    let mut archive = zip::ZipArchive::new(f).ok()?;
    let mut installer_hit: Option<(usize, String, u64)> = None;
    let mut installer_count = 0usize;
    let mut file_count = 0usize;

    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index_raw(i) else {
            continue;
        };
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let fname = rel.file_name().and_then(|s| s.to_str())?;
        if fname.eq_ignore_ascii_case(PANDA_MAIN_MARKER) {
            return None;
        }
        file_count += 1;
        if file_count > 6 {
            return None;
        }
        if let Some(ext) = rel.extension().and_then(|s| s.to_str()) {
            if ext.eq_ignore_ascii_case("dll")
                || ext.eq_ignore_ascii_case("pak")
                || ext.eq_ignore_ascii_case("asar")
            {
                return None;
            }
            if ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("msi") {
                installer_count += 1;
                if installer_count > 1 {
                    return None;
                }
                installer_hit = Some((i, fname.to_string(), entry.size()));
            }
        }
    }

    if installer_count == 1 {
        installer_hit
    } else {
        None
    }
}

/// 将套壳 ZIP 内的单个 `.exe` / `.msi` 直接流式抽出并原子落盘到 `packages/`，省去多余 ZIP 外壳
#[allow(clippy::too_many_arguments)]
fn extract_wrapped_installer_from_zip(
    zip_path: &Path,
    entry_idx: usize,
    inner_name: &str,
    inner_size: u64,
    part_dest: &Path,
    final_dest: &Path,
    move_source: bool,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<ExtractEvent>,
) -> Result<(), String> {
    const MAX_UNWRAP_BYTES: u64 = 16 * 1024 * 1024 * 1024;
    if inner_size > MAX_UNWRAP_BYTES {
        return Err("套壳安装包体积超出安全上限 (16 GB)".to_string());
    }
    send_log(
        tx,
        format!(
            "检测到套壳 ZIP，正在直接抽出内部安装包: {}",
            inner_name
        ),
    );
    let src_file = File::open(zip_path).map_err(|e| format!("打开套壳 ZIP 失败: {}", e))?;
    let mut archive =
        zip::ZipArchive::new(src_file).map_err(|e| format!("解析套壳 ZIP 失败: {}", e))?;
    let mut entry = archive
        .by_index(entry_idx)
        .map_err(|e| format!("读取套壳内部安装包失败: {}", e))?;

    let out_file = File::create(part_dest).map_err(|e| format!("创建目标文件失败: {}", e))?;
    let mut writer = BufWriter::with_capacity(4 * 1024 * 1024, out_file);
    let mut buf = vec![0u8; 1024 * 1024];
    let mut copied = 0u64;
    let total = inner_size.max(1);
    let mut last_report = std::time::Instant::now();

    loop {
        if stop_flag.load(Ordering::SeqCst) {
            return Err("__STOPPED__".to_string());
        }
        let n = entry
            .read(&mut buf)
            .map_err(|e| format!("解压套壳内部安装包失败: {}", e))?;
        if n == 0 {
            break;
        }
        copied = copied.saturating_add(n as u64);
        if copied > MAX_UNWRAP_BYTES {
            return Err("解压体积超出安全上限 (16 GB)".to_string());
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("写入安装包失败: {}", e))?;
        if last_report.elapsed().as_millis() >= 100 || copied >= total {
            let frac = (copied as f32 / total as f32).clamp(0.0, 1.0);
            let _ = tx.send(ExtractEvent::Progress {
                item_frac: frac,
                detail: format!(
                    "抽出 {} ({:.1}/{:.1} MB)",
                    inner_name,
                    copied as f64 / (1024.0 * 1024.0),
                    total as f64 / (1024.0 * 1024.0)
                ),
            });
            last_report = std::time::Instant::now();
        }
    }

    writer
        .flush()
        .map_err(|e| format!("刷盘写入失败: {}", e))?;
    drop(writer);
    drop(entry);
    drop(archive);

    replace_file_safely(part_dest, final_dest)?;
    if move_source {
        let _ = fs::remove_file(zip_path);
    }
    Ok(())
}

/// 安全替换目标文件（带短重试，避免杀软/资源管理器瞬时占用导致重命名失败）
fn replace_file_safely(part_path: &Path, final_dest: &Path) -> Result<(), String> {
    if fs::rename(part_path, final_dest).is_ok() {
        return Ok(());
    }
    for attempt in 0..3 {
        if final_dest.exists() {
            let _ = fs::remove_file(final_dest);
        }
        match fs::rename(part_path, final_dest) {
            Ok(()) => return Ok(()),
            Err(e) if attempt == 2 => {
                return Err(format!("原子落盘重命名失败: {}", e));
            }
            Err(_) => {
                thread::sleep(std::time::Duration::from_millis(120));
            }
        }
    }
    Err("原子落盘重命名失败".to_string())
}

fn pack_single_exe_to_zip(
    exe_path: &Path,
    dest_zip: &Path,
    total_bytes: u64,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<ExtractEvent>,
) -> Result<(), String> {
    let exe_name = exe_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "无法读取文件名".to_string())?;
    send_log(tx, format!("正在打包单文件绿色包: {}", exe_name));

    let out_file = File::create(dest_zip).map_err(|e| format!("创建 ZIP 失败: {}", e))?;
    let buffered = BufWriter::with_capacity(1024 * 1024, out_file);
    let mut zip_writer = zip::ZipWriter::new(buffered);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true);

    // 写入入口标记
    zip_writer
        .start_file(PANDA_MAIN_MARKER, options)
        .map_err(|e| format!("写入入口标记失败: {}", e))?;
    zip_writer
        .write_all(exe_name.as_bytes())
        .map_err(|e| format!("写入入口标记失败: {}", e))?;

    // 分块写入单文件 exe，支持实时进度条与随时取消
    zip_writer
        .start_file(exe_name, options)
        .map_err(|e| format!("写入 ZIP 条目失败: {}", e))?;
    let mut f = File::open(exe_path).map_err(|e| format!("读取源文件失败: {}", e))?;
    let mut buf = vec![0u8; 1024 * 1024];
    let mut copied = 0u64;
    let total = total_bytes.max(1);
    let mut last_report = std::time::Instant::now();
    loop {
        if stop_flag.load(Ordering::SeqCst) {
            return Err("__STOPPED__".to_string());
        }
        let n = f
            .read(&mut buf)
            .map_err(|e| format!("读取源文件失败: {}", e))?;
        if n == 0 {
            break;
        }
        zip_writer
            .write_all(&buf[..n])
            .map_err(|e| format!("压缩写入失败: {}", e))?;
        copied += n as u64;
        if last_report.elapsed().as_millis() >= 80 || copied >= total {
            let frac = (copied as f32 / total as f32).clamp(0.0, 0.99);
            let _ = tx.send(ExtractEvent::Progress {
                item_frac: frac,
                detail: format!(
                    "打包 {} ({:.1}/{:.1} MB)",
                    exe_name,
                    copied as f64 / (1024.0 * 1024.0),
                    total as f64 / (1024.0 * 1024.0)
                ),
            });
            last_report = std::time::Instant::now();
        }
    }

    let mut finished = zip_writer
        .finish()
        .map_err(|e| format!("完成 ZIP 封装失败: {}", e))?;
    finished
        .flush()
        .map_err(|e| format!("刷盘写入失败: {}", e))?;
    Ok(())
}

/// 单个桌面快捷方式目录打包体积安全熔断上限（6 GiB），允许 DevEco 等大型 IDE 正常打包，同时防止 76 GB 游戏库撑爆磁盘
const MAX_PACK_DIR_BYTES: u64 = 6 * 1024 * 1024 * 1024;

fn pack_dir_to_zip(
    app_dir: &Path,
    main_exe_rel: &str,
    estimated_total_bytes: u64,
    dest_zip: &Path,
    fast_pack_store: bool,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<ExtractEvent>,
) -> Result<(), String> {
    let dir_name = app_dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    send_log(
        tx,
        format!(
            "正在{}打包目录为 ZIP: {}",
            if fast_pack_store { "极速" } else { "压缩" },
            app_dir.display()
        ),
    );

    let out_file = File::create(dest_zip).map_err(|e| format!("创建 ZIP 失败: {}", e))?;
    // 4MB 写缓冲大幅减少磁盘系统调用，跑满 SSD 顺序写入吞吐
    let buffered_out = BufWriter::with_capacity(4 * 1024 * 1024, out_file);
    let mut zip_writer = zip::ZipWriter::new(buffered_out);

    let store_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .large_file(true);
    let deflate_opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(6))
        .large_file(true);

    // 写入主程序入口相对路径标记，方便重装解压时 100% 精准建桌面快捷方式
    zip_writer
        .start_file(PANDA_MAIN_MARKER, store_opts)
        .map_err(|e| format!("写入入口标记失败: {}", e))?;
    zip_writer
        .write_all(main_exe_rel.as_bytes())
        .map_err(|e| format!("写入入口标记失败: {}", e))?;

    let mut stack = vec![app_dir.to_path_buf()];
    let mut buf = vec![0u8; 1024 * 1024];
    let mut skipped_locked = 0usize;
    let mut processed_bytes = 0u64;
    let total_est = estimated_total_bytes.max(1);
    let mut last_report = std::time::Instant::now();
    let dest_zip_parent = dest_zip.parent();

    while let Some(dir) = stack.pop() {
        if stop_flag.load(Ordering::SeqCst) {
            return Err("__STOPPED__".to_string());
        }
        // 防止递归打包：若目标 packages 目录恰好位于被打包目录内，直接跳过
        if dest_zip_parent.is_some_and(|p| p == dir) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == dest_zip {
                continue;
            }
            if entry
                .file_type()
                .map(|t| t.is_symlink())
                .unwrap_or(false)
            {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                if should_skip_cache_dir(&file_name) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if should_skip_junk_file(&file_name) || file_name.to_ascii_lowercase().ends_with(".part")
            {
                continue;
            }

            let Ok(rel) = path.strip_prefix(app_dir) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");

            let Ok(mut f) = File::open(&path) else {
                let is_critical_bin = path
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(|e| {
                        matches!(
                            e.to_ascii_lowercase().as_str(),
                            "exe" | "dll" | "pak" | "asar"
                        )
                    })
                    .unwrap_or(false);
                if is_critical_bin {
                    return Err(format!(
                        "核心程序文件被占用无法读取（{}），请先关闭正在运行的该软件后重试",
                        rel_str
                    ));
                }
                skipped_locked += 1;
                continue;
            };

            // 极速模式全部 Stored 直存（零 CPU 压缩开销）；省空间模式也自动对已压缩媒体/归档跳过重复压缩
            let opts = if fast_pack_store || is_already_compressed_ext(&path) {
                store_opts
            } else {
                deflate_opts
            };

            zip_writer
                .start_file(&rel_str, opts)
                .map_err(|e| format!("添加 ZIP 文件失败 ({}): {}", rel_str, e))?;

            loop {
                if stop_flag.load(Ordering::SeqCst) {
                    return Err("__STOPPED__".to_string());
                }
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        processed_bytes = processed_bytes.saturating_add(n as u64);
                        if processed_bytes > MAX_PACK_DIR_BYTES {
                            return Err(format!(
                                "目录体积超过 6 GB 安全上限（{} 可能含游戏库/影音或非本体大文件），已自动熔断保护磁盘；请改用官方安装包",
                                dir_name
                            ));
                        }
                        zip_writer
                            .write_all(&buf[..n])
                            .map_err(|e| format!("写入 ZIP 数据失败: {}", e))?;
                        if last_report.elapsed().as_millis() >= 80 {
                            let frac = (processed_bytes as f32 / total_est as f32).clamp(0.0, 0.99);
                            let _ = tx.send(ExtractEvent::Progress {
                                item_frac: frac,
                                detail: format!(
                                    "打包 {} ({:.1} MB)",
                                    dir_name,
                                    processed_bytes as f64 / (1024.0 * 1024.0)
                                ),
                            });
                            last_report = std::time::Instant::now();
                        }
                    }
                    Err(e) => {
                        // 已向 ZIP 写入条目头/部分内容时读取中断必须报错终止，杜绝生成截断损坏包
                        return Err(format!(
                            "读取文件时被占用中断（{}），请先关闭该软件后重试: {}",
                            rel_str, e
                        ));
                    }
                }
            }
        }
    }

    let mut finished_buf = zip_writer
        .finish()
        .map_err(|e| format!("封包完成失败: {}", e))?;
    finished_buf
        .flush()
        .map_err(|e| format!("刷盘写入失败: {}", e))?;

    if skipped_locked > 0 {
        send_log(
            tx,
            format!("提示：跳过了 {} 个正在被占用/锁定的运行中文件", skipped_locked),
        );
    }
    Ok(())
}

fn is_already_compressed_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "asar"
            | "pak"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "mp3"
            | "mp4"
            | "wav"
            | "ogg"
            | "zip"
            | "7z"
            | "rar"
            | "gz"
            | "br"
            | "zst"
            | "woff"
            | "woff2"
            | "cab"
            | "msi"
            | "pdf"
    )
}

/// 解析用户桌面、公共桌面、下载目录（通过 SHGetKnownFolderPath 兼容 Win10/11 OneDrive 重定向与自定义路径）
fn resolve_windows_known_dirs() -> (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>) {
    #[cfg(target_os = "windows")]
    {
        (
            crate::model::win_pos::known_user_desktop(),
            crate::model::win_pos::known_public_desktop(),
            crate::model::win_pos::known_downloads_dir(),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        let user_profile = std::env::var("USERPROFILE").ok().map(PathBuf::from);
        let user_desktop = user_profile
            .as_ref()
            .map(|p| p.join("Desktop"))
            .filter(|p| p.exists());
        let downloads = user_profile
            .as_ref()
            .map(|p| p.join("Downloads"))
            .filter(|p| p.exists());
        (user_desktop, None, downloads)
    }
}

/// 一次性调用 PowerShell COM 枚举用户桌面 + 公共桌面的所有 .lnk 快捷方式
fn enumerate_desktop_shortcuts() -> Vec<RawShortcut> {
    let script = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ws = New-Object -ComObject WScript.Shell
$pairs = @(
  @{ Path = [Environment]::GetFolderPath('Desktop'); Label = '用户桌面' },
  @{ Path = [Environment]::GetFolderPath('CommonDesktopDirectory'); Label = '公共桌面' }
)
$out = @()
$seenDir = @{}
foreach ($p in $pairs) {
  if ([string]::IsNullOrWhiteSpace($p.Path) -or $seenDir.ContainsKey($p.Path)) { continue }
  $seenDir[$p.Path] = $true
  Get-ChildItem -LiteralPath $p.Path -Filter '*.lnk' -File -ErrorAction SilentlyContinue | ForEach-Object {
    try {
      $sc = $ws.CreateShortcut($_.FullName)
      if ($sc.TargetPath) {
        $pv = $null; $fv = $null
        if (Test-Path -LiteralPath $sc.TargetPath) {
          try {
            $vi = [System.Diagnostics.FileVersionInfo]::GetVersionInfo($sc.TargetPath)
            $pv = $vi.ProductVersion
            $fv = $vi.FileVersion
          } catch {}
        }
        $out += [PSCustomObject]@{
          name = $_.BaseName
          target = $sc.TargetPath
          location = $p.Label
          prod_ver = $pv
          file_ver = $fv
        }
      }
    } catch {}
  }
}
if ($out.Count -eq 0) { '[]' } else { $out | ConvertTo-Json -Compress -AsArray }
"#;

    // 兼容 Windows PowerShell 5.1（5.1 没有 ConvertTo-Json -AsArray），通过绝对路径 + EncodedCommand 防止 PATH 劫持
    let script_ps51 = script.replace("-Compress -AsArray", "-Compress");
    let encoded = crate::model::encode_powershell_utf16le_base64(&script_ps51);
    let ps_exe = crate::model::win_system_exe(r"System32\WindowsPowerShell\v1.0\powershell.exe");

    let mut cmd = Command::new(ps_exe);
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-EncodedCommand",
        &encoded,
    ]);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(output) = cmd.output() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() || text == "[]" {
        return Vec::new();
    }

    // PowerShell 5.1 单元素时输出对象而不是数组，这里做兼容解析
    if text.starts_with('[') {
        serde_json::from_str::<Vec<RawShortcut>>(&text).unwrap_or_default()
    } else if text.starts_with('{') {
        serde_json::from_str::<RawShortcut>(&text)
            .map(|one| vec![one])
            .unwrap_or_default()
    } else {
        Vec::new()
    }
}

fn is_system_binary(path: &Path) -> bool {
    let low = path.display().to_string().to_lowercase();
    low.starts_with(r"c:\windows\") || low.contains(r"\windows\system32\")
}

/// 智能判断一个 .lnk 指向的 .exe 是否有安全、独立的软件根目录可打包
fn resolve_safe_app_dir(exe_path: &Path) -> Option<(PathBuf, String)> {
    let mut dir = exe_path.parent()?.to_path_buf();

    // 若 exe 位于 bin / app / application / program / cam / nx_main 或纯版本号目录，尝试往上提一层到真实软件目录
    if let Some(leaf) = dir.file_name().and_then(|s| s.to_str()) {
        let leaf_low = leaf.to_ascii_lowercase();
        let is_sub_bin = matches!(
            leaf_low.as_str(),
            "bin" | "app" | "application" | "program" | "cam" | "nx_main" | "lstyle"
        ) || is_version_dir_name(&leaf_low);

        if is_sub_bin {
            if let Some(parent) = dir.parent() {
                if !is_protected_shared_dir(parent) {
                    dir = parent.to_path_buf();
                }
            }
        }
    }

    if is_protected_shared_dir(&dir) {
        return None;
    }

    let rel = exe_path
        .strip_prefix(&dir)
        .ok()?
        .to_string_lossy()
        .replace('\\', "/");

    Some((dir, rel))
}

fn is_version_dir_name(s: &str) -> bool {
    let trimmed = s.trim_start_matches('v');
    !trimmed.is_empty()
        && trimmed.contains('.')
        && trimmed.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// 保护名单：绝不能把盘符根目录、系统目录、桌面或公共容器目录（如 D:\apps）整目录打包
fn is_protected_shared_dir(dir: &Path) -> bool {
    // 盘符根目录（如 C:\, D:\, E:\）
    if dir.parent().is_none() {
        return true;
    }
    let Some(name) = dir.file_name().and_then(|s| s.to_str()) else {
        return true;
    };
    let low = name.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "windows"
            | "system32"
            | "syswow64"
            | "program files"
            | "program files (x86)"
            | "programdata"
            | "users"
            | "desktop"
            | "downloads"
            | "documents"
            | "appdata"
            | "local"
            | "roaming"
            | "programs"
            | "apps"
            | "software"
            | "portableapps"
            | "tools"
            | "install"
            | "games"
            | "tencent"
            | "google"
            | "microsoft"
    )
}

fn should_skip_cache_dir(dir_name: &str) -> bool {
    let low = dir_name.to_ascii_lowercase();
    matches!(
        low.as_str(),
        // 浏览器 / Electron / GPU / 编译缓存
        "cache"
            | "cache_data"
            | "cacheddata"
            | "cachedextensions"
            | "cachedprofilesdata"
            | "gpucache"
            | "code cache"
            | "dawncache"
            | "dawngraphitecache"
            | "dawnwebgpucache"
            | "grshadercache"
            | "graphitedawncache"
            | "shadercache"
            | "service worker"
            | "wasmttsengine"
            | "shared dictionary"
            // 聊天记录 / 用户数据 / 登录态 / 本地存储（绝不打包隐私数据）
            | "tdata"
            | "user data"
            | "userdata"
            | "local storage"
            | "session storage"
            | "indexeddb"
            | "blob_storage"
            | "webstorage"
            | "partitions"
            | "wechat files"
            | "tencent files"
            | "filerecv"
            | "msg"
            | "chat"
            | "chatdata"
            // 日志 / 崩溃转储 / 临时与更新残留
            | "crashpad"
            | "crashdumps"
            | "dumps"
            | "logs"
            | "log"
            | "temp"
            | "tmp"
            | "update"
            | "updates"
            | "updater"
            | "downloads"
            | "backup"
            | "backups"
            // 游戏平台库 / 已下载游戏本体 / 创意工坊 / 着色器与影音大目录（绝不把几十 GB 游戏打进安装包）
            | "steamapps"
            | "depotcache"
            | "appcache"
            | "workshop"
            | "downloading"
            | "package"
            | "htmlcache"
            | "webcache"
            | "cefcache"
            | "wegameapps"
            | "rail_apps"
            | "epic games"
            | "games"
            | "game"
            | "mods"
            | "saves"
            | "savedgames"
            | "replays"
            | "recordings"
            | "screenshots"
            | "nv_cache"
            | "dx_cache"
            | "media cache"
            | "media cache files"
            | "peak files"
            | "virtual machines"
            | "vms"
            // AI 本地大模型权重与开发巨型缓存目录
            | "models"
            | "checkpoints"
            | "huggingface"
            | "hf_cache"
            | ".ollama"
            | ".cache"
            | ".git"
            | "__pycache__"
    )
}

fn should_skip_junk_file(file_name: &str) -> bool {
    let low = file_name.to_ascii_lowercase();
    low.ends_with(".log")
        || low.ends_with(".dmp")
        || low.ends_with(".bak")
        || low.ends_with(".tmp")
        || low.ends_with(".lock")
        || low.ends_with(".lck")
        || low.ends_with(".pid")
        || low == "thumbs.db"
        || low == "desktop.ini"
}

fn estimate_dir_size(root: &Path, cap_bytes: u64) -> (u64, bool) {
    const MAX_FILES_PROBE: usize = 1500;
    let mut total = 0u64;
    let mut seen_files = 0usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                    if should_skip_cache_dir(name) {
                        continue;
                    }
                }
                stack.push(path);
            } else if let Ok(meta) = entry.metadata() {
                total = total.saturating_add(meta.len());
                seen_files += 1;
                if total >= cap_bytes || seen_files >= MAX_FILES_PROBE {
                    return (total.min(cap_bytes), true);
                }
            }
        }
    }
    (total, false)
}

pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        "app".to_string()
    } else {
        trimmed.to_string()
    }
}

fn send_log(tx: &Sender<ExtractEvent>, msg: String) {
    let ts = Local::now().format("%H:%M:%S");
    let _ = tx.send(ExtractEvent::Log(format!("[{}] {}", ts, msg)));
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_skip_chat_and_cache_dirs() {
        assert!(should_skip_cache_dir("tdata"));
        assert!(should_skip_cache_dir("User Data"));
        assert!(should_skip_cache_dir("WeChat Files"));
        assert!(should_skip_cache_dir("GPUCache"));
        assert!(should_skip_cache_dir("steamapps"));
        assert!(should_skip_cache_dir("SteamApps"));
        assert!(should_skip_cache_dir("depotcache"));
        assert!(should_skip_cache_dir("appcache"));
        assert!(should_skip_cache_dir("workshop"));
        assert!(should_skip_cache_dir("downloading"));
        assert!(should_skip_cache_dir("wegameapps"));
        assert!(should_skip_cache_dir("Virtual Machines"));
        assert!(!should_skip_cache_dir("bin"));
        assert!(!should_skip_cache_dir("resources"));
    }

    #[test]
    fn test_skip_junk_files() {
        assert!(should_skip_junk_file("debug.log"));
        assert!(should_skip_junk_file("crash.dmp"));
        assert!(should_skip_junk_file("ffmpeg.dll.bak"));
        assert!(should_skip_junk_file("app.run.lock"));
        assert!(!should_skip_junk_file("Telegram.exe"));
    }

    #[test]
    fn test_inspect_wrapped_installer_in_zip_distinguishes_portable_apps() {
        let root = std::env::temp_dir().join("panda-unwrap-zip-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        // 1. 套壳安装包 ZIP（仅含 1 个 .exe + 1 个说明文本，无 .dll）-> 应命中拆包
        let wrapped = root.join("devecostudio-windows-26.0.0.851.zip");
        {
            let f = File::create(&wrapped).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zw.start_file("deveco-studio-26.0.0.851.exe", opts).unwrap();
            zw.write_all(b"MZ_FAKE_INSTALLER").unwrap();
            zw.start_file("readme.txt", opts).unwrap();
            zw.write_all(b"ok").unwrap();
            zw.finish().unwrap();
        }
        let hit = inspect_wrapped_installer_in_zip(&wrapped);
        assert!(hit.is_some());
        assert_eq!(
            hit.as_ref().map(|(_, n, _)| n.as_str()),
            Some("deveco-studio-26.0.0.851.exe")
        );

        // 2. 绿色便携软件 ZIP（含 .exe + .dll）-> 绝不拆包，保持 ZIP
        let portable = root.join("portable-tool.zip");
        {
            let f = File::create(&portable).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zw.start_file("tool.exe", opts).unwrap();
            zw.write_all(b"MZ").unwrap();
            zw.start_file("core.dll", opts).unwrap();
            zw.write_all(b"DLL").unwrap();
            zw.finish().unwrap();
        }
        assert!(inspect_wrapped_installer_in_zip(&portable).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize_filename("App:v1/2*3?"), "App_v1_2_3_");
        assert_eq!(sanitize_filename("..."), "app");
    }

    #[test]
    fn test_move_extract_preserves_existing_dest_when_source_missing() {
        let root = std::env::temp_dir().join("panda-move-preserve-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let existing_dest = root.join("existing.exe");
        fs::write(&existing_dest, b"KEEP_ME_SAFE").unwrap();
        let missing_src = root.join("missing.exe");
        let part = root.join("existing.exe.part");
        let (tx, _rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));

        let res = extract_installer_file(&missing_src, &part, &existing_dest, 100, true, &stop, &tx);
        assert!(res.is_err());
        assert_eq!(fs::read(&existing_dest).unwrap(), b"KEEP_ME_SAFE");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_pack_single_exe_respects_stop_flag() {
        let root = std::env::temp_dir().join("panda-single-stop-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let src = root.join("tool.exe");
        fs::write(&src, vec![0u8; 4096]).unwrap();
        let dest = root.join("tool.zip");
        let (tx, _rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(true));

        let res = pack_single_exe_to_zip(&src, &dest, 4096, &stop, &tx);
        assert_eq!(res.err().as_deref(), Some("__STOPPED__"));
        let _ = fs::remove_dir_all(&root);
    }
}
