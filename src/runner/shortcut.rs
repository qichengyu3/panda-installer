use crate::desktop::sanitize_filename;
use std::path::PathBuf;
use std::process::Command;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
use super::CREATE_NO_WINDOW;

/// 清洗 PowerShell 单引号字符串并剔除换行/空字节控制字符
pub(super) fn sanitize_ps_single_quoted(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !matches!(c, '\r' | '\n' | '\0'))
        .collect::<String>()
        .replace('\'', "''")
}

/// 分批（每批 20 个）调用 PowerShell COM 批量创建 ZIP 桌面快捷方式，避开 CreateProcessW 32,767 字符命令行上限
pub(super) fn create_desktop_shortcuts_batch(entries: &[(String, PathBuf)]) -> Result<usize, String> {
    if entries.is_empty() {
        return Ok(0);
    }
    let ps_exe = crate::model::win_system_exe(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut total_ok = 0usize;
    for chunk in entries.chunks(20) {
        let mut script = String::from(
            "$ws = New-Object -ComObject WScript.Shell; \
             $desk = [Environment]::GetFolderPath('Desktop'); \
             $ok = 0;\n",
        );
        for (name, target_exe) in chunk {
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
        let mut cmd = Command::new(&ps_exe);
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
            .unwrap_or(chunk.len());
        total_ok += ok_cnt;
    }
    Ok(total_ok)
}
