use crate::desktop::{sanitize_filename, PANDA_MAIN_MARKER};
use crate::model::{AppItem, InstallStatus, InstallerKind};
use chrono::Local;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

pub struct InstallHandle {
    pub rx: Receiver<WorkerEvent>,
    pub skip_current: Arc<AtomicBool>,
    pub stop_all: Arc<AtomicBool>,
}

pub fn start_install_queue(
    items: Vec<AppItem>,
    install_dir: String,
    apply_install_dir: bool,
    create_shortcut_for_zip: bool,
    log_file_path: PathBuf,
) -> InstallHandle {
    let (tx, rx) = mpsc::channel();
    let skip_current = Arc::new(AtomicBool::new(false));
    let stop_all = Arc::new(AtomicBool::new(false));

    let skip_flag = Arc::clone(&skip_current);
    let stop_flag = Arc::clone(&stop_all);

    thread::spawn(move || {
        let mut success = 0usize;
        let mut failed = 0usize;
        let mut skipped = 0usize;
        let mut failed_details: Vec<(String, String)> = Vec::new();
        let mut task_records: Vec<TaskRecord> = Vec::new();
        let mut session_logs: Vec<String> = Vec::new();

        let started_at = Local::now();
        let log_path = log_file_path;
        let target_root = Path::new(install_dir.trim());

        #[cfg(target_os = "windows")]
        let free_before = crate::model::win_pos::disk_space_for_path(target_root);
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

        record_log(
            &tx,
            &log_path,
            &mut session_logs,
            format!(
                "开始批量安装，共 {} 个任务，目标目录: {}{}",
                items.len(),
                install_dir,
                space_note
            ),
        );

        // 先校验目标安装根目录可写，避免整批任务因盘符只读/无权限逐个失败
        let needs_install_dir = items
            .iter()
            .any(|it| it.kind == InstallerKind::ZipPortable || apply_install_dir);
        if needs_install_dir && !install_dir.trim().is_empty() && !crate::model::is_dir_writable(target_root)
        {
            let err_msg = format!(
                "目标目录无写入权限或磁盘只读（{}），请点顶部「安装到」切换到其他可用磁盘",
                target_root.display()
            );
            record_log(&tx, &log_path, &mut session_logs, err_msg.clone());
            let total = items.len();
            for item in items {
                failed_details.push((item.name.clone(), err_msg.clone()));
                task_records.push(TaskRecord {
                    name: item.name.clone(),
                    kind: item.kind.label().to_string(),
                    package_path: item.full_path.display().to_string(),
                    silent_args: item.silent_args.clone(),
                    outcome: "失败".to_string(),
                    reason: Some(err_msg.clone()),
                });
                let _ = tx.send(WorkerEvent::ItemStatus {
                    rel_path: item.rel_path,
                    status: InstallStatus::Failed(err_msg.clone()),
                });
            }
            let report_path = write_troubleshooting_report(
                &log_path,
                started_at,
                &install_dir,
                free_before,
                free_before,
                0,
                total,
                0,
                &task_records,
                &session_logs,
            );
            let _ = tx.send(WorkerEvent::Finished {
                success: 0,
                failed: total,
                skipped: 0,
                failed_details,
                report_path,
            });
            return;
        }

        for item in items {
            if stop_flag.load(Ordering::SeqCst) {
                task_records.push(TaskRecord {
                    name: item.name.clone(),
                    kind: item.kind.label().to_string(),
                    package_path: item.full_path.display().to_string(),
                    silent_args: item.silent_args.clone(),
                    outcome: "跳过".to_string(),
                    reason: Some("队列已停止".to_string()),
                });
                let _ = tx.send(WorkerEvent::ItemStatus {
                    rel_path: item.rel_path.clone(),
                    status: InstallStatus::Skipped,
                });
                skipped += 1;
                continue;
            }

            skip_flag.store(false, Ordering::SeqCst);
            let _ = tx.send(WorkerEvent::ItemStatus {
                rel_path: item.rel_path.clone(),
                status: InstallStatus::Installing,
            });
            record_log(
                &tx,
                &log_path,
                &mut session_logs,
                format!("正在安装 [{}] ({})...", item.name, item.kind.label()),
            );

            // 安装前检测磁盘剩余空间，空间不足直接给出明确中文原因并跳过损坏写入
            #[cfg(target_os = "windows")]
            let pre_space_err = if item.kind == InstallerKind::ZipPortable || apply_install_dir {
                check_disk_space_for_item(&item, target_root)
            } else {
                None
            };
            #[cfg(not(target_os = "windows"))]
            let pre_space_err: Option<String> = None;

            let result = if let Some(space_err) = pre_space_err {
                InstallOutcome::Failed(space_err)
            } else {
                match item.kind {
                    InstallerKind::ZipPortable => install_zip(
                        &item,
                        &install_dir,
                        create_shortcut_for_zip,
                        &skip_flag,
                        &stop_flag,
                        &tx,
                        &log_path,
                        &mut session_logs,
                    ),
                    InstallerKind::Msi => install_msi(
                        &item,
                        &install_dir,
                        apply_install_dir,
                        &skip_flag,
                        &stop_flag,
                        &tx,
                        &log_path,
                        &mut session_logs,
                    ),
                    _ => install_exe(
                        &item,
                        &install_dir,
                        apply_install_dir,
                        &skip_flag,
                        &stop_flag,
                        &tx,
                        &log_path,
                        &mut session_logs,
                    ),
                }
            };

            match result {
                InstallOutcome::Success => {
                    success += 1;
                    record_log(
                        &tx,
                        &log_path,
                        &mut session_logs,
                        format!("[{}] 安装成功", item.name),
                    );
                    task_records.push(TaskRecord {
                        name: item.name.clone(),
                        kind: item.kind.label().to_string(),
                        package_path: item.full_path.display().to_string(),
                        silent_args: item.silent_args.clone(),
                        outcome: "成功".to_string(),
                        reason: None,
                    });
                    let _ = tx.send(WorkerEvent::ItemStatus {
                        rel_path: item.rel_path,
                        status: InstallStatus::Success,
                    });
                }
                InstallOutcome::Skipped => {
                    skipped += 1;
                    record_log(
                        &tx,
                        &log_path,
                        &mut session_logs,
                        format!("[{}] 已手动跳过", item.name),
                    );
                    task_records.push(TaskRecord {
                        name: item.name.clone(),
                        kind: item.kind.label().to_string(),
                        package_path: item.full_path.display().to_string(),
                        silent_args: item.silent_args.clone(),
                        outcome: "跳过".to_string(),
                        reason: Some("手动跳过".to_string()),
                    });
                    let _ = tx.send(WorkerEvent::ItemStatus {
                        rel_path: item.rel_path,
                        status: InstallStatus::Skipped,
                    });
                }
                InstallOutcome::Failed(msg) => {
                    failed += 1;
                    record_log(
                        &tx,
                        &log_path,
                        &mut session_logs,
                        format!("[{}] 安装失败: {}", item.name, msg),
                    );
                    failed_details.push((item.name.clone(), msg.clone()));
                    task_records.push(TaskRecord {
                        name: item.name.clone(),
                        kind: item.kind.label().to_string(),
                        package_path: item.full_path.display().to_string(),
                        silent_args: item.silent_args.clone(),
                        outcome: "失败".to_string(),
                        reason: Some(msg.clone()),
                    });
                    let _ = tx.send(WorkerEvent::ItemStatus {
                        rel_path: item.rel_path,
                        status: InstallStatus::Failed(msg),
                    });
                }
            }
        }

        #[cfg(target_os = "windows")]
        let free_after = crate::model::win_pos::disk_space_for_path(target_root);
        #[cfg(not(target_os = "windows"))]
        let free_after: Option<(u64, u64)> = None;

        record_log(
            &tx,
            &log_path,
            &mut session_logs,
            format!(
                "全部任务结束：成功 {}，失败 {}，跳过 {}",
                success, failed, skipped
            ),
        );

        let report_path = write_troubleshooting_report(
            &log_path,
            started_at,
            &install_dir,
            free_before,
            free_after,
            success,
            failed,
            skipped,
            &task_records,
            &session_logs,
        );
        if let Some(ref rp) = report_path {
            record_log(
                &tx,
                &log_path,
                &mut session_logs,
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
    });

    InstallHandle {
        rx,
        skip_current,
        stop_all,
    }
}

enum InstallOutcome {
    Success,
    Skipped,
    Failed(String),
}

#[allow(clippy::too_many_arguments)]
fn install_msi(
    item: &AppItem,
    install_dir: &str,
    apply_install_dir: bool,
    skip_flag: &Arc<AtomicBool>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    session_logs: &mut Vec<String>,
) -> InstallOutcome {
    let mut cmd = Command::new("msiexec");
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
        // MSI 规范要求属性赋值中的含空格路径仅包裹右侧值：INSTALLDIR="D:\Software\My App"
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

    record_log(
        tx,
        log_path,
        session_logs,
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
        Ok(child) => wait_child(child, skip_flag, stop_flag),
        Err(e) => InstallOutcome::Failed(format!("无法启动 msiexec: {}", explain_io_error(&e))),
    }
}

#[allow(clippy::too_many_arguments)]
fn install_exe(
    item: &AppItem,
    install_dir: &str,
    apply_install_dir: bool,
    skip_flag: &Arc<AtomicBool>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    session_logs: &mut Vec<String>,
) -> InstallOutcome {
    let mut cmd = Command::new(&item.full_path);
    let extra_args = split_args(&item.silent_args);
    let upper_args = item.silent_args.to_ascii_uppercase();
    let mut inno_dir_raw: Option<String> = None;
    let mut nsis_dir_raw: Option<String> = None;

    // 按安装引擎自动拼接安装目录参数（仅当用户未在静默参数中手动指定时）
    if apply_install_dir && !install_dir.trim().is_empty() && !item.silent_args.trim().is_empty() {
        let target = PathBuf::from(install_dir.trim()).join(sanitize_filename(&item.name));
        match item.kind {
            InstallerKind::InnoSetup if !upper_args.contains("/DIR=") => {
                // Inno Setup 官方语法：/DIR="D:\Software\App Name"
                inno_dir_raw = Some(format!("/DIR=\"{}\"", target.display()));
            }
            InstallerKind::Nsis if !upper_args.contains("/D=") => {
                // NSIS 规定 /D= 必须在命令行最后，且不能带引号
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

    let mut full_args_parts: Vec<String> = extra_args
        .iter()
        .map(|a| {
            if a.contains(' ') && !a.starts_with('"') {
                format!("\"{}\"", a)
            } else {
                a.clone()
            }
        })
        .collect();
    if let Some(ref raw_inno) = inno_dir_raw {
        full_args_parts.push(raw_inno.clone());
    }
    if let Some(ref raw_d) = nsis_dir_raw {
        full_args_parts.push(raw_d.clone());
    }
    let full_args_display = full_args_parts.join(" ");

    record_log(
        tx,
        log_path,
        session_logs,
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
        Ok(child) => wait_child(child, skip_flag, stop_flag),
        Err(e) if e.raw_os_error() == Some(740) => {
            // 需要管理员提权时，自动通过 PowerShell RunAs 触发 UAC 启动
            record_log(
                tx,
                log_path,
                session_logs,
                format!("[{}] 需要管理员权限，正在触发 UAC 提权安装...", item.name),
            );
            spawn_elevated_exe(
                &item.full_path,
                &full_args_display,
                skip_flag,
                stop_flag,
            )
        }
        Err(e) => InstallOutcome::Failed(format!("无法启动安装程序: {}", explain_io_error(&e))),
    }
}

fn spawn_elevated_exe(
    exe_path: &Path,
    arg_line: &str,
    skip_flag: &Arc<AtomicBool>,
    stop_flag: &Arc<AtomicBool>,
) -> InstallOutcome {
    let safe_path = exe_path.display().to_string().replace('\'', "''");
    let safe_args = arg_line.replace('\'', "''");
    let script = if safe_args.trim().is_empty() {
        format!(
            "$p = Start-Process -FilePath '{}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
            safe_path
        )
    } else {
        format!(
            "$p = Start-Process -FilePath '{}' -ArgumentList '{}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode",
            safe_path, safe_args
        )
    };

    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script]);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    match cmd.spawn() {
        Ok(child) => wait_child(child, skip_flag, stop_flag),
        Err(e) => InstallOutcome::Failed(format!("提权启动失败: {}", e)),
    }
}

fn wait_child(
    mut child: Child,
    skip_flag: &Arc<AtomicBool>,
    stop_flag: &Arc<AtomicBool>,
) -> InstallOutcome {
    loop {
        if skip_flag.load(Ordering::SeqCst) || stop_flag.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            return InstallOutcome::Skipped;
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(-1);
                // Windows 安装程序常见成功退出码：0（成功）、3010（成功但需重启）、1641（成功并触发重启）
                if code == 0 || code == 3010 || code == 1641 {
                    return InstallOutcome::Success;
                } else {
                    return InstallOutcome::Failed(explain_exit_code(code));
                }
            }
            Ok(None) => thread::sleep(Duration::from_millis(150)),
            Err(e) => return InstallOutcome::Failed(format!("等待进程异常: {}", e)),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn install_zip(
    item: &AppItem,
    portable_dir: &str,
    create_shortcut: bool,
    skip_flag: &Arc<AtomicBool>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    session_logs: &mut Vec<String>,
) -> InstallOutcome {
    let safe_folder = sanitize_filename(&item.name);
    let target_dir = PathBuf::from(portable_dir).join(&safe_folder);
    if let Err(e) = fs::create_dir_all(&target_dir) {
        return InstallOutcome::Failed(format!(
            "无法创建解压目录 {}: {}",
            target_dir.display(),
            explain_io_error(&e)
        ));
    }

    record_log(
        tx,
        log_path,
        session_logs,
        format!("正在解压到: {}", target_dir.display()),
    );

    let file = match File::open(&item.full_path) {
        Ok(f) => f,
        Err(e) => return InstallOutcome::Failed(format!("打开压缩包失败: {}", explain_io_error(&e))),
    };

    let mut archive = match zip::ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => return InstallOutcome::Failed(format!("ZIP 文件损坏或格式不支持: {}", e)),
    };

    // 精确累计 ZIP 解压后实际所需字节数，与目标盘剩余空间比对，空间不足立即明确提示
    let mut unpacked_total: u64 = 0;
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index_raw(i) {
            unpacked_total = unpacked_total.saturating_add(entry.size());
        }
    }
    #[cfg(target_os = "windows")]
    if let Some((avail, _)) = crate::model::win_pos::disk_space_for_path(&target_dir) {
        let needed = unpacked_total.saturating_add(32 * 1024 * 1024);
        if avail < needed {
            return InstallOutcome::Failed(format!(
                "目标磁盘空间不足：解压需 {}，当前仅剩 {}，请切换安装目录或清理磁盘",
                crate::model::format_bytes_human(unpacked_total),
                crate::model::format_bytes_human(avail)
            ));
        }
    }

    let mut exe_candidates: Vec<PathBuf> = Vec::new();
    let mut copy_buf = vec![0u8; 256 * 1024];

    for i in 0..archive.len() {
        if skip_flag.load(Ordering::SeqCst) || stop_flag.load(Ordering::SeqCst) {
            return InstallOutcome::Skipped;
        }
        let mut entry = match archive.by_index(i) {
            Ok(e) => e,
            Err(e) => return InstallOutcome::Failed(format!("读取压缩项失败: {}", e)),
        };

        let Some(rel_path) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
            continue;
        };
        let out_path = target_dir.join(rel_path);

        if entry.is_dir() {
            let _ = fs::create_dir_all(&out_path);
        } else {
            if let Some(parent) = out_path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            // 覆盖解压时，若 Windows 目标旧文件带 FILE_ATTRIBUTE_READONLY 只读属性先解除，避免 os error 5
            #[cfg(target_os = "windows")]
            if let Ok(meta) = fs::metadata(&out_path) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(&out_path, perms);
                }
            }
            let mut out_file = match File::create(&out_path) {
                Ok(f) => f,
                Err(e) => return InstallOutcome::Failed(format!("写入文件失败: {}", explain_io_error(&e))),
            };
            loop {
                if skip_flag.load(Ordering::SeqCst) || stop_flag.load(Ordering::SeqCst) {
                    return InstallOutcome::Skipped;
                }
                match entry.read(&mut copy_buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Err(e) = out_file.write_all(&copy_buf[..n]) {
                            return InstallOutcome::Failed(format!(
                                "解压写入失败: {}",
                                explain_io_error(&e)
                            ));
                        }
                    }
                    Err(e) => return InstallOutcome::Failed(format!("解压读取失败: {}", e)),
                }
            }
            if out_path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
            {
                exe_candidates.push(out_path);
            }
        }
    }

    // 优先读取桌面提取时写入的精准主入口标记 .panda-main.txt，读完顺手清理
    let marker_path = target_dir.join(PANDA_MAIN_MARKER);
    let main_exe = if let Ok(rel_exe) = fs::read_to_string(&marker_path) {
        let _ = fs::remove_file(&marker_path);
        let candidate = target_dir.join(rel_exe.trim());
        if candidate.is_file() {
            Some(candidate)
        } else {
            pick_best_exe(&target_dir, &item.name, &exe_candidates)
        }
    } else {
        pick_best_exe(&target_dir, &item.name, &exe_candidates)
    };

    if create_shortcut {
        if let Some(exe_path) = main_exe {
            if let Err(e) = create_desktop_shortcut(&item.name, &exe_path) {
                record_log(
                    tx,
                    log_path,
                    session_logs,
                    format!("创建桌面快捷方式失败（不影响使用）: {}", e),
                );
            } else {
                record_log(
                    tx,
                    log_path,
                    session_logs,
                    format!("已创建桌面快捷方式: {}.lnk", sanitize_filename(&item.name)),
                );
            }
        }
    }

    InstallOutcome::Success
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
            let name_match = stem == name_low || stem.contains(&name_low) || name_low.contains(&stem);
            let size = fs::metadata(p).map(|m| m.len()).unwrap_or(0);

            (
                !is_bad,
                name_match,
                std::cmp::Reverse(depth),
                size,
            )
        })
        .cloned()
}

