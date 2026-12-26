mod exe_msi;
mod msi_probe;
mod report;
mod shortcut;
mod win_job;
mod zip_engine;

use crate::desktop::sanitize_filename;
use crate::model::{
    clean_install_name, install_subdir_name, AppItem, InstallStatus, InstallerKind,
};
use chrono::Local;
use exe_msi::{install_exe_with_retry, install_msi};
use report::{explain_exit_code, explain_io_error, write_troubleshooting_report};
use shortcut::{create_desktop_shortcuts_batch, sanitize_ps_single_quoted};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;
use zip_engine::{cleanup_stage_dir, install_zip, PANDA_STAGE_DIR_NAME};

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

type DirLockTable = Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>;

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    ItemStatus { rel_path: String, status: InstallStatus },
    Log(String),
    Finished {
        success: usize,
        failed: usize,
        skipped: usize,
        reboot_items: Vec<String>,
        failed_details: Vec<(String, String)>,
        report_path: Option<PathBuf>,
    },
}

struct TaskRecord {
    name: String,
    kind: String,
    package_path: String,
    silent_args: String,
    outcome: String,
    reason: Option<String>,
}

struct PendingZipInstaller {
    /// 原始 ZIP 任务项（用于回写 UI 状态与排查报告）
    orig_item: AppItem,
    /// 已移入独立临时暂存目录的真实安装程序路径（避免与 /DIR= 目标安装目录冲突或残留垃圾文件）
    installer_path: PathBuf,
    /// 安装完毕后自动清理的临时暂存目录
    stage_dir: Option<PathBuf>,
    /// 探测到的安装引擎类型
    detected_kind: InstallerKind,
}

struct SharedState {
    success: usize,
    failed: usize,
    skipped: usize,
    reboot_items: Vec<String>,
    warning_details: Vec<(String, String)>,
    failed_details: Vec<(String, String)>,
    task_records: Vec<TaskRecord>,
    session_logs: Vec<String>,
    pending_shortcuts: Vec<(String, PathBuf)>,
    pending_zip_installers: Vec<PendingZipInstaller>,
}

impl SharedState {
    fn new() -> Self {
        Self {
            success: 0,
            failed: 0,
            skipped: 0,
            reboot_items: Vec::new(),
            warning_details: Vec::new(),
            failed_details: Vec::new(),
            task_records: Vec::new(),
            session_logs: Vec::new(),
            pending_shortcuts: Vec::new(),
            pending_zip_installers: Vec::new(),
        }
    }
}

pub struct InstallHandle {
    pub rx: Receiver<WorkerEvent>,
    /// 递增版本号式跳过控制：仅作用于 EXE/MSI 串行通道，绝不误杀并发解压中的 ZIP 任务
    pub skip_gen: Arc<AtomicU64>,
    /// 按 rel_path 精准跳过单个正在运行的任务（支持并发 ZIP 行内精准跳过与 EXE 跳过）
    pub skip_targets: Arc<Mutex<HashSet<String>>>,
    pub stop_all: Arc<AtomicBool>,
}

fn is_target_skipped(rel_path: &str, skip_targets: &Arc<Mutex<HashSet<String>>>) -> bool {
    skip_targets
        .lock()
        .map(|set| set.contains(rel_path))
        .unwrap_or(false)
}

