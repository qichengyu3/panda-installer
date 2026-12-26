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
    Finished { success: usize, failed: usize, skipped: usize },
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

        let log_path = log_file_path;
        send_log(&tx, &log_path, format!("开始批量安装，共 {} 个任务", items.len()));

        for item in items {
            if stop_flag.load(Ordering::SeqCst) {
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
            send_log(
                &tx,
                &log_path,
                format!("正在安装 [{}] ({})...", item.name, item.kind.label()),
            );

            let result = match item.kind {
                InstallerKind::ZipPortable => install_zip(
                    &item,
                    &install_dir,
                    create_shortcut_for_zip,
                    &skip_flag,
                    &stop_flag,
                    &tx,
                    &log_path,
                ),
                InstallerKind::Msi => install_msi(
                    &item,
                    &install_dir,
                    apply_install_dir,
                    &skip_flag,
                    &stop_flag,
                    &tx,
                    &log_path,
                ),
                _ => install_exe(
                    &item,
                    &install_dir,
                    apply_install_dir,
                    &skip_flag,
                    &stop_flag,
                    &tx,
                    &log_path,
                ),
            };

            match result {
                InstallOutcome::Success => {
                    success += 1;
                    send_log(&tx, &log_path, format!("[{}] 安装成功", item.name));
                    let _ = tx.send(WorkerEvent::ItemStatus {
                        rel_path: item.rel_path,
                        status: InstallStatus::Success,
                    });
                }
                InstallOutcome::Skipped => {
                    skipped += 1;
                    send_log(&tx, &log_path, format!("[{}] 已手动跳过", item.name));
                    let _ = tx.send(WorkerEvent::ItemStatus {
                        rel_path: item.rel_path,
                        status: InstallStatus::Skipped,
                    });
                }
                InstallOutcome::Failed(msg) => {
                    failed += 1;
                    send_log(&tx, &log_path, format!("[{}] 安装失败: {}", item.name, msg));
                    let _ = tx.send(WorkerEvent::ItemStatus {
                        rel_path: item.rel_path,
                        status: InstallStatus::Failed(msg),
                    });
                }
            }
        }

        send_log(
            &tx,
            &log_path,
            format!(
                "全部任务结束：成功 {}，失败 {}，跳过 {}",
                success, failed, skipped
            ),
        );
        let _ = tx.send(WorkerEvent::Finished {
            success,
            failed,
            skipped,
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

fn install_msi(
    item: &AppItem,
    install_dir: &str,
    apply_install_dir: bool,
    skip_flag: &Arc<AtomicBool>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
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

    send_log(
        tx,
        log_path,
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
        Err(e) => InstallOutcome::Failed(format!("无法启动 msiexec: {}", e)),
    }
}

fn install_exe(
    item: &AppItem,
    install_dir: &str,
    apply_install_dir: bool,
    skip_flag: &Arc<AtomicBool>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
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

    send_log(
        tx,
        log_path,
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
            send_log(
                tx,
                log_path,
                format!("[{}] 需要管理员权限，正在触发 UAC 提权安装...", item.name),
            );
            spawn_elevated_exe(
                &item.full_path,
                &full_args_display,
                skip_flag,
                stop_flag,
            )
        }
        Err(e) => InstallOutcome::Failed(format!("无法启动安装程序: {}", e)),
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
                    return InstallOutcome::Failed(format!("退出码 {}", code));
                }
            }
            Ok(None) => thread::sleep(Duration::from_millis(150)),
            Err(e) => return InstallOutcome::Failed(format!("等待进程异常: {}", e)),
        }
    }
}

fn install_zip(
    item: &AppItem,
    portable_dir: &str,
    create_shortcut: bool,
    skip_flag: &Arc<AtomicBool>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
) -> InstallOutcome {
    let safe_folder = sanitize_filename(&item.name);
    let target_dir = PathBuf::from(portable_dir).join(&safe_folder);
    if let Err(e) = fs::create_dir_all(&target_dir) {
        return InstallOutcome::Failed(format!("无法创建解压目录 {}: {}", target_dir.display(), e));
    }

    send_log(
        tx,
        log_path,
        format!("正在解压到: {}", target_dir.display()),
    );

    let file = match File::open(&item.full_path) {
        Ok(f) => f,
        Err(e) => return InstallOutcome::Failed(format!("打开压缩包失败: {}", e)),
    };

    let mut archive = match zip::ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => return InstallOutcome::Failed(format!("解析 ZIP 失败: {}", e)),
    };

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
                Err(e) => return InstallOutcome::Failed(format!("写入文件失败: {}", e)),
            };
            loop {
                if skip_flag.load(Ordering::SeqCst) || stop_flag.load(Ordering::SeqCst) {
                    return InstallOutcome::Skipped;
                }
                match entry.read(&mut copy_buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Err(e) = out_file.write_all(&copy_buf[..n]) {
                            return InstallOutcome::Failed(format!("解压文件失败: {}", e));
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
                send_log(
                    tx,
                    log_path,
                    format!("创建桌面快捷方式失败（不影响使用）: {}", e),
                );
            } else {
                send_log(tx, log_path, format!("已创建桌面快捷方式: {}.lnk", item.name));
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

fn send_log(tx: &Sender<WorkerEvent>, log_path: &Path, msg: String) {
    let ts = Local::now().format("%H:%M:%S");
    let line = format!("[{}] {}", ts, msg);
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
