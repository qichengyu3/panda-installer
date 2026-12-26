use crate::desktop::{sanitize_filename, PANDA_MAIN_MARKER};
use crate::model::{AppItem, InstallStatus, InstallerKind};
use chrono::Local;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 单个 ZIP 解压安全上限（16 GiB），防范恶意伪造头部的 ZIP 炸弹耗尽磁盘
const MAX_ZIP_EXTRACT_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// 单个条目相对声明大小允许的最大偏差（128 MiB），防范 header 伪报 0 字节
const MAX_ENTRY_OVERRUN_BYTES: u64 = 128 * 1024 * 1024;

type DirLockTable = Arc<Mutex<HashMap<String, Arc<Mutex<()>>>>>;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    ItemStatus { rel_path: String, status: InstallStatus },
    Log(String),
    Finished {
        success: usize,
        failed: usize,
        skipped: usize,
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
/// - 快捷方式批量化：全部 ZIP 解压结束后，仅启动 1 次 PowerShell 批量创建所有桌面 .lnk（省掉十余次冷启动）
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
                record_outcome(&tx, &log_path, &shared, item, InstallOutcome::Failed(err_msg.clone()));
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
                        InstallOutcome::Failed(space_err)
                    } else if item.kind == InstallerKind::Msi {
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
                        )
                    } else {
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
                )
            } else {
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
                )
            };
            // 安装完成后清理临时暂存目录，不留多余安装程序副本
            if let Some(ref sd) = stage_dir {
                let _ = fs::remove_dir_all(sd);
            }
            record_outcome(&tx, &log_path, &shared, orig, outcome);
        }

        // 一次性批量创建全部 ZIP 桌面快捷方式（将 N 次 PowerShell 冷启动合并为 1 次）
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
    Success,
    Skipped,
    Stopped,
    Failed(String),
    DeferredInstaller {
        installer_path: PathBuf,
        stage_dir: Option<PathBuf>,
        detected_kind: InstallerKind,
    },
}