fn create_desktop_shortcut(name: &str, target_exe: &Path) -> Result<(), String> {
    let clean_name = sanitize_filename(name);
    let safe_name = clean_name.replace('\'', "''");
    let safe_target = target_exe.display().to_string().replace('\'', "''");
    let work_dir = target_exe
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default()
        .replace('\'', "''");

    let script = format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $desk = [Environment]::GetFolderPath('Desktop'); \
         $lnk = $ws.CreateShortcut((Join-Path $desk '{}.lnk')); \
         $lnk.TargetPath = '{}'; \
         $lnk.WorkingDirectory = '{}'; \
         $lnk.Save()",
        safe_name, safe_target, work_dir
    );

    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script]);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let status = cmd
        .status()
        .map_err(|e| format!("调用 PowerShell 失败: {}", e))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("PowerShell 返回非零状态: {:?}", status.code()))
    }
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
    // EXE/MSI 安装包预估至少需要安装包体积 2 倍 + 64MB 缓冲；ZIP 在 install_zip 里再做精确校验
    let min_needed = if item.kind == InstallerKind::ZipPortable {
        item.size_bytes.saturating_add(32 * 1024 * 1024)
    } else {
        item.size_bytes
            .saturating_mul(2)
            .saturating_add(64 * 1024 * 1024)
    };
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
        2 => "用户取消安装或命令行参数无效 (退出码 2)".to_string(),
        5 => "权限不足或目标目录不可写 (退出码 5)".to_string(),
        112 => "目标磁盘空间不足 (退出码 112)".to_string(),
        1223 => "用户取消了 UAC 提权或安装操作 (退出码 1223)".to_string(),
        1602 => "用户主动取消了 MSI 安装 (退出码 1602)".to_string(),
        1603 => "MSI 安装严重错误 (退出码 1603)：常见原因包括磁盘空间不足、目标目录不可写或旧版本冲突".to_string(),
        1618 => "系统后台有其他安装程序正在运行 (退出码 1618)，请稍后重试".to_string(),
        1619 => "安装包无法打开或已损坏 (退出码 1619)".to_string(),
        1625 => "系统策略禁止安装此包 (退出码 1625)".to_string(),
        1638 => "本机已安装该软件的另一版本，请先卸载旧版 (退出码 1638)".to_string(),
        _ => format!("安装程序返回非零退出码 {}（可清空静默参数改为手动界面安装排查）", code),
    }
}

#[allow(clippy::too_many_arguments)]
fn write_troubleshooting_report(
    log_path: &Path,
    started_at: chrono::DateTime<Local>,
    install_dir: &str,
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
    let report_path = report_dir.join(format!("install-report-{}.txt", stamp));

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
        "开始时间: {}\r\n结束时间: {}\r\n系统版本: Windows Build {}\r\n目标目录: {}\r\n",
        started_at.format("%Y-%m-%d %H:%M:%S"),
        Local::now().format("%Y-%m-%d %H:%M:%S"),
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

fn record_log(
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    session_logs: &mut Vec<String>,
    msg: String,
) {
    let ts = Local::now().format("%H:%M:%S");
    let line = format!("[{}] {}", ts, msg);
    session_logs.push(line.clone());
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_path) {
        let _ = writeln!(f, "{}", line);
    }
    let _ = tx.send(WorkerEvent::Log(line));
}

#[cfg(test)]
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
}
