use chrono::Local;
use std::fs;
use std::path::{Path, PathBuf};

use super::TaskRecord;

pub(super) fn explain_io_error(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(112) => "目标磁盘空间不足 (错误 112)，请清理磁盘或更换安装盘符".to_string(),
        Some(5) => "拒绝访问 (错误 5)：目录只读、权限不足或被安全软件拦截".to_string(),
        Some(3) => "系统找不到指定路径 (错误 3)：目标盘符可能不存在".to_string(),
        Some(32) => "文件正在被其他程序占用 (错误 32)，请先关闭正在运行的该软件".to_string(),
        Some(206) => "文件路径过长 (错误 206)，请将安装目录改短（如 D:\\Apps）".to_string(),
        _ => e.to_string(),
    }
}

pub(super) fn explain_exit_code(code: i32) -> String {
    match code {
        1 => "安装程序异常退出 (退出码 1)，可能是静默参数不兼容或目标路径不可写".to_string(),
        2 => "安装程序脚本中止 (退出码 2)：NSIS 类安装器常见原因为目标盘空间吃紧、文件写入被占用/拦截、同名软件正在运行，或目录名不被安装脚本接受".to_string(),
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
pub(super) fn write_troubleshooting_report(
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
    reboot_items: &[String],
    warning_details: &[(String, String)],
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
        "开始时间: {}\r\n结束时间: {}\r\n总耗时: {:.1} 秒\r\n调度模式: 两阶段（阶段 1 ZIP {} 线程并发解压 -> 阶段 2 EXE/MSI 串行安装）\r\n系统版本: Windows Build {}\r\n目标目录: {}\r\n",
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
        "任务统计: 共 {} 项 | 成功 {}（其中需重启 {}，核验提醒 {}） | 失败 {} | 跳过 {}\r\n\r\n",
        records.len(),
        success,
        reboot_items.len(),
        warning_details.len(),
        failed,
        skipped
    ));

    if !reboot_items.is_empty() {
        out.push_str("------------------------ 需要重启后生效的项目 ------------------------\r\n");
        for (i, name) in reboot_items.iter().enumerate() {
            out.push_str(&format!("{}. {}\r\n", i + 1, name));
        }
        out.push_str("\r\n");
    }

    if !warning_details.is_empty() {
        out.push_str("-------------------- 安装后核验提醒（未判定失败） --------------------\r\n");
        for (i, (name, warn)) in warning_details.iter().enumerate() {
            out.push_str(&format!("{}. [{}] {}\r\n", i + 1, name, warn));
        }
        out.push_str("\r\n");
    }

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