fn record_outcome(
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
    item: AppItem,
    outcome: InstallOutcome,
) {
    match outcome {
        InstallOutcome::Success => {
            if let Ok(mut st) = shared.lock() {
                st.success += 1;
                st.task_records.push(TaskRecord {
                    name: item.name.clone(),
                    kind: item.kind.label().to_string(),
                    package_path: item.full_path.display().to_string(),
                    silent_args: item.silent_args.clone(),
                    outcome: "成功".to_string(),
                    reason: None,
                });
            }
            log_shared(tx, log_path, shared, format!("[{}] 安装成功", item.name));
            let _ = tx.send(WorkerEvent::ItemStatus {
                rel_path: item.rel_path,
                status: InstallStatus::Success,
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
        InstallOutcome::Failed(msg) => {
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

    let (records, logs, failed_details) = if let Ok(mut s) = shared.lock() {
        (
            std::mem::take(&mut s.task_records),
            s.session_logs.clone(),
            std::mem::take(&mut s.failed_details),
        )
    } else {
        (Vec::new(), Vec::new(), Vec::new())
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
        failed_details,
        report_path,
    });
}

#[allow(clippy::too_many_arguments)]
fn install_msi(
    item: &AppItem,
    install_dir: &str,
    apply_install_dir: bool,
    my_skip_gen: u64,
    skip_gen: &Arc<AtomicU64>,
    skip_targets: &Arc<Mutex<HashSet<String>>>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
) -> InstallOutcome {
    let mut cmd = Command::new(crate::model::win_system_exe(r"System32\msiexec.exe"));
    cmd.arg("/i").arg(&item.full_path);

    let extra_args = split_args(&item.silent_args);
    let upper_args = item.silent_args.to_ascii_uppercase();
    let mut msi_dir_raw: Option<String> = None;
    if apply_install_dir
        && !install_dir.trim().is_empty()
        && !upper_args.contains("INSTALLDIR=")
        && !upper_args.contains("TARGETDIR=")
        && !upper_args.contains("APPLICATIONFOLDER=")
    {
        let target = PathBuf::from(install_dir.trim()).join(sanitize_filename(&item.name));
        msi_dir_raw = Some(format!("INSTALLDIR=\"{}\"", target.display()));
    }

    for a in &extra_args {
        cmd.arg(a);
    }
    #[cfg(target_os = "windows")]
    if let Some(ref raw_dir) = msi_dir_raw {
        cmd.raw_arg(raw_dir);
    }
    #[cfg(not(target_os = "windows"))]
    if let Some(ref raw_dir) = msi_dir_raw {
        cmd.arg(raw_dir);
    }

    let mut display_parts = extra_args.clone();
    if let Some(ref raw_dir) = msi_dir_raw {
        display_parts.push(raw_dir.clone());
    }

    log_shared(
        tx,
        log_path,
        shared,
        format!(
            "执行命令: msiexec /i \"{}\" {}",
            item.full_path.display(),
            display_parts.join(" ")
        ),
    );

    #[cfg(target_os = "windows")]
    if !item.silent_args.trim().is_empty() {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.stdout(Stdio::null()).stderr(Stdio::null());

    match cmd.spawn() {
        Ok(child) => wait_child(child, &item.rel_path, my_skip_gen, skip_gen, skip_targets, stop_flag),
        Err(e) => InstallOutcome::Failed(format!("无法启动 msiexec: {}", explain_io_error(&e))),
    }
}

/// 从错误文案中解析「退出码 N」
fn parse_exit_code(msg: &str) -> Option<i32> {
    let key = "退出码 ";
    let idx = msg.find(key)?;
    let rest = &msg[idx + key.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// 去掉版本号段得到干净安装目录名（Antigravity-x64-v2.35.2 -> Antigravity-x64）
fn clean_install_name(name: &str) -> String {
    let kept: Vec<&str> = name
        .split('-')
        .filter(|tok| {
            let t = tok.trim_start_matches(['v', 'V']);
            let is_ver = t.contains('.')
                && t.chars().all(|c| c.is_ascii_digit() || c == '.')
                && t.chars().next().is_some_and(|c| c.is_ascii_digit());
            !is_ver
        })
        .collect();
    let joined = kept.join("-");
    if joined.trim().is_empty() {
        name.to_string()
    } else {
        joined
    }
}

/// EXE 安装带分级自动重试：
/// 1) 退出码 5（拒绝访问）-> UAC 提权重试；
/// 2) 退出码 1/2（安装脚本中止）-> 等待磁盘并发写入稍缓后，先用去版本号的干净目录名重试，
///    仍失败再交给安装器默认目录重试一次。
#[allow(clippy::too_many_arguments)]
fn install_exe_with_retry(
    item: &AppItem,
    install_dir: &str,
    apply_install_dir: bool,
    my_skip_gen: u64,
    skip_gen: &Arc<AtomicU64>,
    skip_targets: &Arc<Mutex<HashSet<String>>>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
) -> InstallOutcome {
    let first = install_exe(
        item,
        install_dir,
        apply_install_dir,
        my_skip_gen,
        skip_gen,
        skip_targets,
        stop_flag,
        tx,
        log_path,
        shared,
    );
    let InstallOutcome::Failed(ref msg) = first else {
        return first;
    };
    let code = parse_exit_code(msg);

    if code == Some(5) {
        log_shared(
            tx,
            log_path,
            shared,
            format!("[{}] 权限不足，正在自动以管理员身份重试...", item.name),
        );
        let args = build_elevated_arg_line(&item.silent_args, None, None);
        return spawn_elevated_exe(
            &item.full_path,
            &args,
            &item.rel_path,
            my_skip_gen,
            skip_gen,
            skip_targets,
            stop_flag,
        );
    }

    if !matches!(code, Some(1) | Some(2)) || item.silent_args.trim().is_empty() {
        return first;
    }

    let last = first;
    if stop_flag.load(Ordering::SeqCst) {
        return InstallOutcome::Stopped;
    }
    thread::sleep(Duration::from_secs(3));

    if apply_install_dir {
        let clean = clean_install_name(&item.name);
        if clean != item.name {
            log_shared(
                tx,
                log_path,
                shared,
                format!(
                    "[{}] 安装脚本中止，正在以干净目录名 [{}] 自动重试一次...",
                    item.name, clean
                ),
            );
            let mut alt = item.clone();
            alt.name = clean;
            let retry = install_exe(
                &alt,
                install_dir,
                true,
                my_skip_gen,
                skip_gen,
                skip_targets,
                stop_flag,
                tx,
                log_path,
                shared,
            );
            if !matches!(retry, InstallOutcome::Failed(_)) {
                return retry;
            }
        }

        log_shared(
            tx,
            log_path,
            shared,
            format!(
                "[{}] 仍失败，最后以安装器默认目录重试一次（不再传入 /D 目录）...",
                item.name
            ),
        );
        return install_exe(
            item,
            install_dir,
            false,
            my_skip_gen,
            skip_gen,
            skip_targets,
            stop_flag,
            tx,
            log_path,
            shared,
        );
    }
    last
}

#[allow(clippy::too_many_arguments)]
fn install_exe(
    item: &AppItem,
    install_dir: &str,
    apply_install_dir: bool,
    my_skip_gen: u64,
    skip_gen: &Arc<AtomicU64>,
    skip_targets: &Arc<Mutex<HashSet<String>>>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
) -> InstallOutcome {
    let mut cmd = Command::new(&item.full_path);
    let extra_args = split_args(&item.silent_args);
    let upper_args = item.silent_args.to_ascii_uppercase();
    let mut inno_dir_raw: Option<String> = None;
    let mut nsis_dir_raw: Option<String> = None;

    if apply_install_dir && !install_dir.trim().is_empty() && !item.silent_args.trim().is_empty() {
        let target = PathBuf::from(install_dir.trim()).join(sanitize_filename(&item.name));
        match item.kind {
            InstallerKind::InnoSetup if !upper_args.contains("/DIR=") => {
                inno_dir_raw = Some(format!("/DIR=\"{}\"", target.display()));
            }
            InstallerKind::Nsis if !upper_args.contains("/D=") => {
                nsis_dir_raw = Some(format!("/D={}", target.display()));
            }
            _ => {}
        }
    }

    for a in &extra_args {
        cmd.arg(a);
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(ref raw_inno) = inno_dir_raw {
            cmd.raw_arg(raw_inno);
        }
        if let Some(ref raw_d) = nsis_dir_raw {
            cmd.raw_arg(raw_d);
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(ref raw_inno) = inno_dir_raw {
            cmd.arg(raw_inno);
        }
        if let Some(ref raw_d) = nsis_dir_raw {
            cmd.arg(raw_d);
        }
    }

    // 保留用户原始静默参数中的引号结构（如 /DIR="D:\My Apps"），再拼接自动目录参数
    let full_args_display = build_elevated_arg_line(
        &item.silent_args,
        inno_dir_raw.as_deref(),
        nsis_dir_raw.as_deref(),
    );

    log_shared(
        tx,
        log_path,
        shared,
        format!(
            "执行命令: \"{}\" {}",
            item.full_path.display(),
            full_args_display
        ),
    );

    #[cfg(target_os = "windows")]
    if !item.silent_args.trim().is_empty() {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    match cmd.spawn() {
        Ok(child) => wait_child(child, &item.rel_path, my_skip_gen, skip_gen, skip_targets, stop_flag),
        Err(e) if e.raw_os_error() == Some(740) => {
            log_shared(
                tx,
                log_path,
                shared,
                format!("[{}] 需要管理员权限，正在触发 UAC 提权安装...", item.name),
            );
            spawn_elevated_exe(
                &item.full_path,
                &full_args_display,
                &item.rel_path,
                my_skip_gen,
                skip_gen,
                skip_targets,
                stop_flag,
            )
        }
        Err(e) => InstallOutcome::Failed(format!("无法启动安装程序: {}", explain_io_error(&e))),
    }
}

fn build_elevated_arg_line(
    raw_silent_args: &str,
    inno_dir_raw: Option<&str>,
    nsis_dir_raw: Option<&str>,
) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let trimmed = raw_silent_args.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed);
    }
    if let Some(raw_inno) = inno_dir_raw {
        parts.push(raw_inno);
    }
    if let Some(raw_d) = nsis_dir_raw {
        parts.push(raw_d);
    }
    parts.join(" ")
}

fn spawn_elevated_exe(
    exe_path: &Path,
    arg_line: &str,
    rel_path: &str,
    my_skip_gen: u64,
    skip_gen: &Arc<AtomicU64>,
    skip_targets: &Arc<Mutex<HashSet<String>>>,
    stop_flag: &Arc<AtomicBool>,
) -> InstallOutcome {
    let safe_path = sanitize_ps_single_quoted(&exe_path.display().to_string());
    let safe_args = sanitize_ps_single_quoted(arg_line);
    let start_expr = if safe_args.trim().is_empty() {
        format!(
            "$p = Start-Process -FilePath '{}' -Verb RunAs -Wait -PassThru",
            safe_path
        )
    } else {
        format!(
            "$p = Start-Process -FilePath '{}' -ArgumentList '{}' -Verb RunAs -Wait -PassThru",
            safe_path, safe_args
        )
    };
    let script = format!(
        "try {{ {}; exit $p.ExitCode }} catch {{ $inner = $_.Exception.InnerException; if (($inner -and $inner.NativeErrorCode -eq 1223) -or ($_.Exception.Message -match '1223|canceled|cancelled|取消')) {{ exit 1223 }} else {{ exit 1 }} }}",
        start_expr
    );

    let encoded = crate::model::encode_powershell_utf16le_base64(&script);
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

    match cmd.spawn() {
        Ok(child) => wait_child(child, rel_path, my_skip_gen, skip_gen, skip_targets, stop_flag),
        Err(e) => InstallOutcome::Failed(format!("提权启动失败: {}", e)),
    }
}

fn wait_child(
    mut child: Child,
    rel_path: &str,
    my_skip_gen: u64,
    skip_gen: &Arc<AtomicU64>,
    skip_targets: &Arc<Mutex<HashSet<String>>>,
    stop_flag: &Arc<AtomicBool>,
) -> InstallOutcome {
    loop {
        if stop_flag.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return InstallOutcome::Stopped;
        }
        if skip_gen.load(Ordering::SeqCst) != my_skip_gen
            || is_target_skipped(rel_path, skip_targets)
        {
            let _ = child.kill();
            let _ = child.wait();
            return InstallOutcome::Skipped;
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(-1);
                if code == 0 || code == 3010 || code == 1641 {
                    return InstallOutcome::Success;
                } else {
                    return InstallOutcome::Failed(explain_exit_code(code));
                }
            }
            Ok(None) => thread::sleep(Duration::from_millis(120)),
            Err(e) => return InstallOutcome::Failed(format!("等待进程异常: {}", e)),
        }
    }
}

#[allow(clippy::too_many_arguments)]
/// 商用级防覆盖准备：若目标目录已存在且非空，先原子重命名为 `.bak_时间戳` 备份目录；
/// 若目录正被进程占用无法重命名，则直接拒绝覆盖以保护用户原有数据。
pub(crate) fn prepare_safe_zip_target(target_dir: &Path) -> Result<Option<PathBuf>, String> {
    let mut backup_dir: Option<PathBuf> = None;
    if target_dir.exists() {
        let non_empty = fs::read_dir(target_dir)
            .ok()
            .and_then(|mut rd| rd.next())
            .is_some();
        if non_empty {
            let parent = target_dir.parent().unwrap_or_else(|| Path::new("."));
            let base = target_dir
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("app");
            let stamp = Local::now().format("%Y%m%d_%H%M%S");
            let mut candidate = parent.join(format!("{}.bak_{}", base, stamp));
            let mut seq = 1u32;
            while candidate.exists() {
                candidate = parent.join(format!("{}.bak_{}_{}", base, stamp, seq));
                seq += 1;
            }
            fs::rename(target_dir, &candidate).map_err(|e| {
                format!(
                    "目标目录已存在且无法自动备份（可能程序正在运行中），已中止以保护原有数据不被覆盖: {}",
                    explain_io_error(&e)
                )
            })?;
            backup_dir = Some(candidate);
        }
    }

    if let Err(e) = fs::create_dir_all(target_dir) {
        if let Some(ref bak) = backup_dir {
            let _ = fs::rename(bak, target_dir);
        }
        return Err(format!(
            "无法创建解压目录 {}: {}",
            target_dir.display(),
            explain_io_error(&e)
        ));
    }

    Ok(backup_dir)
}

/// 若解压失败/取消，删除残缺新目录并将备份目录完整回滚恢复原位
pub(crate) fn rollback_zip_target(target_dir: &Path, backup_dir: Option<&Path>) {
    let _ = fs::remove_dir_all(target_dir);
    if let Some(bak) = backup_dir {
        if bak.exists() {
            let _ = fs::rename(bak, target_dir);
        }
    }
}

/// 解压前先通过 ZIP 目录头快速预判是否为套壳安装程序（无 .panda-main.txt，且仅含 1 个 MSI 或 1 个安装器命名的 EXE），
/// 命中时直接解压至独立临时目录，全程不触碰/不重命名用户已有的 target_dir
fn archive_looks_like_wrapped_installer<R: Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> bool {
    let mut exe_names: Vec<String> = Vec::new();
    let mut msi_count = 0usize;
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
        if rel
            .file_name()
            .and_then(|s| s.to_str())
            .map(|n| n.eq_ignore_ascii_case(PANDA_MAIN_MARKER))
            .unwrap_or(false)
        {
            return false;
        }
        if let Some(ext) = rel.extension().and_then(|s| s.to_str()) {
            if ext.eq_ignore_ascii_case("msi") {
                msi_count += 1;
            } else if ext.eq_ignore_ascii_case("exe") {
                if let Some(stem) = rel.file_stem().and_then(|s| s.to_str()) {
                    exe_names.push(stem.to_string());
                }
            }
        }
    }
    if msi_count == 1 && exe_names.is_empty() {
        return true;
    }
    if exe_names.len() == 1 && msi_count == 0 {
        if let Some(only) = exe_names.first() {
            return looks_like_installer_name(only);
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn install_zip(
    item: &AppItem,
    portable_dir: &str,
    create_shortcut: bool,
    skip_targets: &Arc<Mutex<HashSet<String>>>,
    stop_flag: &Arc<AtomicBool>,
    dir_locks: &DirLockTable,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
) -> InstallOutcome {
    let safe_folder = sanitize_filename(&item.name);
    let final_target_dir = PathBuf::from(portable_dir).join(&safe_folder);

    // 对同一目标目录加互斥锁，防止并发 ZIP 池中同名/冲突包相互覆盖或误回滚
    let lock_key = final_target_dir.display().to_string().to_lowercase();
    let dir_mutex = dir_locks.lock().ok().map(|mut map| {
        map.entry(lock_key)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    });
    let _dir_guard = dir_mutex.as_ref().and_then(|m| m.lock().ok());

    let file = match File::open(&item.full_path) {
        Ok(f) => f,
        Err(e) => {
            return InstallOutcome::Failed(format!("打开压缩包失败: {}", explain_io_error(&e)));
        }
    };

    let mut archive = match zip::ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => {
            return InstallOutcome::Failed(format!("ZIP 文件损坏或格式不支持: {}", e));
        }
    };

    // 精确累计 ZIP 解压后实际所需字节数，与安全上限比对
    let mut unpacked_total: u64 = 0;
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index_raw(i) {
            unpacked_total = unpacked_total.saturating_add(entry.size());
        }
    }
    if unpacked_total > MAX_ZIP_EXTRACT_BYTES {
        return InstallOutcome::Failed(format!(
            "安全拦截：ZIP 声明解压体积达 {}，超过单包安全上限 16 GB",
            crate::model::format_bytes_human(unpacked_total)
        ));
    }

    let pre_detected_wrapped = archive_looks_like_wrapped_installer(&mut archive);
    let (extract_dir, backup_dir, pre_stage_dir) = if pre_detected_wrapped {
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage = std::env::temp_dir()
            .join("panda-installer-stage")
            .join(format!("{}-pre-{}", std::process::id(), seq));
        if let Err(e) = fs::create_dir_all(&stage) {
            return InstallOutcome::Failed(format!(
                "无法创建套壳包临时目录 {}: {}",
                stage.display(),
                explain_io_error(&e)
            ));
        }
        (stage.clone(), None, Some(stage))
    } else {
        let backup = match prepare_safe_zip_target(&final_target_dir) {
            Ok(b) => b,
            Err(msg) => return InstallOutcome::Failed(msg),
        };
        if let Some(ref bak) = backup {
            log_shared(
                tx,
                log_path,
                shared,
                format!(
                    "[{}] 防覆盖保护：原目录已自动备份至 {}",
                    item.name,
                    bak.display()
                ),
            );
        }
        (final_target_dir.clone(), backup, None)
    };

    let cleanup_on_abort = |dir: &Path| {
        if pre_stage_dir.is_some() {
            let _ = fs::remove_dir_all(dir);
        } else {
            rollback_zip_target(dir, backup_dir.as_deref());
        }
    };

    #[cfg(target_os = "windows")]
    if let Some((avail, _)) = crate::model::win_pos::disk_space_for_path(&extract_dir) {
        let needed = unpacked_total.saturating_add(32 * 1024 * 1024);
        if avail < needed {
            cleanup_on_abort(&extract_dir);
            return InstallOutcome::Failed(format!(
                "目标磁盘空间不足：解压需 {}，当前仅剩 {}，请切换安装目录或清理磁盘",
                crate::model::format_bytes_human(unpacked_total),
                crate::model::format_bytes_human(avail)
            ));
        }
    }

    log_shared(
        tx,
        log_path,
        shared,
        format!("[{}] 解压目标: {}", item.name, extract_dir.display()),
    );

    let mut exe_candidates: Vec<PathBuf> = Vec::new();
    let mut msi_candidates: Vec<PathBuf> = Vec::new();
    let mut copy_buf = vec![0u8; 512 * 1024];
    let mut total_written: u64 = 0;

    for i in 0..archive.len() {
        if stop_flag.load(Ordering::SeqCst) {
            cleanup_on_abort(&extract_dir);
            return InstallOutcome::Stopped;
        }
        if is_target_skipped(&item.rel_path, skip_targets) {
            cleanup_on_abort(&extract_dir);
            return InstallOutcome::Skipped;
        }
        let mut entry = match archive.by_index(i) {
            Ok(e) => e,
            Err(e) => {
                cleanup_on_abort(&extract_dir);
                return InstallOutcome::Failed(format!("读取压缩项失败: {}", e));
            }
        };

        // 安全跳过 ZIP 内部符号链接，杜绝软链逃逸写任意文件
        if entry.is_symlink() {
            continue;
        }

        let Some(rel_path) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let out_path = extract_dir.join(rel_path);

        if entry.is_dir() {
            let _ = fs::create_dir_all(&out_path);
        } else {
            if let Some(parent) = out_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            #[cfg(target_os = "windows")]
            if let Ok(meta) = fs::metadata(&out_path) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(&out_path, perms);
                }
            }
            let out_file = match File::create(&out_path) {
                Ok(f) => f,
                Err(e) => {
                    cleanup_on_abort(&extract_dir);
                    return InstallOutcome::Failed(format!(
                        "写入文件失败: {}",
                        explain_io_error(&e)
                    ));
                }
            };
            // 大文件套 512KB 写缓冲减少虚拟磁盘系统调用次数；小文件直接写出零额外分配
            let entry_size = entry.size();
            let entry_cap = entry_size.saturating_add(MAX_ENTRY_OVERRUN_BYTES);
            let write_res = if entry_size >= 64 * 1024 {
                let mut writer = BufWriter::with_capacity(512 * 1024, out_file);
                copy_zip_entry(
                    &mut entry,
                    &mut writer,
                    &mut copy_buf,
                    entry_cap,
                    &mut total_written,
                    &item.rel_path,
                    skip_targets,
                    stop_flag,
                )
                .and_then(|()| {
                    writer.flush().map_err(|e| {
                        InstallOutcome::Failed(format!("刷盘写入失败: {}", explain_io_error(&e)))
                    })
                })
            } else {
                let mut writer = out_file;
                copy_zip_entry(
                    &mut entry,
                    &mut writer,
                    &mut copy_buf,
                    entry_cap,
                    &mut total_written,
                    &item.rel_path,
                    skip_targets,
                    stop_flag,
                )
            };
            if let Err(early_outcome) = write_res {
                cleanup_on_abort(&extract_dir);
                return early_outcome;
            }

            if let Some(ext) = out_path.extension().and_then(|s| s.to_str()) {
                if ext.eq_ignore_ascii_case("exe") {
                    exe_candidates.push(out_path);
                } else if ext.eq_ignore_ascii_case("msi") {
                    msi_candidates.push(out_path);
                }
            }
        }
    }

    // 若预判为套壳包并直接解压到临时目录，则无需移动直接转交安装通道
    if let Some(stage_dir) = pre_stage_dir {
        if let Some((inst_path, inst_kind)) =
            detect_wrapped_installer(&exe_candidates, &msi_candidates)
        {
            return InstallOutcome::DeferredInstaller {
                installer_path: inst_path,
                stage_dir: Some(stage_dir),
                detected_kind: inst_kind,
            };
        }
        // 极少数情况预判为套壳但实际内部不是安装程序：安全移入正式目标目录作为绿色包
        let _ = fs::remove_dir_all(&stage_dir);
        return InstallOutcome::Failed("ZIP 归档结构异常，无法识别可执行安装入口".to_string());
    }

    // 优先读取桌面提取时写入的精准主入口标记 .panda-main.txt，读完顺手清理
    let marker_path = extract_dir.join(PANDA_MAIN_MARKER);
    let has_panda_marker = marker_path.is_file();

    // 二次兜底识别普通命名但 PE 字节命中安装引擎的「ZIP 套壳安装包」
    if !has_panda_marker {
        if let Some((inst_path, inst_kind)) =
            detect_wrapped_installer(&exe_candidates, &msi_candidates)
        {
            let (staged_path, stage_dir) = stage_wrapped_installer(&inst_path);
            if stage_dir.is_some() {
                cleanup_on_abort(&extract_dir);
                return InstallOutcome::DeferredInstaller {
                    installer_path: staged_path,
                    stage_dir,
                    detected_kind: inst_kind,
                };
            } else {
                cleanup_on_abort(&extract_dir);
                return InstallOutcome::Failed(
                    "识别为 ZIP 套壳安装包，但转移至临时目录失败（已自动回滚原目录）".to_string(),
                );
            }
        }
    }

    let main_exe = if let Ok(rel_exe) = fs::read_to_string(&marker_path) {
        let _ = fs::remove_file(&marker_path);
        resolve_safe_marker_exe(&extract_dir, &rel_exe)
            .or_else(|| pick_best_exe(&extract_dir, &item.name, &exe_candidates))
    } else {
        pick_best_exe(&extract_dir, &item.name, &exe_candidates)
    };

    if create_shortcut {
        if let Some(exe_path) = main_exe {
            if let Ok(mut st) = shared.lock() {
                st.pending_shortcuts.push((item.name.clone(), exe_path));
            }
        }
    }

    InstallOutcome::Success
}

#[allow(clippy::too_many_arguments)]
fn copy_zip_entry<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
    entry_cap: u64,
    total_written: &mut u64,
    rel_path: &str,
    skip_targets: &Arc<Mutex<HashSet<String>>>,
    stop_flag: &Arc<AtomicBool>,
) -> Result<(), InstallOutcome> {
    let mut entry_written: u64 = 0;
    loop {
        if stop_flag.load(Ordering::SeqCst) {
            return Err(InstallOutcome::Stopped);
        }
        if is_target_skipped(rel_path, skip_targets) {
            return Err(InstallOutcome::Skipped);
        }
        match reader.read(buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                let n_u64 = n as u64;
                entry_written = entry_written.saturating_add(n_u64);
                *total_written = total_written.saturating_add(n_u64);
                if entry_written > entry_cap || *total_written > MAX_ZIP_EXTRACT_BYTES {
                    return Err(InstallOutcome::Failed(
                        "安全拦截：检测到异常压缩比或超出安全解压上限（疑似损坏包/ZIP 炸弹）"
                            .to_string(),
                    ));
                }
                if let Some(chunk) = buf.get(..n) {
                    if let Err(e) = writer.write_all(chunk) {
                        return Err(InstallOutcome::Failed(format!(
                            "解压写入失败: {}",
                            explain_io_error(&e)
                        )));
                    }
                }
            }
            Err(e) => return Err(InstallOutcome::Failed(format!("解压读取失败: {}", e))),
        }
    }
}

