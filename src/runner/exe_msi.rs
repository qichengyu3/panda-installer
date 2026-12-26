use crate::model::{install_subdir_name, AppItem, InstallerKind};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
use super::CREATE_NO_WINDOW;
use super::{
    explain_exit_code, explain_io_error, is_target_skipped, log_shared, sanitize_ps_single_quoted,
    InstallOutcome, SharedState, WorkerEvent,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildKind {
    DirectExe,
    MsiExec,
    ElevatedRunAs,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn install_msi(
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
    let user_specified_dir = upper_args.contains("INSTALLDIR=")
        || upper_args.contains("INSTALLFOLDER=")
        || upper_args.contains("APPLICATIONFOLDER=")
        || upper_args.contains("APPDIR=")
        || upper_args.contains("INSTALLLOCATION=")
        || upper_args.contains("TARGETDIR=");

    let mut msi_dir_raw: Option<String> = None;
    if apply_install_dir && !install_dir.trim().is_empty() && !user_specified_dir {
        let target = PathBuf::from(install_dir.trim()).join(install_subdir_name(&item.name));
        if let Some(prop_name) = super::msi_probe::probe_msi_dir_property(&item.full_path) {
            log_shared(
                tx,
                log_path,
                shared,
                format!(
                    "[{}] MSI 属性探测命中 {}，将安装至 {}",
                    item.name,
                    prop_name,
                    target.display()
                ),
            );
            msi_dir_raw = Some(format!("{}=\"{}\"", prop_name, target.display()));
        } else {
            log_shared(
                tx,
                log_path,
                shared,
                format!(
                    "[{}] 未探测到受支持的 MSI 目录属性（或读取失败），安全回退为不传目录参数",
                    item.name
                ),
            );
        }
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
            "执行命令: msiexec /i \"{}\" {}（提示：Windows Installer 服务进程可能无法强制中断）",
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
        Ok(child) => wait_child(
            child,
            ChildKind::MsiExec,
            &item.kind,
            &item.name,
            &item.rel_path,
            my_skip_gen,
            skip_gen,
            skip_targets,
            stop_flag,
            tx,
            log_path,
            shared,
        ),
        Err(e) => InstallOutcome::failed_msg(format!("无法启动 msiexec: {}", explain_io_error(&e))),
    }
}

/// 统一计算 EXE 安装目录参数（使用去版本号的干净子目录名，供普通启动与 UAC 提权重试共用）
pub(super) fn compute_exe_dir_args(
    item: &AppItem,
    install_dir: &str,
    apply_install_dir: bool,
) -> (Option<String>, Option<String>) {
    if !apply_install_dir || install_dir.trim().is_empty() || item.silent_args.trim().is_empty() {
        return (None, None);
    }
    let upper_args = item.silent_args.to_ascii_uppercase();
    let target = PathBuf::from(install_dir.trim()).join(install_subdir_name(&item.name));
    match item.kind {
        InstallerKind::InnoSetup if !upper_args.contains("/DIR=") => {
            (Some(format!("/DIR=\"{}\"", target.display())), None)
        }
        InstallerKind::Nsis if !upper_args.contains("/D=") => {
            (None, Some(format!("/D={}", target.display())))
        }
        _ => (None, None),
    }
}

/// EXE 安装带分级自动重试：
/// 1) 退出码 5（拒绝访问）-> 非 Inno Setup 触发 UAC 提权重试；
/// 2) 退出码 1/2（安装脚本中止）-> 等待磁盘/杀软锁释放后，回退为安装器默认目录重试一次。
#[allow(clippy::too_many_arguments)]
pub(super) fn install_exe_with_retry(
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
    let InstallOutcome::Failed { code, .. } = first else {
        return first;
    };

    if code == Some(5) {
        if item.kind == InstallerKind::InnoSetup {
            return InstallOutcome::failed_code(5, explain_exit_code(&item.kind, 5));
        }
        log_shared(
            tx,
            log_path,
            shared,
            format!(
                "[{}] 权限不足，正在自动以管理员身份重试（注意：提权或 Windows Installer 服务进程可能无法强制中断）...",
                item.name
            ),
        );
        let (inno_dir_raw, nsis_dir_raw) = compute_exe_dir_args(item, install_dir, apply_install_dir);
        let args = build_elevated_arg_line(
            &item.silent_args,
            inno_dir_raw.as_deref(),
            nsis_dir_raw.as_deref(),
        );
        return spawn_elevated_exe(
            &item.full_path,
            &args,
            &item.kind,
            &item.name,
            &item.rel_path,
            my_skip_gen,
            skip_gen,
            skip_targets,
            stop_flag,
            tx,
            log_path,
            shared,
        );
    }

    let retryable_code = match item.kind {
        // Inno Setup 退出码 2 为用户取消，不无意义重试；1/4 可能是目录或临时锁问题
        InstallerKind::InnoSetup => matches!(code, Some(1) | Some(4)),
        _ => matches!(code, Some(1) | Some(2)),
    };
    if !retryable_code || item.silent_args.trim().is_empty() || !apply_install_dir {
        return first;
    }

    // 响应停止与单行/全局跳过的短步进等待（共 3 秒，100ms 粒度），避免重试冷却期间按钮无响应
    for _ in 0..30 {
        if stop_flag.load(Ordering::SeqCst) {
            return InstallOutcome::Stopped;
        }
        if skip_gen.load(Ordering::SeqCst) != my_skip_gen
            || is_target_skipped(&item.rel_path, skip_targets)
        {
            return InstallOutcome::Skipped;
        }
        thread::sleep(Duration::from_millis(100));
    }

    log_shared(
        tx,
        log_path,
        shared,
        format!(
            "[{}] 安装脚本中止，正在回退为安装器默认目录重试一次（不再传入自定义目录参数）...",
            item.name
        ),
    );
    install_exe(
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
    )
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
    let (inno_dir_raw, nsis_dir_raw) = compute_exe_dir_args(item, install_dir, apply_install_dir);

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
        Ok(child) => wait_child(
            child,
            ChildKind::DirectExe,
            &item.kind,
            &item.name,
            &item.rel_path,
            my_skip_gen,
            skip_gen,
            skip_targets,
            stop_flag,
            tx,
            log_path,
            shared,
        ),
        Err(e) if e.raw_os_error() == Some(740) => {
            log_shared(
                tx,
                log_path,
                shared,
                format!(
                    "[{}] 需要管理员权限，正在触发 UAC 提权安装（注意：提权或 Windows Installer 服务进程可能无法强制中断）...",
                    item.name
                ),
            );
            spawn_elevated_exe(
                &item.full_path,
                &full_args_display,
                &item.kind,
                &item.name,
                &item.rel_path,
                my_skip_gen,
                skip_gen,
                skip_targets,
                stop_flag,
                tx,
                log_path,
                shared,
            )
        }
        Err(e) => InstallOutcome::failed_msg(format!("无法启动安装程序: {}", explain_io_error(&e))),
    }
}

pub(super) fn build_elevated_arg_line(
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

#[allow(clippy::too_many_arguments)]
fn spawn_elevated_exe(
    exe_path: &Path,
    arg_line: &str,
    installer_kind: &InstallerKind,
    app_name: &str,
    rel_path: &str,
    my_skip_gen: u64,
    skip_gen: &Arc<AtomicU64>,
    skip_targets: &Arc<Mutex<HashSet<String>>>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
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
        Ok(child) => wait_child(
            child,
            ChildKind::ElevatedRunAs,
            installer_kind,
            app_name,
            rel_path,
            my_skip_gen,
            skip_gen,
            skip_targets,
            stop_flag,
            tx,
            log_path,
            shared,
        ),
        Err(e) => InstallOutcome::failed_msg(format!("提权启动失败: {}", e)),
    }
}

#[allow(clippy::too_many_arguments)]
fn wait_child(
    mut child: Child,
    child_kind: ChildKind,
    installer_kind: &InstallerKind,
    app_name: &str,
    rel_path: &str,
    my_skip_gen: u64,
    skip_gen: &Arc<AtomicU64>,
    skip_targets: &Arc<Mutex<HashSet<String>>>,
    stop_flag: &Arc<AtomicBool>,
    tx: &Sender<WorkerEvent>,
    log_path: &Path,
    shared: &Arc<Mutex<SharedState>>,
) -> InstallOutcome {
    // 尝试将同完整性级别直接子进程纳入 Win32 Job Object（KILL_ON_JOB_CLOSE）；
    // 若受宿主环境 Job 限制无法绑定，静默降级回退至 child.kill()
    let mut job = super::win_job::attach_child_to_job(&child);

    loop {
        if stop_flag.load(Ordering::SeqCst) {
            if let Some(j) = job.take() {
                j.terminate_and_close();
            }
            let _ = child.kill();
            let _ = child.wait();
            if matches!(child_kind, ChildKind::MsiExec | ChildKind::ElevatedRunAs) {
                log_shared(
                    tx,
                    log_path,
                    shared,
                    format!(
                        "[{}] 已停止等待（注意：提权或 Windows Installer 服务进程可能无法强制中断）",
                        app_name
                    ),
                );
            }
            return InstallOutcome::Stopped;
        }
        if skip_gen.load(Ordering::SeqCst) != my_skip_gen
            || is_target_skipped(rel_path, skip_targets)
        {
            if let Some(j) = job.take() {
                j.terminate_and_close();
            }
            let _ = child.kill();
            let _ = child.wait();
            if matches!(child_kind, ChildKind::MsiExec | ChildKind::ElevatedRunAs) {
                log_shared(
                    tx,
                    log_path,
                    shared,
                    format!(
                        "[{}] 已跳过等待（注意：提权或 Windows Installer 服务进程可能无法强制中断）",
                        app_name
                    ),
                );
            }
            return InstallOutcome::Skipped;
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                let code = status.code().unwrap_or(-1);
                if code == 0 {
                    return InstallOutcome::ok();
                } else if code == 3010 || code == 1641 {
                    return InstallOutcome::Success {
                        reboot_required: true,
                        warning: None,
                    };
                } else {
                    return InstallOutcome::failed_code(
                        code,
                        explain_exit_code(installer_kind, code),
                    );
                }
            }
            Ok(None) => thread::sleep(Duration::from_millis(120)),
            Err(e) => return InstallOutcome::failed_msg(format!("等待进程异常: {}", e)),
        }
    }
}

/// 简单命令行参数分割（支持双引号包裹含空格的参数）
pub(super) fn split_args(input: &str) -> Vec<String> {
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