/// 启动两阶段安装调度引擎：
/// - 阶段 1（ZIP 绿色包并发解压池）：按 `zip_concurrency`（1~4 线程）并行解压全部 ZIP 包并等待完全落盘，
///   避免与 EXE/MSI 安装并发争夺低配虚拟机磁盘 I/O 及 Defender 扫描锁导致 NSIS 退出码 2
/// - 阶段 2（EXE / MSI 串行安装通道）：严格单线程顺序执行全部 EXE/MSI 与 ZIP 套壳安装包
///   （杜绝 Windows msiexec 1618 全局锁冲突）
/// - 收尾阶段：分批（每批 20 个）创建全部 ZIP 桌面快捷方式并生成排查报告
pub fn start_install_queue(
    items: Vec<AppItem>,
    install_dir: String,
    apply_install_dir: bool,
    create_shortcut_for_zip: bool,
    zip_concurrency: usize,
    log_file_path: PathBuf,
) -> InstallHandle {
    let (tx, rx) = mpsc::channel();
    let skip_gen = Arc::new(AtomicU64::new(0));
    let skip_targets = Arc::new(Mutex::new(HashSet::new()));
    let stop_all = Arc::new(AtomicBool::new(false));

    let skip_flag = Arc::clone(&skip_gen);
    let skip_targets_flag = Arc::clone(&skip_targets);
    let stop_flag = Arc::clone(&stop_all);
    let zip_threads = zip_concurrency.clamp(1, 4);

    thread::spawn(move || {
        let started_at = Local::now();
        let started_instant = Instant::now();
        let shared = Arc::new(Mutex::new(SharedState::new()));
        let log_path = Arc::new(log_file_path);
        let target_root = PathBuf::from(install_dir.trim());

        #[cfg(target_os = "windows")]
        let free_before = crate::model::win_pos::disk_space_for_path(&target_root);
        #[cfg(not(target_os = "windows"))]
        let free_before: Option<(u64, u64)> = None;

        #[cfg(target_os = "windows")]
        let temp_free_before = query_distinct_temp_drive_space(&target_root);
        #[cfg(not(target_os = "windows"))]
        let temp_free_before: Option<(char, u64, u64)> = None;

        let mut space_note = free_before
            .map(|(avail, total)| {
                format!(
                    "（目标盘剩余 {} / 总计 {}）",
                    crate::model::format_bytes_human(avail),
                    crate::model::format_bytes_human(total)
                )
            })
            .unwrap_or_default();
        if let Some((temp_drv, avail, total)) = temp_free_before {
            space_note.push_str(&format!(
                "（系统临时盘 %TEMP% {}:\\ 剩余 {} / 总计 {}）",
                temp_drv,
                crate::model::format_bytes_human(avail),
                crate::model::format_bytes_human(total)
            ));
        }

        // 拆分为 ZIP 并发队列 与 EXE/MSI 串行队列
        let mut zip_items = VecDeque::new();
        let mut installer_items = Vec::new();
        for it in items {
            if it.kind == InstallerKind::ZipPortable {
                zip_items.push_back(it);
            } else {
                installer_items.push(it);
            }
        }
        let total_tasks = zip_items.len() + installer_items.len();
        let actual_zip_workers = zip_threads.min(zip_items.len().max(1));

        log_shared(
            &tx,
            &log_path,
            &shared,
            format!(
                "开始两阶段批量安装：共 {} 项（阶段 1：ZIP {} 项 @ {} 并发解压 -> 阶段 2：EXE/MSI {} 项 @ 串行安装），目标目录: {}{}",
                total_tasks,
                zip_items.len(),
                actual_zip_workers,
                installer_items.len(),
                install_dir,
                space_note
            ),
        );

        // 先校验目标安装根目录可写，避免整批任务因盘符只读/无权限逐个失败
        let needs_install_dir = !zip_items.is_empty() || apply_install_dir;
        if needs_install_dir
            && !install_dir.trim().is_empty()
            && !crate::model::is_dir_writable(&target_root)
        {
            let err_msg = format!(
                "目标目录无写入权限或磁盘只读（{}），请点顶部「安装到」切换到其他可用磁盘",
                target_root.display()
            );
            log_shared(&tx, &log_path, &shared, err_msg.clone());
            for item in zip_items.into_iter().chain(installer_items) {
                record_outcome(
                    &tx,
                    &log_path,
                    &shared,
                    item,
                    InstallOutcome::failed_msg(err_msg.clone()),
                );
            }
            finish_and_report(
                &tx,
                &log_path,
                &shared,
                started_at,
                started_instant,
                &install_dir,
                actual_zip_workers,
                free_before,
                free_before,
                temp_free_before,
                temp_free_before,
            );
            return;
        }

        // 阶段 1：先完成全部 ZIP 多线程并发解压（按目标目录哈希加独立互斥锁，防止同名目录并发覆盖竞态）
        if !zip_items.is_empty() {
            log_shared(
                &tx,
                &log_path,
                &shared,
                format!(
                    "阶段 1：开始并发解压 {} 个 ZIP 包（{} 线程）...",
                    zip_items.len(),
                    actual_zip_workers
                ),
            );
            let mut zip_handles = Vec::new();
            let zip_queue = Arc::new(Mutex::new(zip_items));
            let dir_locks: DirLockTable = Arc::new(Mutex::new(HashMap::new()));
            for worker_idx in 0..actual_zip_workers {
                let q = Arc::clone(&zip_queue);
                let locks_w = Arc::clone(&dir_locks);
                let tx_w = tx.clone();
                let lp_w = Arc::clone(&log_path);
                let sh_w = Arc::clone(&shared);
                let sk_targets_w = Arc::clone(&skip_targets_flag);
                let st_w = Arc::clone(&stop_flag);
                let dir_w = install_dir.clone();

                let h = thread::spawn(move || {
                    let _ = worker_idx;
                    loop {
                        let next_item = q.lock().ok().and_then(|mut guard| guard.pop_front());
                        let Some(item) = next_item else {
                            break;
                        };
                        if st_w.load(Ordering::SeqCst) {
                            record_outcome(&tx_w, &lp_w, &sh_w, item, InstallOutcome::Stopped);
                            continue;
                        }
                        if is_target_skipped(&item.rel_path, &sk_targets_w) {
                            record_outcome(&tx_w, &lp_w, &sh_w, item, InstallOutcome::Skipped);
                            continue;
                        }

                        let _ = tx_w.send(WorkerEvent::ItemStatus {
                            rel_path: item.rel_path.clone(),
                            status: InstallStatus::Installing,
                        });
                        log_shared(
                            &tx_w,
                            &lp_w,
                            &sh_w,
                            format!("正在解压 [{}] ({})...", item.name, item.kind.label()),
                        );

                        let outcome = install_zip(
                            &item,
                            &dir_w,
                            create_shortcut_for_zip,
                            &sk_targets_w,
                            &st_w,
                            &locks_w,
                            &tx_w,
                            &lp_w,
                            &sh_w,
                        );
                        match outcome {
                            InstallOutcome::DeferredInstaller {
                                installer_path,
                                stage_dir,
                                detected_kind,
                            } => {
                                log_shared(
                                    &tx_w,
                                    &lp_w,
                                    &sh_w,
                                    format!(
                                        "[{}] 识别为 ZIP 套壳安装包（{} -> {}），将在阶段 2 安装通道自动执行安装",
                                        item.name,
                                        installer_path
                                            .file_name()
                                            .unwrap_or_default()
                                            .to_string_lossy(),
                                        detected_kind.label()
                                    ),
                                );
                                if let Ok(mut st) = sh_w.lock() {
                                    st.pending_zip_installers.push(PendingZipInstaller {
                                        orig_item: item,
                                        installer_path,
                                        stage_dir,
                                        detected_kind,
                                    });
                                }
                            }
                            other => record_outcome(&tx_w, &lp_w, &sh_w, item, other),
                        }
                    }
                });
                zip_handles.push(h);
            }
            for h in zip_handles {
                let _ = h.join();
            }
            log_shared(
                &tx,
                &log_path,
                &shared,
                "阶段 1 完成：全部 ZIP 解压已结束".to_string(),
            );
        }

        // 阶段 2：全部 ZIP 解压结束后，再启动 EXE / MSI 严格串行安装通道（避免与解压 I/O 及 Defender 抢锁）
        if !installer_items.is_empty() {
            log_shared(
                &tx,
                &log_path,
                &shared,
                format!(
                    "阶段 2：开始串行执行 {} 个 EXE/MSI 安装程序...",
                    installer_items.len()
                ),
            );
            for item in installer_items {
                if stop_flag.load(Ordering::SeqCst) {
                    record_outcome(&tx, &log_path, &shared, item, InstallOutcome::Stopped);
                    continue;
                }
                if is_target_skipped(&item.rel_path, &skip_targets_flag) {
                    record_outcome(&tx, &log_path, &shared, item, InstallOutcome::Skipped);
                    continue;
                }

                let my_skip_gen = skip_flag.load(Ordering::SeqCst);
                let _ = tx.send(WorkerEvent::ItemStatus {
                    rel_path: item.rel_path.clone(),
                    status: InstallStatus::Installing,
                });
                log_shared(
                    &tx,
                    &log_path,
                    &shared,
                    format!("正在安装 [{}] ({})...", item.name, item.kind.label()),
                );

                #[cfg(target_os = "windows")]
                let pre_space_err = if apply_install_dir {
                    check_disk_space_for_item(&item, &target_root)
                } else {
                    None
                };
                #[cfg(not(target_os = "windows"))]
                let pre_space_err: Option<String> = None;

                #[cfg(target_os = "windows")]
                if pre_space_err.is_none() {
                    if let Some(temp_warn) = check_temp_space_warning_for_item(&item, &target_root) {
                        log_shared(&tx, &log_path, &shared, temp_warn);
                    }
                }

                let outcome = if let Some(space_err) = pre_space_err {
                    InstallOutcome::failed_msg(space_err)
                } else if item.kind == InstallerKind::Msi {
                    attach_post_install_warning(
                        install_msi(
                            &item,
                            &install_dir,
                            apply_install_dir,
                            my_skip_gen,
                            &skip_flag,
                            &skip_targets_flag,
                            &stop_flag,
                            &tx,
                            &log_path,
                            &shared,
                        ),
                        &item,
                        &install_dir,
                        apply_install_dir,
                    )
                } else {
                    attach_post_install_warning(
                        install_exe_with_retry(
                            &item,
                            &install_dir,
                            apply_install_dir,
                            my_skip_gen,
                            &skip_flag,
                            &skip_targets_flag,
                            &stop_flag,
                            &tx,
                            &log_path,
                            &shared,
                        ),
                        &item,
                        &install_dir,
                        apply_install_dir,
                    )
                };
                record_outcome(&tx, &log_path, &shared, item, outcome);
            }
        }

        // 阶段 2 收尾：串行执行从 ZIP 内部自动识别出的套壳安装包（避免并发抢占 Windows 安装锁）
        let deferred_installers: Vec<PendingZipInstaller> = shared
            .lock()
            .map(|mut s| std::mem::take(&mut s.pending_zip_installers))
            .unwrap_or_default();
        for pending in deferred_installers {
            let orig = pending.orig_item;
            let stage_dir = pending.stage_dir;
            if stop_flag.load(Ordering::SeqCst) {
                if let Some(ref sd) = stage_dir {
                    cleanup_stage_dir(sd);
                }
                record_outcome(&tx, &log_path, &shared, orig, InstallOutcome::Stopped);
                continue;
            }
            if is_target_skipped(&orig.rel_path, &skip_targets_flag) {
                if let Some(ref sd) = stage_dir {
                    cleanup_stage_dir(sd);
                }
                record_outcome(&tx, &log_path, &shared, orig, InstallOutcome::Skipped);
                continue;
            }
            let my_skip_gen = skip_flag.load(Ordering::SeqCst);
            let mut run_item = orig.clone();
            run_item.full_path = pending.installer_path;
            run_item.kind = pending.detected_kind;
            if run_item.silent_args.trim().is_empty() {
                run_item.silent_args = run_item.kind.default_silent_args().to_string();
            }
            log_shared(
                &tx,
                &log_path,
                &shared,
                format!(
                    "开始自动安装套壳包 [{}] ({})...",
                    run_item.name,
                    run_item.kind.label()
                ),
            );
            #[cfg(target_os = "windows")]
            let pre_space_err = if apply_install_dir {
                check_disk_space_for_item(&run_item, &target_root)
            } else {
                None
            };
            #[cfg(not(target_os = "windows"))]
            let pre_space_err: Option<String> = None;

            #[cfg(target_os = "windows")]
            if pre_space_err.is_none() {
                if let Some(temp_warn) = check_temp_space_warning_for_item(&run_item, &target_root)
                {
                    log_shared(&tx, &log_path, &shared, temp_warn);
                }
            }

            let outcome = if let Some(space_err) = pre_space_err {
                InstallOutcome::failed_msg(space_err)
            } else if run_item.kind == InstallerKind::Msi {
                attach_post_install_warning(
                    install_msi(
                        &run_item,
                        &install_dir,
                        apply_install_dir,
                        my_skip_gen,
                        &skip_flag,
                        &skip_targets_flag,
                        &stop_flag,
                        &tx,
                        &log_path,
                        &shared,
                    ),
                    &run_item,
                    &install_dir,
                    apply_install_dir,
                )
            } else {
                attach_post_install_warning(
                    install_exe_with_retry(
                        &run_item,
                        &install_dir,
                        apply_install_dir,
                        my_skip_gen,
                        &skip_flag,
                        &skip_targets_flag,
                        &stop_flag,
                        &tx,
                        &log_path,
                        &shared,
                    ),
                    &run_item,
                    &install_dir,
                    apply_install_dir,
                )
            };
            // 安装完成后自动清理暂存目录（并在父级 .panda-stage 为空时一并清理）
            if let Some(ref sd) = stage_dir {
                cleanup_stage_dir(sd);
            }
            record_outcome(&tx, &log_path, &shared, orig, outcome);
        }

        // 兜底清扫目标目录下的空 .panda-stage 根目录（fs::remove_dir 仅在为空时成功，并发安全）
        if !install_dir.trim().is_empty() {
            let stage_root = target_root.join(PANDA_STAGE_DIR_NAME);
            if stage_root.is_dir() {
                let _ = fs::remove_dir(&stage_root);
            }
        }

        // 批量创建全部 ZIP 桌面快捷方式（每批 20 个，避免命令行过长）
        if create_shortcut_for_zip {
            let shortcuts: Vec<(String, PathBuf)> = shared
                .lock()
                .map(|mut s| std::mem::take(&mut s.pending_shortcuts))
                .unwrap_or_default();
            if !shortcuts.is_empty() {
                log_shared(
                    &tx,
                    &log_path,
                    &shared,
                    format!("正在批量创建 {} 个桌面快捷方式...", shortcuts.len()),
                );
                match create_desktop_shortcuts_batch(&shortcuts) {
                    Ok(ok_cnt) => log_shared(
                        &tx,
                        &log_path,
                        &shared,
                        format!("批量创建桌面快捷方式完成（共 {} 个）", ok_cnt),
                    ),
                    Err(e) => log_shared(
                        &tx,
                        &log_path,
                        &shared,
                        format!("批量创建桌面快捷方式部分失败（不影响使用）: {}", e),
                    ),
                }
            }
        }

        #[cfg(target_os = "windows")]
        let free_after = crate::model::win_pos::disk_space_for_path(&target_root);
        #[cfg(not(target_os = "windows"))]
        let free_after: Option<(u64, u64)> = None;

        #[cfg(target_os = "windows")]
        let temp_free_after = query_distinct_temp_drive_space(&target_root);
        #[cfg(not(target_os = "windows"))]
        let temp_free_after: Option<(char, u64, u64)> = None;

        finish_and_report(
            &tx,
            &log_path,
            &shared,
            started_at,
            started_instant,
            &install_dir,
            actual_zip_workers,
            free_before,
            free_after,
            temp_free_before,
            temp_free_after,
        );
    });

    InstallHandle {
        rx,
        skip_gen,
        skip_targets,
        stop_all,
    }
}