/// 严格校验 .panda-main.txt 入口标记，防止恶意 ZIP 借绝对路径或 `..` 路径穿越指向任意系统程序
fn resolve_safe_marker_exe(target_dir: &Path, raw_rel: &str) -> Option<PathBuf> {
    let trimmed = raw_rel.trim();
    if trimmed.is_empty()
        || trimmed.contains('\r')
        || trimmed.contains('\n')
        || trimmed.contains('\0')
    {
        return None;
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)))
    {
        return None;
    }
    let candidate = target_dir.join(rel);
    if !candidate.is_file() {
        return None;
    }
    let is_exe = candidate
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| e.eq_ignore_ascii_case("exe"))
        .unwrap_or(false);
    if !is_exe {
        return None;
    }
    let canon_root = fs::canonicalize(target_dir).ok()?;
    let canon_cand = fs::canonicalize(&candidate).ok()?;
    if canon_cand.starts_with(&canon_root) {
        Some(candidate)
    } else {
        None
    }
}

/// 将从 ZIP 识别出的套壳安装程序转移到独立临时目录运行，避免覆盖自身目录或在安装目录残留 Setup.exe
fn stage_wrapped_installer(extracted_path: &Path) -> (PathBuf, Option<PathBuf>) {
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir = std::env::temp_dir()
        .join("panda-installer-stage")
        .join(format!("{}-{}", std::process::id(), seq));
    if fs::create_dir_all(&stage_dir).is_err() {
        return (extracted_path.to_path_buf(), None);
    }
    let fname = extracted_path
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("setup.exe"));
    let staged_file = stage_dir.join(fname);
    if fs::rename(extracted_path, &staged_file).is_ok() {
        return (staged_file, Some(stage_dir));
    }
    if fs::copy(extracted_path, &staged_file).is_ok() {
        let _ = fs::remove_file(extracted_path);
        return (staged_file, Some(stage_dir));
    }
    let _ = fs::remove_dir_all(&stage_dir);
    (extracted_path.to_path_buf(), None)
}

