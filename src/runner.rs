mod exe_msi;
mod report;
mod shortcut;
mod zip_engine;

use crate::desktop::sanitize_filename;
use crate::model::{AppItem, InstallStatus, InstallerKind};
use chrono::Local;
use exe_msi::{clean_install_name, install_exe_with_retry, install_msi};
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
use zip_engine::install_zip;

#[allow(unused_imports)]
pub(crate) use zip_engine::{prepare_safe_zip_target, rollback_zip_target};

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

/// 启动双通道混合并发安装引擎：
/// - 通道 A（ZIP 绿色包池）：按 `zip_concurrency`（1~4 线程）并行解压到各自独立目录，互不干扰
/// - 通道 B（EXE / MSI 串行通道）：严格单线程顺序执行（杜绝 Windows msiexec 1618 全局锁冲突），
///   但与 ZIP 解压通道完全并行推进
/// - 快捷方式批量化：全部 ZIP 解压结束后，按每批 20 个分批调用 PowerShell 创建桌面 .lnk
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

        let space_note = free_before
            .map(|(avail, total)| {
                format!(
                    "（目标盘剩余 {} / 总计 {}）",
                    crate::model::format_bytes_human(avail),
                    crate::model::format_bytes_human(total)
                )
            })
            .unwrap_or_default();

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
                "开始双通道批量安装：共 {} 项（ZIP {} 项 @ {} 并发 | EXE/MSI {} 项 @ 串行），目标目录: {}{}",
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
            );
            return;
        }

        let mut handles = Vec::new();

        // 通道 A：启动 ZIP 多线程并发解压池（按目标目录哈希加独立互斥锁，防止同名目录并发覆盖竞态）
        if !zip_items.is_empty() {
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
                                        "[{}] 识别为 ZIP 套壳安装包（{} -> {}），将在安装通道自动执行安装",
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
                handles.push(h);
            }
        }

        // 通道 B：EXE / MSI 严格串行线程（与 ZIP 池同时并行执行，但 EXE/MSI 彼此绝不抢锁）
        if !installer_items.is_empty() {
            let tx_e = tx.clone();
            let lp_e = Arc::clone(&log_path);
            let sh_e = Arc::clone(&shared);
            let sk_e = Arc::clone(&skip_flag);
            let sk_targets_e = Arc::clone(&skip_targets_flag);
            let st_e = Arc::clone(&stop_flag);
            let dir_e = install_dir.clone();
            let root_e = target_root.clone();

            let h = thread::spawn(move || {
                for item in installer_items {
                    if st_e.load(Ordering::SeqCst) {
                        record_outcome(&tx_e, &lp_e, &sh_e, item, InstallOutcome::Stopped);
                        continue;
                    }
                    if is_target_skipped(&item.rel_path, &sk_targets_e) {
                        record_outcome(&tx_e, &lp_e, &sh_e, item, InstallOutcome::Skipped);
                        continue;
                    }

                    let my_skip_gen = sk_e.load(Ordering::SeqCst);
                    let _ = tx_e.send(WorkerEvent::ItemStatus {
                        rel_path: item.rel_path.clone(),
                        status: InstallStatus::Installing,
                    });
                    log_shared(
                        &tx_e,
                        &lp_e,
                        &sh_e,
                        format!("正在安装 [{}] ({})...", item.name, item.kind.label()),
                    );

                    #[cfg(target_os = "windows")]
                    let pre_space_err = if apply_install_dir {
                        check_disk_space_for_item(&item, &root_e)
                    } else {
                        None
                    };
                    #[cfg(not(target_os = "windows"))]
                    let pre_space_err: Option<String> = None;

                    let outcome = if let Some(space_err) = pre_space_err {
                        InstallOutcome::failed_msg(space_err)
                    } else if item.kind == InstallerKind::Msi {
                        attach_post_install_warning(
                            install_msi(
                                &item,
                                &dir_e,
                                apply_install_dir,
                                my_skip_gen,
                                &sk_e,
                                &sk_targets_e,
                                &st_e,
                                &tx_e,
                                &lp_e,
                                &sh_e,
                            ),
                            &item,
                            &dir_e,
                            apply_install_dir,
                        )
                    } else {
                        attach_post_install_warning(
                            install_exe_with_retry(
                                &item,
                                &dir_e,
                                apply_install_dir,
                                my_skip_gen,
                                &sk_e,
                                &sk_targets_e,
                                &st_e,
                                &tx_e,
                                &lp_e,
                                &sh_e,
                            ),
                            &item,
                            &dir_e,
                            apply_install_dir,
                        )
                    };
                    record_outcome(&tx_e, &lp_e, &sh_e, item, outcome);
                }
            });
            handles.push(h);
        }

        // 等待所有并发通道执行完毕
        for h in handles {
            let _ = h.join();
        }

        // 串行执行从 ZIP 内部自动识别出的套壳安装包（避免并发抢占 Windows 安装锁）
        let deferred_installers: Vec<PendingZipInstaller> = shared
            .lock()
            .map(|mut s| std::mem::take(&mut s.pending_zip_installers))
            .unwrap_or_default();
        for pending in deferred_installers {
            let orig = pending.orig_item;
            let stage_dir = pending.stage_dir;
            if stop_flag.load(Ordering::SeqCst) {
                if let Some(ref sd) = stage_dir {
                    let _ = fs::remove_dir_all(sd);
                }
                record_outcome(&tx, &log_path, &shared, orig, InstallOutcome::Stopped);
                continue;
            }
            if is_target_skipped(&orig.rel_path, &skip_targets_flag) {
                if let Some(ref sd) = stage_dir {
                    let _ = fs::remove_dir_all(sd);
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
            let outcome = if run_item.kind == InstallerKind::Msi {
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
            // 安装完成后清理临时暂存目录，不留多余安装程序副本
            if let Some(ref sd) = stage_dir {
                let _ = fs::remove_dir_all(sd);
            }
            record_outcome(&tx, &log_path, &shared, orig, outcome);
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
    let raw_target = root.join(sanitize_filename(&item.name));
    let clean_target = root.join(sanitize_filename(&clean_install_name(&item.name)));
    let dir_present = [&raw_target, &clean_target].iter().any(|p| {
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
        archive_looks_like_wrapped_installer, looks_like_installer_name, resolve_safe_marker_exe,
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
    }

    #[test]
    fn test_explain_exit_code_typo_fixed_and_structured_outcome() {
        let msg2 = explain_exit_code(2);
        assert!(msg2.contains("安装脚本"), "错别字应已修正为“安装脚本”");
        assert!(!msg2.contains("安装脑本"));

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
            None,
            None,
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
        assert!(!items.is_empty(), "packages 目录应能扫描到安装包");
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
}