enum InstallOutcome {
    Success {
        reboot_required: bool,
        warning: Option<String>,
    },
    Skipped,
    Stopped,
    Failed {
        code: Option<i32>,
        msg: String,
    },
    DeferredInstaller {
        installer_path: PathBuf,
        stage_dir: Option<PathBuf>,
        detected_kind: InstallerKind,
    },
}

impl InstallOutcome {
    fn ok() -> Self {
        Self::Success {
            reboot_required: false,
            warning: None,
        }
    }

    fn failed_msg(msg: impl Into<String>) -> Self {
        Self::Failed {
            code: None,
            msg: msg.into(),
        }
    }

    fn failed_code(code: i32, msg: impl Into<String>) -> Self {
        Self::Failed {
            code: Some(code),
            msg: msg.into(),
        }
    }
}

/// 非阻断式装后核验：仅对 EXE/MSI 成功项做轻量检查，未检测到目标目录或桌面快捷方式时附带警告，绝不改判为失败
fn attach_post_install_warning(
    outcome: InstallOutcome,
    item: &AppItem,
    install_dir: &str,
    apply_install_dir: bool,
) -> InstallOutcome {
    let InstallOutcome::Success {
        reboot_required,
        warning: None,
    } = outcome
    else {
        return outcome;
    };
    if !apply_install_dir || install_dir.trim().is_empty() {
        return InstallOutcome::Success {
            reboot_required,
            warning: None,
        };
    }

    let root = Path::new(install_dir.trim());
    let clean_target = root.join(install_subdir_name(&item.name));
    let raw_target = root.join(sanitize_filename(&item.name));
    let dir_present = [&clean_target, &raw_target].iter().any(|p| {
        p.is_dir()
            && fs::read_dir(p)
                .ok()
                .and_then(|mut it| it.next())
                .is_some()
    });
    if dir_present || has_matching_desktop_shortcut(&item.name) {
        return InstallOutcome::Success {
            reboot_required,
            warning: None,
        };
    }

    InstallOutcome::Success {
        reboot_required,
        warning: Some("未检测到安装结果（安装器可能安装到了默认系统目录或静默参数未生效）".to_string()),
    }
}

fn has_matching_desktop_shortcut(app_name: &str) -> bool {
    let clean_low = clean_install_name(app_name).to_lowercase();
    let tokens: Vec<&str> = clean_low
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 3 && !matches!(*t, "setup" | "x64" | "x86" | "win" | "exe" | "desktop"))
        .collect();
    if tokens.is_empty() {
        return false;
    }
    let mut desktop_dirs = Vec::new();
    #[cfg(target_os = "windows")]
    {
        if let Some(d) = crate::model::win_pos::known_user_desktop() {
            desktop_dirs.push(d);
        }
        if let Some(d) = crate::model::win_pos::known_public_desktop() {
            if !desktop_dirs.contains(&d) {
                desktop_dirs.push(d);
            }
        }
    }
    for dir in desktop_dirs {
        let Ok(rd) = fs::read_dir(dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let is_lnk = p
                .extension()
                .and_then(|s| s.to_str())
                .map(|e| e.eq_ignore_ascii_case("lnk"))
                .unwrap_or(false);
            if !is_lnk {
                continue;
            }
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_lowercase();
            if tokens.iter().any(|t| stem.contains(t)) {
                return true;
            }
        }
    }
    false
}