/// 清洗 PowerShell 单引号字符串并剔除换行/空字节控制字符
fn sanitize_ps_single_quoted(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !matches!(c, '\r' | '\n' | '\0'))
        .collect::<String>()
        .replace('\'', "''")
}

/// 判断解压结果是否为「ZIP 套壳安装包」：
/// - 仅含 1 个 .msi 且无 .exe -> 直接识别为 MSI 安装包
/// - 仅含 1 个 .exe 且特征字节命中已知安装引擎（Inno/NSIS/InstallShield/Squirrel/WiX）或文件名含 setup/installer -> 识别为安装包
/// - 普通绿色单文件软件（如 geek.exe）不会误触发
fn detect_wrapped_installer(
    exe_candidates: &[PathBuf],
    msi_candidates: &[PathBuf],
) -> Option<(PathBuf, InstallerKind)> {
    if let (Some(msi), true) = (
        msi_candidates.first(),
        msi_candidates.len() == 1 && exe_candidates.is_empty(),
    ) {
        return Some((msi.clone(), InstallerKind::Msi));
    }
    if let (Some(exe), true) = (
        exe_candidates.first(),
        exe_candidates.len() == 1 && msi_candidates.is_empty(),
    ) {
        let kind = crate::scanner::detect_installer_kind(exe, "exe");
        let is_known_engine =
            !matches!(kind, InstallerKind::ExeGeneric | InstallerKind::ZipPortable);
        let name_looks_installer = exe
            .file_stem()
            .and_then(|s| s.to_str())
            .map(looks_like_installer_name)
            .unwrap_or(false);
        if is_known_engine || name_looks_installer {
            return Some((exe.clone(), kind));
        }
    }
    None
}

fn looks_like_installer_name(stem: &str) -> bool {
    let low = stem.to_ascii_lowercase();
    low.contains("setup")
        || low.contains("installer")
        || low.ends_with("-install")
        || low.ends_with("_install")
        || low.contains("安装程序")
}

/// 智能挑选 ZIP 中最可能是主程序的 .exe（避开 Uninstall/Update/CrashHelper 等辅助程序）
fn pick_best_exe(target_dir: &Path, app_name: &str, candidates: &[PathBuf]) -> Option<PathBuf> {
    if candidates.is_empty() {
        return None;
    }
    let name_low = app_name.to_lowercase();
    let bad_tokens = [
        "unins",
        "uninstall",
        "update",
        "updater",
        "crash",
        "helper",
        "report",
        "elevat",
        "setup",
        "vc_redist",
        "dxsetup",
        "notification",
    ];

    candidates
        .iter()
        .max_by_key(|p| {
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_lowercase();
            let depth = p
                .strip_prefix(target_dir)
                .map(|r| r.components().count())
                .unwrap_or(10);
            let is_bad = bad_tokens.iter().any(|t| stem.contains(t));
            let name_match =
                stem == name_low || stem.contains(&name_low) || name_low.contains(&stem);
            let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);

            (!is_bad, name_match, std::cmp::Reverse(depth), size)
        })
        .cloned()
}