fn record_outcome(
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
    item: AppItem,
    outcome: InstallOutcome,
) {
    match outcome {
        InstallOutcome::Success {
            reboot_required,
            warning,
        } => {
            let (outcome_label, reason_note, log_line, ui_status) = if reboot_required {
                let note = match warning.as_deref() {
                    Some(w) => format!("需重启系统生效；{}", w),
                    None => "需重启系统生效 (退出码 3010/1641)".to_string(),
                };
                (
                    "成功(需重启)".to_string(),
                    Some(note.clone()),
                    format!("[{}] 安装成功（{}）", item.name, note),
                    InstallStatus::SuccessRebootRequired,
                )
            } else if let Some(w) = warning.clone() {
                (
                    "成功(有警告)".to_string(),
                    Some(w.clone()),
                    format!("[{}] 安装成功（提示：{}）", item.name, w),
                    InstallStatus::SuccessWithWarning(w),
                )
            } else {
                (
                    "成功".to_string(),
                    None,
                    format!("[{}] 安装成功", item.name),
                    InstallStatus::Success,
                )
            };
            if let Ok(mut st) = shared.lock() {
                st.success += 1;
                if reboot_required {
                    st.reboot_items.push(item.name.clone());
                }
                if let Some(w) = warning {
                    st.warning_details.push((item.name.clone(), w));
                }
                st.task_records.push(TaskRecord {
                    name: item.name.clone(),
                    kind: item.kind.label().to_string(),
                    package_path: item.full_path.display().to_string(),
                    silent_args: item.silent_args.clone(),
                    outcome: outcome_label,
                    reason: reason_note,
                });
            }
            log_shared(tx, log_path, shared, log_line);
            let _ = tx.send(WorkerEvent::ItemStatus {
                rel_path: item.rel_path,
                status: ui_status,
            });
        }
        InstallOutcome::Skipped | InstallOutcome::Stopped => {
            let reason_str = if matches!(outcome, InstallOutcome::Stopped) {
                "队列已停止"
            } else {
                "手动跳过"
            };
            if let Ok(mut st) = shared.lock() {
                st.skipped += 1;
                st.task_records.push(TaskRecord {
                    name: item.name.clone(),
                    kind: item.kind.label().to_string(),
                    package_path: item.full_path.display().to_string(),
                    silent_args: item.silent_args.clone(),
                    outcome: "跳过".to_string(),
                    reason: Some(reason_str.to_string()),
                });
            }
            log_shared(
                tx,
                log_path,
                shared,
                format!("[{}] 已{}", item.name, reason_str),
            );
            let _ = tx.send(WorkerEvent::ItemStatus {
                rel_path: item.rel_path,
                status: InstallStatus::Skipped,
            });
        }
        InstallOutcome::Failed { msg, .. } => {
            if let Ok(mut st) = shared.lock() {
                st.failed += 1;
                st.failed_details.push((item.name.clone(), msg.clone()));
                st.task_records.push(TaskRecord {
                    name: item.name.clone(),
                    kind: item.kind.label().to_string(),
                    package_path: item.full_path.display().to_string(),
                    silent_args: item.silent_args.clone(),
                    outcome: "失败".to_string(),
                    reason: Some(msg.clone()),
                });
            }
            log_shared(
                tx,
                log_path,
                shared,
                format!("[{}] 安装失败: {}", item.name, msg),
            );
            let _ = tx.send(WorkerEvent::ItemStatus {
                rel_path: item.rel_path,
                status: InstallStatus::Failed(msg),
            });
        }
        InstallOutcome::DeferredInstaller { .. } => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_and_report(
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
    started_at: chrono::DateTime<Local>,
    started_instant: Instant,
    install_dir: &str,
    zip_workers: usize,
    free_before: Option<(u64, u64)>,
    free_after: Option<(u64, u64)>,
    temp_free_before: Option<(char, u64, u64)>,
    temp_free_after: Option<(char, u64, u64)>,
) {
    let elapsed_secs = started_instant.elapsed().as_secs_f64();
    let (success, failed, skipped) = shared
        .lock()
        .map(|s| (s.success, s.failed, s.skipped))
        .unwrap_or((0, 0, 0));

    log_shared(
        tx,
        log_path,
        shared,
        format!(
            "全部任务结束（耗时 {:.1} 秒）：成功 {}，失败 {}，跳过 {}",
            elapsed_secs, success, failed, skipped
        ),
    );

    let (records, logs, failed_details, reboot_items, warning_details) =
        if let Ok(mut s) = shared.lock() {
            (
                std::mem::take(&mut s.task_records),
                s.session_logs.clone(),
                std::mem::take(&mut s.failed_details),
                std::mem::take(&mut s.reboot_items),
                std::mem::take(&mut s.warning_details),
            )
        } else {
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new())
        };

    let report_path = write_troubleshooting_report(
        log_path,
        started_at,
        elapsed_secs,
        install_dir,
        zip_workers,
        free_before,
        free_after,
        temp_free_before,
        temp_free_after,
        success,
        failed,
        skipped,
        &reboot_items,
        &warning_details,
        &records,
        &logs,
    );
    if let Some(ref rp) = report_path {
        log_shared(
            tx,
            log_path,
            shared,
            format!("已生成独立排查报告: {}", rp.display()),
        );
    }

    let _ = tx.send(WorkerEvent::Finished {
        success,
        failed,
        skipped,
        reboot_items,
        failed_details,
        report_path,
    });
}

#[cfg(target_os = "windows")]
fn check_disk_space_for_item(item: &AppItem, target_root: &Path) -> Option<String> {
    let (avail, _) = crate::model::win_pos::disk_space_for_path(target_root)?;
    let min_needed = item
        .size_bytes
        .saturating_mul(2)
        .saturating_add(64 * 1024 * 1024);
    if avail < min_needed {
        Some(format!(
            "磁盘空间不足：目标盘仅剩 {}，安装 [{}] 预计至少需要 {}，请换盘或清理磁盘",
            crate::model::format_bytes_human(avail),
            item.name,
            crate::model::format_bytes_human(min_needed)
        ))
    } else {
        None
    }
}

/// 纯逻辑评估系统临时盘 `%TEMP%` 空间预警：仅当 `%TEMP%` 与安装目标盘位于不同盘符且剩余空间小于 `2×包体积 + 128 MB` 时返回预警文案
fn evaluate_temp_drive_warning(
    item_name: &str,
    package_size_bytes: u64,
    target_root: &Path,
    temp_dir: &Path,
    temp_avail_bytes: u64,
) -> Option<String> {
    let target_drive = crate::model::extract_drive_letter(target_root)?;
    let temp_drive = crate::model::extract_drive_letter(temp_dir)?;
    if target_drive == temp_drive {
        return None;
    }
    let min_temp_needed = package_size_bytes
        .saturating_mul(2)
        .saturating_add(128 * 1024 * 1024);
    if temp_avail_bytes < min_temp_needed {
        Some(format!(
            "⚠ 系统临时盘 (%TEMP% {}:\\) 空间预警：当前仅剩 {}，安装 [{}] 运行时向 %TEMP% 解包预计需要 {}，若安装中止（如退出码 2/1603）请先清理 {} 盘空间",
            temp_drive,
            crate::model::format_bytes_human(temp_avail_bytes),
            item_name,
            crate::model::format_bytes_human(min_temp_needed),
            temp_drive
        ))
    } else {
        None
    }
}

/// 当 `%TEMP%` 所在盘与目标安装盘不同时，查询 `%TEMP%` 盘符与剩余/总空间
#[cfg(target_os = "windows")]
fn query_distinct_temp_drive_space(target_root: &Path) -> Option<(char, u64, u64)> {
    let temp_dir = std::env::temp_dir();
    let target_drive = crate::model::extract_drive_letter(target_root)?;
    let temp_drive = crate::model::extract_drive_letter(&temp_dir)?;
    if target_drive == temp_drive {
        return None;
    }
    let (avail, total) = crate::model::win_pos::disk_space_for_path(&temp_dir)?;
    Some((temp_drive, avail, total))
}

#[cfg(target_os = "windows")]
fn check_temp_space_warning_for_item(item: &AppItem, target_root: &Path) -> Option<String> {
    let temp_dir = std::env::temp_dir();
    let (temp_avail, _) = crate::model::win_pos::disk_space_for_path(&temp_dir)?;
    evaluate_temp_drive_warning(
        &item.name,
        item.size_bytes,
        target_root,
        &temp_dir,
        temp_avail,
    )
}

fn log_shared(
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
    msg: String,
) {
    let ts = Local::now().format("%H:%M:%S");
    let line = format!("[{}] {}", ts, msg);
    if let Ok(mut st) = shared.lock() {
        st.session_logs.push(line.clone());
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
            let _ = writeln!(f, "{}", line);
        }
    }
    let _ = tx.send(WorkerEvent::Log(line));
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::exe_msi::{build_elevated_arg_line, compute_exe_dir_args, split_args};
    use super::zip_engine::{
        archive_looks_like_wrapped_installer, looks_like_installer_name, prepare_safe_zip_target,
        resolve_safe_marker_exe, rollback_zip_target,
    };
    use super::*;
    use std::fs::File;

    #[test]
    fn test_split_args_with_quotes() {
        let args = split_args(r#"/VERYSILENT /DIR="D:\My Apps\App One" /NORESTART"#);
        assert_eq!(
            args,
            vec!["/VERYSILENT", r"/DIR=D:\My Apps\App One", "/NORESTART"]
        );
    }

    #[test]
    fn test_looks_like_installer_name() {
        assert!(looks_like_installer_name("v2rayN-Desktop-Setup-x64-7.24.1"));
        assert!(looks_like_installer_name("MyApp_Installer_2.0"));
        assert!(!looks_like_installer_name("geek"));
        assert!(!looks_like_installer_name("Telegram"));
    }

    #[test]
    fn test_resolve_safe_marker_exe_blocks_traversal() {
        let dir = std::env::temp_dir().join("panda-marker-sec-test");
        let _ = fs::create_dir_all(&dir);
        let safe_exe = dir.join("app.exe");
        let _ = fs::write(&safe_exe, b"MZ");
        let bad_bat = dir.join("run.bat");
        let _ = fs::write(&bad_bat, b"echo hi");

        assert!(resolve_safe_marker_exe(&dir, "app.exe").is_some());
        assert!(resolve_safe_marker_exe(&dir, "run.bat").is_none());
        assert!(resolve_safe_marker_exe(&dir, r"..\..\Windows\System32\cmd.exe").is_none());
        assert!(resolve_safe_marker_exe(&dir, r"C:\Windows\System32\cmd.exe").is_none());
        assert!(resolve_safe_marker_exe(&dir, "app.exe\n; calc.exe").is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_clean_install_name_and_compute_exe_dir_args() {
        assert_eq!(clean_install_name("Antigravity-x64-v2.35.2"), "Antigravity-x64");
        assert_eq!(
            clean_install_name("BT-Xterm-Setup-0.2.3-x64"),
            "BT-Xterm-Setup-x64"
        );
        assert_eq!(clean_install_name("geek"), "geek");

        let mut inno = AppItem {
            name: "MyTool".to_string(),
            rel_path: "MyTool.exe".to_string(),
            full_path: PathBuf::from("MyTool.exe"),
            kind: InstallerKind::InnoSetup,
            category: "工具".to_string(),
            size_bytes: 1024,
            silent_args: "/VERYSILENT".to_string(),
            selected: true,
            status: InstallStatus::Pending,
            installed_locally: false,
            installed_source: None,
            version: None,
            installed_version: None,
            install_relation: crate::model::InstallRelation::NotInstalled,
        };
        assert_eq!(
            compute_exe_dir_args(&inno, r"D:\Software", true),
            (Some(r#"/DIR="D:\Software\MyTool""#.to_string()), None)
        );
        assert_eq!(
            compute_exe_dir_args(&inno, r"D:\Software", false),
            (None, None)
        );
        inno.kind = InstallerKind::Nsis;
        inno.silent_args = "/S".to_string();
        assert_eq!(
            compute_exe_dir_args(&inno, r"D:\Software", true),
            (None, Some(r"/D=D:\Software\MyTool".to_string()))
        );

        // 全局去版本号映射验证：Telegram-v7.4.4 -> D:\Software\Telegram
        inno.name = "Telegram-v7.4.4".to_string();
        assert_eq!(
            compute_exe_dir_args(&inno, r"D:\Software", true),
            (None, Some(r"/D=D:\Software\Telegram".to_string()))
        );
        inno.kind = InstallerKind::InnoSetup;
        inno.silent_args = "/VERYSILENT".to_string();
        assert_eq!(
            compute_exe_dir_args(&inno, r"D:\Software", true),
            (Some(r#"/DIR="D:\Software\Telegram""#.to_string()), None)
        );
    }

    #[test]
    fn test_explain_exit_code_by_installer_kind_and_structured_outcome() {
        // NSIS 退出码语义（1=用户取消，2=脚本中止且不含错别字）
        let nsis1 = explain_exit_code(&InstallerKind::Nsis, 1);
        let nsis2 = explain_exit_code(&InstallerKind::Nsis, 2);
        assert!(nsis1.contains("NSIS") && nsis1.contains("取消"));
        assert!(nsis2.contains("NSIS") && nsis2.contains("安装脚本"));
        assert!(!nsis2.contains("安装脑本"));

        // Inno Setup 退出码语义（1/2/3/4/5 与 NSIS 严格区分）
        let inno1 = explain_exit_code(&InstallerKind::InnoSetup, 1);
        let inno2 = explain_exit_code(&InstallerKind::InnoSetup, 2);
        let inno3 = explain_exit_code(&InstallerKind::InnoSetup, 3);
        let inno4 = explain_exit_code(&InstallerKind::InnoSetup, 4);
        let inno5 = explain_exit_code(&InstallerKind::InnoSetup, 5);
        assert!(inno1.contains("Inno Setup") && inno1.contains("初始化"));
        assert!(inno2.contains("Inno Setup") && inno2.contains("取消") && !inno2.contains("NSIS"));
        assert!(inno3.contains("准备"));
        assert!(inno4.contains("写入"));
        assert!(inno5.contains("中止"));

        // MSI 专属退出码语义（1602/1603/1618/1619/1625/1638/3010/1641）
        assert!(explain_exit_code(&InstallerKind::Msi, 1602).contains("MSI"));
        assert!(explain_exit_code(&InstallerKind::Msi, 1603).contains("1603"));
        assert!(explain_exit_code(&InstallerKind::Msi, 1618).contains("1618"));
        assert!(explain_exit_code(&InstallerKind::Msi, 1619).contains("1619"));
        assert!(explain_exit_code(&InstallerKind::Msi, 1625).contains("1625"));
        assert!(explain_exit_code(&InstallerKind::Msi, 1638).contains("1638"));
        assert!(explain_exit_code(&InstallerKind::Msi, 3010).contains("重启"));
        assert!(explain_exit_code(&InstallerKind::Msi, 1641).contains("重启"));

        // 通用 EXE 不得混淆为 NSIS/Inno
        let gen2 = explain_exit_code(&InstallerKind::ExeGeneric, 2);
        assert!(!gen2.contains("NSIS") && !gen2.contains("Inno Setup"));

        assert!(matches!(
            InstallOutcome::failed_code(5, "拒绝访问"),
            InstallOutcome::Failed {
                code: Some(5),
                ref msg
            } if msg == "拒绝访问"
        ));
        assert!(matches!(
            InstallOutcome::ok(),
            InstallOutcome::Success {
                reboot_required: false,
                warning: None
            }
        ));
    }

    #[test]
    fn test_evaluate_temp_drive_warning_dual_drive_logic() {
        let pkg_100mb = 100 * 1024 * 1024;
        // 同盘（C:\Software 与 C:\Temp）不重复预警
        assert!(evaluate_temp_drive_warning(
            "BigApp",
            pkg_100mb,
            Path::new(r"C:\Software"),
            Path::new(r"C:\Users\Test\AppData\Local\Temp"),
            50 * 1024 * 1024,
        )
        .is_none());

        // 不同盘（D:\Software 与 C:\Temp）且 C 盘充足（>= 2*100MB + 128MB = 328MB）不预警
        assert!(evaluate_temp_drive_warning(
            "BigApp",
            pkg_100mb,
            Path::new(r"D:\Software"),
            Path::new(r"C:\Users\Test\AppData\Local\Temp"),
            512 * 1024 * 1024,
        )
        .is_none());

        // 不同盘且 C 盘剩余 200MB < 328MB -> 必须触发明确预警
        let warn = evaluate_temp_drive_warning(
            "BigApp",
            pkg_100mb,
            Path::new(r"D:\Software"),
            Path::new(r"C:\Users\Test\AppData\Local\Temp"),
            200 * 1024 * 1024,
        )
        .expect("跨盘且 %TEMP% 空间不足时必须触发预警");
        assert!(warn.contains("%TEMP%"));
        assert!(warn.contains("C:\\"));
        assert!(warn.contains("BigApp"));
    }

    #[test]
    fn test_report_includes_reboot_and_warning_sections() {
        let root = std::env::temp_dir().join("panda-report-sections-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let log_path = root.join("install.log");
        let records = vec![
            TaskRecord {
                name: "DriverPkg".to_string(),
                kind: "MSI 安装包".to_string(),
                package_path: r"E:\packages\DriverPkg.msi".to_string(),
                silent_args: "/qn /norestart".to_string(),
                outcome: "成功(需重启)".to_string(),
                reason: Some("安装成功，需重启系统后生效".to_string()),
            },
            TaskRecord {
                name: "SilentTool".to_string(),
                kind: "EXE (NSIS)".to_string(),
                package_path: r"E:\packages\SilentTool.exe".to_string(),
                silent_args: "/S".to_string(),
                outcome: "成功(有提醒)".to_string(),
                reason: Some("未检测到安装结果".to_string()),
            },
        ];
        let report = write_troubleshooting_report(
            &log_path,
            Local::now(),
            12.3,
            r"D:\Software",
            2,
            Some((10 * 1024 * 1024 * 1024, 50 * 1024 * 1024 * 1024)),
            Some((9 * 1024 * 1024 * 1024, 50 * 1024 * 1024 * 1024)),
            Some(('C', 2 * 1024 * 1024 * 1024, 60 * 1024 * 1024 * 1024)),
            Some(('C', 1900 * 1024 * 1024, 60 * 1024 * 1024 * 1024)),
            2,
            0,
            0,
            &["DriverPkg".to_string()],
            &[("SilentTool".to_string(), "未检测到安装结果".to_string())],
            &records,
            &["[12:00:00] 测试日志".to_string()],
        )
        .expect("report file should be created");
        let content = fs::read_to_string(&report).unwrap();
        assert!(content.contains("需要重启后生效的项目"));
        assert!(content.contains("DriverPkg"));
        assert!(content.contains("安装后核验提醒（未判定失败）"));
        assert!(content.contains("SilentTool"));
        assert!(content.contains("系统临时盘(%TEMP% C:\\)安装前空间"));
        assert!(content.contains("系统临时盘(%TEMP% C:\\)安装后空间"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_concurrent_zip_stress_and_dir_lock_isolation() {
        let root = std::env::temp_dir().join("panda-concurrent-zip-stress-test");
        let _ = fs::remove_dir_all(&root);
        let pkg_dir = root.join("packages");
        let dst_dir = root.join("installed");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        // 构造 8 个独立 ZIP 包 + 2 个同目标名冲突包，4 线程并发压测
        let mut items = Vec::new();
        for idx in 0..8 {
            let name = if idx < 6 {
                format!("StressApp{}", idx)
            } else {
                "SameTargetApp".to_string()
            };
            let zip_path = pkg_dir.join(format!("pkg_{}.zip", idx));
            let file = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file(format!("{}.exe", name), opts).unwrap();
            zw.write_all(format!("MZ_PAYLOAD_{}", idx).as_bytes())
                .unwrap();
            zw.start_file("data/config.txt", opts).unwrap();
            zw.write_all(format!("DATA_{}", idx).as_bytes()).unwrap();
            zw.finish().unwrap();

            items.push(AppItem {
                rel_path: format!("pkg_{}.zip", idx),
                full_path: zip_path,
                name,
                version: Some("1.0.0".to_string()),
                category: "压测".to_string(),
                kind: InstallerKind::ZipPortable,
                size_bytes: 512,
                silent_args: String::new(),
                installed_locally: false,
                installed_version: None,
                installed_source: None,
                install_relation: crate::model::InstallRelation::NotInstalled,
                selected: true,
                status: InstallStatus::Pending,
            });
        }

        let log_path = root.join("stress.log");
        let handle = start_install_queue(
            items,
            dst_dir.display().to_string(),
            true,
            false,
            4,
            log_path,
        );

        let mut finished = None;
        while let Ok(ev) = handle.rx.recv() {
            if let WorkerEvent::Finished {
                success,
                failed,
                skipped,
                ..
            } = ev
            {
                finished = Some((success, failed, skipped));
                break;
            }
        }
        assert_eq!(finished, Some((8, 0, 0)), "4 线程并发解压 8 个包应全部成功");
        for idx in 0..6 {
            let exe = dst_dir
                .join(format!("StressApp{}", idx))
                .join(format!("StressApp{}.exe", idx));
            assert!(exe.is_file(), "独立并发包 {} 应完整落盘", idx);
        }
        let same_exe = dst_dir.join("SameTargetApp").join("SameTargetApp.exe");
        assert!(same_exe.is_file(), "同目录互斥锁应确保最终目录完整不损坏");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_sanitize_ps_single_quoted() {
        assert_eq!(sanitize_ps_single_quoted("a'b\nc\rd\0"), "a''bcd");
    }

    #[test]
    fn test_prepare_safe_zip_target_backs_up_and_rollbacks() {
        let root = std::env::temp_dir().join("panda-safe-zip-backup-test");
        let _ = fs::remove_dir_all(&root);
        let target = root.join("MyApp");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("user_data.db"), b"CRITICAL_USER_DATA").unwrap();

        // 1. 目标非空时必须先原子备份，再提供干净新目录
        let bak = prepare_safe_zip_target(&target).expect("backup should succeed");
        let bak_path = bak.expect("should produce a backup directory");
        assert!(bak_path.exists());
        assert_eq!(
            fs::read(bak_path.join("user_data.db")).unwrap(),
            b"CRITICAL_USER_DATA"
        );
        assert!(target.exists());
        assert!(!target.join("user_data.db").exists());

        // 2. 模拟新包解压中途写入残缺文件后失败 -> 回滚必须 100% 恢复原数据
        fs::write(target.join("partial.tmp"), b"broken").unwrap();
        rollback_zip_target(&target, Some(&bak_path));
        assert!(!bak_path.exists());
        assert!(!target.join("partial.tmp").exists());
        assert_eq!(
            fs::read(target.join("user_data.db")).unwrap(),
            b"CRITICAL_USER_DATA"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_version_comparison_and_install_relation() {
        use crate::model::{compare_version_str, compute_install_relation, InstallRelation};
        use std::cmp::Ordering;

        assert_eq!(compare_version_str("1.10.0", "1.9.8"), Ordering::Greater);
        assert_eq!(compare_version_str("v2.3.0", "2.3"), Ordering::Equal);
        assert_eq!(compare_version_str("0.6.10", "0.7.0"), Ordering::Less);

        assert_eq!(
            compute_install_relation(false, Some("1.0"), None),
            InstallRelation::NotInstalled
        );
        assert_eq!(
            compute_install_relation(true, Some("2.0.1"), Some("2.0.1")),
            InstallRelation::SameVersion
        );
        assert_eq!(
            compute_install_relation(true, Some("2.1.0"), Some("2.0.1")),
            InstallRelation::CanUpgrade
        );
        assert_eq!(
            compute_install_relation(true, Some("1.9.0"), Some("2.0.1")),
            InstallRelation::DowngradeRisk
        );
        assert_eq!(
            compute_install_relation(true, Some("1.9.0"), None),
            InstallRelation::InstalledUnknownVersion
        );
    }

    #[test]
    fn test_real_packages_dir_system_scan() {
        let pkg_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("packages");
        if !pkg_dir.is_dir() {
            return;
        }
        let saved = crate::model::SavedConfig::default();
        let items = crate::scanner::scan_packages_dir(&pkg_dir, &saved, r"D:\Software");
        if items.is_empty() {
            return;
        }
        for item in &items {
            if item.installed_locally {
                assert!(
                    item.installed_source.is_some(),
                    "已安装项 {} 必须记录检测依据",
                    item.name
                );
            }
        }
    }

    #[test]
    fn test_build_elevated_arg_line_preserves_quotes() {
        let line = build_elevated_arg_line(
            r#"/VERYSILENT /LOADINF="D:\My Config\a.inf""#,
            Some(r#"/DIR="D:\My Apps\Tool""#),
            None,
        );
        assert_eq!(
            line,
            r#"/VERYSILENT /LOADINF="D:\My Config\a.inf" /DIR="D:\My Apps\Tool""#
        );
    }

    #[test]
    fn test_skip_targets_isolation_does_not_affect_other_items() {
        let targets = Arc::new(Mutex::new(HashSet::new()));
        targets.lock().unwrap().insert("A/AppA.zip".to_string());
        assert!(is_target_skipped("A/AppA.zip", &targets));
        assert!(!is_target_skipped("B/AppB.zip", &targets));
    }

    #[test]
    fn test_zip_security_traversal_and_wrapped_precheck() {
        use zip::write::SimpleFileOptions;
        let root = std::env::temp_dir().join("panda-zip-sec-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        // 1. 构造含套壳 Setup.exe 的 ZIP -> 预检必须命中，不触碰 target_dir
        let wrapped_zip = root.join("wrapped.zip");
        {
            let f = File::create(&wrapped_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("MyApp-Setup-1.0.exe", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"MZ").unwrap();
            zw.finish().unwrap();
        }
        let mut arch = zip::ZipArchive::new(File::open(&wrapped_zip).unwrap()).unwrap();
        assert!(archive_looks_like_wrapped_installer(&mut arch));

        // 2. 构造含路径穿越条目的 ZIP -> enclosed_name 必须返回 None 拦截
        let evil_zip = root.join("evil.zip");
        {
            let f = File::create(&evil_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("../../outside.txt", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"evil").unwrap();
            zw.start_file("safe.exe", SimpleFileOptions::default()).unwrap();
            zw.write_all(b"MZ").unwrap();
            zw.finish().unwrap();
        }
        let mut evil_arch = zip::ZipArchive::new(File::open(&evil_zip).unwrap()).unwrap();
        assert!(evil_arch.by_index(0).unwrap().enclosed_name().is_none());
        assert!(evil_arch.by_index(1).unwrap().enclosed_name().is_some());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_concurrent_same_target_dir_zip_install_is_serialized() {
        use zip::write::SimpleFileOptions;
        let root = std::env::temp_dir().join("panda-zip-race-test");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let make_zip = |path: &Path, content: &[u8]| {
            let f = File::create(path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("app.exe", SimpleFileOptions::default()).unwrap();
            zw.write_all(content).unwrap();
            zw.finish().unwrap();
        };

        let z1 = root.join("z1.zip");
        let z2 = root.join("z2.zip");
        make_zip(&z1, b"MZ_ONE");
        make_zip(&z2, b"MZ_TWO");

        let install_root = root.join("out");
        fs::create_dir_all(&install_root).unwrap();
        let make_item = |rel: &str, path: PathBuf| AppItem {
            rel_path: rel.to_string(),
            full_path: path,
            name: "SameNameApp".to_string(),
            version: Some("1.0.0".to_string()),
            category: "默认".to_string(),
            kind: InstallerKind::ZipPortable,
            size_bytes: 128,
            silent_args: String::new(),
            installed_locally: false,
            installed_version: None,
            installed_source: None,
            install_relation: crate::model::InstallRelation::NotInstalled,
            selected: true,
            status: InstallStatus::Pending,
        };

        let handle = start_install_queue(
            vec![make_item("a/z1.zip", z1), make_item("b/z2.zip", z2)],
            install_root.display().to_string(),
            true,
            false,
            2,
            root.join("install.log"),
        );

        let mut finished = None;
        for ev in handle.rx {
            if let WorkerEvent::Finished {
                success,
                failed,
                skipped,
                ..
            } = ev
            {
                finished = Some((success, failed, skipped));
                break;
            }
        }
        assert_eq!(finished, Some((2, 0, 0)));
        assert!(install_root.join("SameNameApp").join("app.exe").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_two_phase_scheduling_and_clean_zip_install_dirs() {
        use zip::write::SimpleFileOptions;
        let root = std::env::temp_dir().join("panda-two-phase-sched-test");
        let _ = fs::remove_dir_all(&root);
        let pkg_dir = root.join("packages");
        let dst_dir = root.join("Software");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        let make_zip = |path: &Path, exe_name: &str| {
            let f = File::create(path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file(exe_name, SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"MZ_TEST").unwrap();
            zw.finish().unwrap();
        };

        let z1 = pkg_dir.join("Telegram-v7.4.4.zip");
        let z2 = pkg_dir.join("Geek-v1.5.2.zip");
        make_zip(&z1, "Telegram.exe");
        make_zip(&z2, "geek.exe");

        let make_item = |rel: &str, path: PathBuf, name: &str, kind: InstallerKind| AppItem {
            rel_path: rel.to_string(),
            full_path: path,
            name: name.to_string(),
            version: None,
            category: "默认".to_string(),
            kind,
            size_bytes: 64,
            silent_args: String::new(),
            installed_locally: false,
            installed_version: None,
            installed_source: None,
            install_relation: crate::model::InstallRelation::NotInstalled,
            selected: true,
            status: InstallStatus::Pending,
        };

        let items = vec![
            make_item(
                "Telegram-v7.4.4.zip",
                z1,
                "Telegram-v7.4.4",
                InstallerKind::ZipPortable,
            ),
            make_item(
                "Geek-v1.5.2.zip",
                z2,
                "Geek-v1.5.2",
                InstallerKind::ZipPortable,
            ),
            make_item(
                "MissingSetup-v1.0.exe",
                pkg_dir.join("NonExistentSetup.exe"),
                "MissingSetup-v1.0",
                InstallerKind::Nsis,
            ),
        ];

        let handle = start_install_queue(
            items,
            dst_dir.display().to_string(),
            true,
            false,
            2,
            root.join("two_phase.log"),
        );

        let mut logs = Vec::new();
        let mut finished = None;
        for ev in handle.rx {
            match ev {
                WorkerEvent::Log(l) => logs.push(l),
                WorkerEvent::Finished {
                    success,
                    failed,
                    skipped,
                    ..
                } => {
                    finished = Some((success, failed, skipped));
                    break;
                }
                _ => {}
            }
        }

        assert_eq!(finished, Some((2, 1, 0)));
        let p1_done_idx = logs
            .iter()
            .position(|l| l.contains("阶段 1 完成"))
            .expect("应记录阶段 1 完成日志");
        let p2_start_idx = logs
            .iter()
            .position(|l| l.contains("阶段 2：开始串行执行"))
            .expect("应记录阶段 2 开始日志");
        assert!(
            p1_done_idx < p2_start_idx,
            "阶段 1 全部 ZIP 解压必须先于阶段 2 EXE/MSI 串行通道完成"
        );
        // 验证 ZIP 绿色包全局去版本号目录落盘
        assert!(dst_dir.join("Telegram").join("Telegram.exe").is_file());
        assert!(dst_dir.join("Geek").join("geek.exe").is_file());
        assert!(!dst_dir.join("Telegram-v7.4.4").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_same_disk_stage_dir_and_fallback_cleanup() {
        use super::zip_engine::{cleanup_stage_dir, create_stage_dir, PANDA_STAGE_DIR_NAME};

        let root = std::env::temp_dir().join("panda-stage-dir-test");
        let _ = fs::remove_dir_all(&root);
        let target_root = root.join("Software");
        fs::create_dir_all(&target_root).unwrap();

        // 1. 优先在目标安装目录内部创建 .panda-stage/<pid>-<seq>
        let stage = create_stage_dir(&target_root.display().to_string()).unwrap();
        let expected_parent = target_root.join(PANDA_STAGE_DIR_NAME);
        assert_eq!(stage.parent(), Some(expected_parent.as_path()));
        assert!(stage.is_dir());

        // 清理后，暂存子目录与空的 .panda-stage 均应被自动删除
        cleanup_stage_dir(&stage);
        assert!(!stage.exists());
        assert!(
            !expected_parent.exists(),
            "空的 .panda-stage 目录应在清理后自动删除"
        );

        // 2. 目标目录为空或不可写（指向一个普通文件）时，安全回退到 %TEMP%\panda-installer-stage
        let blocker_file = root.join("not_a_dir.txt");
        fs::write(&blocker_file, b"lock").unwrap();
        let fb1 = create_stage_dir("").unwrap();
        assert!(fb1.starts_with(std::env::temp_dir().join("panda-installer-stage")));
        cleanup_stage_dir(&fb1);
        assert!(!fb1.exists());

        let fb2 = create_stage_dir(&blocker_file.display().to_string()).unwrap();
        assert!(fb2.starts_with(std::env::temp_dir().join("panda-installer-stage")));
        cleanup_stage_dir(&fb2);
        assert!(!fb2.exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_decode_zip_entry_path_utf8_cp936_and_traversal_blocking() {
        use super::zip_engine::decode_zip_entry_path;

        // 1. 合法 UTF-8 与分隔符规范化
        assert_eq!(
            decode_zip_entry_path("软件\\主程序.exe".as_bytes(), true),
            Some(PathBuf::from("软件").join("主程序.exe"))
        );
        assert_eq!(
            decode_zip_entry_path(b"dir/./sub//app.exe", false),
            Some(PathBuf::from("dir").join("sub").join("app.exe"))
        );

        // 2. 严格 CP936 (GBK) 中文文件名解码（"软件/主程序.exe" 的 GBK 字节序列）
        let gbk_bytes: &[u8] = &[
            0xC8, 0xED, 0xBC, 0xFE, b'/', 0xD6, 0xF7, 0xB3, 0xCC, 0xD0, 0xF2, b'.', b'e', b'x',
            b'e',
        ];
        #[cfg(target_os = "windows")]
        assert_eq!(
            decode_zip_entry_path(gbk_bytes, false),
            Some(PathBuf::from("软件").join("主程序.exe"))
        );
        // 标记为 UTF-8 但字节非法 UTF-8 时应拒绝
        assert!(decode_zip_entry_path(gbk_bytes, true).is_none());

        // 3. 路径安全校验：NUL、绝对路径、UNC、盘符前缀、.. 穿越、冒号 ADS 全部拦截
        let evil_cases: &[&[u8]] = &[
            b"",
            b"app\0.exe",
            b"/etc/passwd",
            b"\\Windows\\System32\\cmd.exe",
            b"\\\\server\\share\\setup.exe",
            b"//server/share/setup.exe",
            b"C:\\Windows\\cmd.exe",
            b"C:relative.exe",
            b"../escape.exe",
            b"a/../../escape.exe",
            b"a\\..\\..\\escape.exe",
            b"safe/file.exe:stream",
        ];
        for case in evil_cases {
            assert!(
                decode_zip_entry_path(case, false).is_none(),
                "危险路径 {:?} 必须被拦截",
                case
            );
        }

        // GBK 编码中混入 .. 穿越同样必须拦截
        let gbk_traversal: &[u8] = &[0xC8, 0xED, 0xBC, 0xFE, b'\\', b'.', b'.', b'\\', b'.', b'.', b'\\', b'x'];
        assert!(decode_zip_entry_path(gbk_traversal, false).is_none());
    }

    #[test]
    fn test_msi_dir_property_selection_and_probe_fallback() {
        use super::msi_probe::{probe_msi_dir_property, select_msi_dir_property};

        assert_eq!(
            select_msi_dir_property(&[
                "ProductName".to_string(),
                "APPLICATIONFOLDER".to_string(),
                "INSTALLFOLDER".to_string(),
            ]),
            Some("INSTALLFOLDER")
        );
        assert_eq!(
            select_msi_dir_property(&[
                "APPDIR".to_string(),
                "installdir".to_string(),
            ]),
            Some("INSTALLDIR")
        );
        assert_eq!(
            select_msi_dir_property(&["INSTALLLOCATION".to_string()]),
            Some("INSTALLLOCATION")
        );
        assert_eq!(
            select_msi_dir_property(&["ProductVersion".to_string(), "Manufacturer".to_string()]),
            None
        );

        // 不存在或非合法 MSI 文件必须安全回退为 None
        let bad_msi = std::env::temp_dir().join("panda-invalid-probe-test.msi");
        let _ = fs::write(&bad_msi, b"NOT_AN_MSI_OLE_COMPOUND_FILE");
        assert_eq!(probe_msi_dir_property(&bad_msi), None);
        let _ = fs::remove_file(&bad_msi);
        assert_eq!(
            probe_msi_dir_property(Path::new(r"C:\NonExistent\missing_12345.msi")),
            None
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_win_job_object_raii_smoke_and_terminate() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        // 1. 纯 RAII 创建与 Drop 关闭句柄冒烟测试
        let job_idle = win_job::WinJobObject::new_kill_on_close();
        assert!(job_idle.is_some(), "Windows 环境应能创建 KILL_ON_JOB_CLOSE Job Object");
        drop(job_idle);

        // 2. 启动受控直接子进程并挂载 Job Object，调用 terminate_and_close 后应迅速终止
        let mut cmd = Command::new(crate::model::win_system_exe(r"System32\cmd.exe"));
        cmd.args(["/C", "ping -n 15 127.0.0.1 >nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("cmd.exe 应能正常拉起");
        let attached = win_job::attach_child_to_job(&child);
        if let Some(job) = attached {
            job.terminate_and_close();
        } else {
            let _ = child.kill();
        }
        let status = child.wait().expect("等待子进程退出不应报错");
        assert!(!status.success(), "被 Job Object 终止的等待子进程不应以 0 退出");
    }

    #[test]
    fn test_stop_and_skip_cleans_stage_dir_and_marks_all_items() {
        use zip::write::SimpleFileOptions;

        let root = std::env::temp_dir().join("panda-stop-skip-stage-cleanup-test");
        let _ = fs::remove_dir_all(&root);
        let pkg_dir = root.join("packages");
        let dst_dir = root.join("Software");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        // 构造一个套壳 ZIP（仅含 Setup.exe）与一个常规 EXE
        let wrapped_zip = pkg_dir.join("WrappedApp.zip");
        {
            let f = File::create(&wrapped_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("WrappedApp-Setup-1.0.exe", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"MZ_DUMMY").unwrap();
            zw.finish().unwrap();
        }
        let make_item = |rel: &str, path: PathBuf, name: &str, kind: InstallerKind| AppItem {
            rel_path: rel.to_string(),
            full_path: path,
            name: name.to_string(),
            version: None,
            category: "默认".to_string(),
            kind,
            size_bytes: 128,
            silent_args: String::new(),
            installed_locally: false,
            installed_version: None,
            installed_source: None,
            install_relation: crate::model::InstallRelation::NotInstalled,
            selected: true,
            status: InstallStatus::Pending,
        };

        let items = vec![
            make_item(
                "WrappedApp.zip",
                wrapped_zip,
                "WrappedApp",
                InstallerKind::ZipPortable,
            ),
            make_item(
                "SecondApp.exe",
                pkg_dir.join("SecondApp.exe"),
                "SecondApp",
                InstallerKind::Nsis,
            ),
        ];

        let handle = start_install_queue(
            items,
            dst_dir.display().to_string(),
            true,
            false,
            1,
            root.join("stop_skip.log"),
        );
        // 立即标记单行跳过 WrappedApp 并停止队列，验证全部项均正确回写终态且 .panda-stage 零残留
        if let Ok(mut set) = handle.skip_targets.lock() {
            set.insert("WrappedApp.zip".to_string());
        }
        handle.stop_all.store(true, Ordering::SeqCst);

        let mut terminal_rel_paths = HashSet::new();
        let mut finished = None;
        for ev in handle.rx {
            match ev {
                WorkerEvent::ItemStatus { rel_path, status } => {
                    if matches!(
                        status,
                        InstallStatus::Skipped | InstallStatus::Failed(_) | InstallStatus::Success
                    ) {
                        terminal_rel_paths.insert(rel_path);
                    }
                }
                WorkerEvent::Finished {
                    success,
                    failed,
                    skipped,
                    ..
                } => {
                    finished = Some((success, failed, skipped));
                    break;
                }
                _ => {}
            }
        }

        assert_eq!(finished, Some((0, 0, 2)), "停止/跳过后 2 项均应计入跳过");
        assert!(terminal_rel_paths.contains("WrappedApp.zip"));
        assert!(terminal_rel_paths.contains("SecondApp.exe"));
        assert!(
            !dst_dir.join(PANDA_STAGE_DIR_NAME).exists(),
            ".panda-stage 临时目录必须 100% 清理不留垃圾"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