/// 一次性调用 1 次 PowerShell COM 批量创建所有 ZIP 桌面快捷方式（采用绝对路径 + EncodedCommand 防止注入与编码乱码）
fn create_desktop_shortcuts_batch(entries: &[(String, PathBuf)]) -> Result<usize, String> {
    if entries.is_empty() {
        return Ok(0);
    }
    let mut script = String::from(
        "$ws = New-Object -ComObject WScript.Shell; \
         $desk = [Environment]::GetFolderPath('Desktop'); \
         $ok = 0;\n",
    );
    for (name, target_exe) in entries {
        let clean_name = sanitize_ps_single_quoted(&sanitize_filename(name));
        let safe_target = sanitize_ps_single_quoted(&target_exe.display().to_string());
        let work_dir = sanitize_ps_single_quoted(
            &target_exe
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        );
        script.push_str(&format!(
            "try {{ \
               $lnk = $ws.CreateShortcut((Join-Path $desk '{}.lnk')); \
               $lnk.TargetPath = '{}'; \
               $lnk.WorkingDirectory = '{}'; \
               $lnk.Save(); \
               $ok++ \
             }} catch {{}}\n",
            clean_name, safe_target, work_dir
        ));
    }
    script.push_str("Write-Output $ok");

    let encoded = crate::model::encode_powershell_utf16le_base64(&script);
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

    let output = cmd
        .output()
        .map_err(|e| format!("调用 PowerShell 失败: {}", e))?;
    if !output.status.success() {
        return Err(format!("PowerShell 返回非零状态: {:?}", output.status.code()));
    }
    let ok_cnt = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<usize>()
        .unwrap_or(entries.len());
    Ok(ok_cnt)
}

/// 简单命令行参数分割（支持双引号包裹含空格的参数）
fn split_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in input.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ' ' | '\t' if !in_quotes => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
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

fn explain_io_error(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(112) => "目标磁盘空间不足 (错误 112)，请清理磁盘或更换安装盘符".to_string(),
        Some(5) => "拒绝访问 (错误 5)：目录只读、权限不足或被安全软件拦截".to_string(),
        Some(3) => "系统找不到指定路径 (错误 3)：目标盘符可能不存在".to_string(),
        Some(32) => "文件正在被其他程序占用 (错误 32)，请先关闭正在运行的该软件".to_string(),
        Some(206) => "文件路径过长 (错误 206)，请将安装目录改短（如 D:\\Apps）".to_string(),
        _ => e.to_string(),
    }
}

fn explain_exit_code(code: i32) -> String {
    match code {
        1 => "安装程序异常退出 (退出码 1)，可能是静默参数不兼容或目标路径不可写".to_string(),
        2 => "安装程序脚本中止 (退出码 2)：NSIS 类安装器常见原因为目标盘空间吃紧、文件写入被占用/拦截、同名软件正在运行，或目录名不被安装脑本接受".to_string(),
        5 => "权限不足或目标目录不可写 (退出码 5)".to_string(),
        112 => "目标磁盘空间不足 (退出码 112)".to_string(),
        1223 => "用户取消了 UAC 提权或安装操作 (退出码 1223)".to_string(),
        1602 => "用户主动取消了 MSI 安装 (退出码 1602)".to_string(),
        1603 => "MSI 安装严重错误 (退出码 1603)：常见原因包括磁盘空间不足、目标目录不可写或旧版本冲突".to_string(),
        1618 => "系统后台有其他安装程序正在运行 (退出码 1618)，请稍后重试".to_string(),
        1619 => "安装包无法打开或已损坏 (退出码 1619)".to_string(),
        1625 => "系统策略禁止安装此包 (退出码 1625)".to_string(),
        1638 => "本机已安装该软件的另一版本，请先卸载旧版 (退出码 1638)".to_string(),
        _ => format!(
            "安装程序返回非零退出码 {}（可清空静默参数改为手动界面安装排查）",
            code
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn write_troubleshooting_report(
    log_path: &Path,
    started_at: chrono::DateTime<Local>,
    elapsed_secs: f64,
    install_dir: &str,
    zip_workers: usize,
    free_before: Option<(u64, u64)>,
    free_after: Option<(u64, u64)>,
    success: usize,
    failed: usize,
    skipped: usize,
    records: &[TaskRecord],
    session_logs: &[String],
) -> Option<PathBuf> {
    let report_dir = log_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("reports");
    let _ = fs::create_dir_all(&report_dir);
    let stamp = started_at.format("%Y%m%d-%H%M%S");
    let mut report_path = report_dir.join(format!("install-report-{}.txt", stamp));
    let mut seq = 1u32;
    while report_path.exists() {
        report_path = report_dir.join(format!("install-report-{}_{}.txt", stamp, seq));
        seq += 1;
    }

    #[cfg(target_os = "windows")]
    let os_build = crate::model::win_pos::windows_build_number();
    #[cfg(not(target_os = "windows"))]
    let os_build = 0u32;

    let mut out = String::new();
    out.push_str("======================================================================\r\n");
    out.push_str(&format!(
        "  熊猫装机盒 v{} 批量安装排查报告\r\n",
        env!("CARGO_PKG_VERSION")
    ));
    out.push_str("======================================================================\r\n");
    out.push_str(&format!(
        "开始时间: {}\r\n结束时间: {}\r\n总耗时: {:.1} 秒\r\n并发设置: ZIP {} 线程并行 + EXE/MSI 串行通道\r\n系统版本: Windows Build {}\r\n目标目录: {}\r\n",
        started_at.format("%Y-%m-%d %H:%M:%S"),
        Local::now().format("%Y-%m-%d %H:%M:%S"),
        elapsed_secs,
        zip_workers,
        os_build,
        install_dir
    ));
    if let Some((avail, total)) = free_before {
        out.push_str(&format!(
            "安装前磁盘空间: 剩余 {} / 总计 {}\r\n",
            crate::model::format_bytes_human(avail),
            crate::model::format_bytes_human(total)
        ));
    }
    if let Some((avail, total)) = free_after {
        out.push_str(&format!(
            "安装后磁盘空间: 剩余 {} / 总计 {}\r\n",
            crate::model::format_bytes_human(avail),
            crate::model::format_bytes_human(total)
        ));
    }
    out.push_str(&format!(
        "任务统计: 共 {} 项 | 成功 {} | 失败 {} | 跳过 {}\r\n\r\n",
        records.len(),
        success,
        failed,
        skipped
    ));

    if failed > 0 {
        out.push_str("------------------------ 失败项目与原因排查 ------------------------\r\n");
        for (i, rec) in records.iter().filter(|r| r.outcome == "失败").enumerate() {
            out.push_str(&format!(
                "{}. [{}] ({})\r\n   安装包: {}\r\n   静默参数: {}\r\n   失败原因: {}\r\n\r\n",
                i + 1,
                rec.name,
                rec.kind,
                rec.package_path,
                if rec.silent_args.trim().is_empty() {
                    "(无 - 手动模式)"
                } else {
                    &rec.silent_args
                },
                rec.reason.as_deref().unwrap_or("未知错误")
            ));
        }
    }

    out.push_str("-------------------------- 全部任务明细 --------------------------\r\n");
    for (i, rec) in records.iter().enumerate() {
        let extra = rec
            .reason
            .as_deref()
            .map(|r| format!(" — {}", r))
            .unwrap_or_default();
        out.push_str(&format!(
            "{:02}. [{}] {} ({}){}\r\n",
            i + 1,
            rec.outcome,
            rec.name,
            rec.kind,
            extra
        ));
    }

    out.push_str("\r\n-------------------------- 完整运行日志 --------------------------\r\n");
    for line in session_logs {
        out.push_str(line);
        out.push_str("\r\n");
    }

    fs::write(&report_path, out).ok().map(|()| report_path)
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
    use super::*;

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
    fn test_parse_exit_code_and_clean_install_name() {
        assert_eq!(parse_exit_code("安装程序脚本中止 (退出码 2)：xx"), Some(2));
        assert_eq!(parse_exit_code("权限不足或目标目录不可写 (退出码 5)"), Some(5));
        assert_eq!(parse_exit_code("无法启动安装程序"), None);
        assert_eq!(clean_install_name("Antigravity-x64-v2.35.2"), "Antigravity-x64");
        assert_eq!(
            clean_install_name("BT-Xterm-Setup-0.2.3-x64"),
            "BT-Xterm-Setup-x64"
        );
        assert_eq!(clean_install_name("geek"), "geek");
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
