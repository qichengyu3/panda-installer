use crate::desktop::PANDA_MAIN_MARKER;
use crate::model::{install_subdir_name, AppItem, InstallerKind};
use chrono::Local;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use super::{
    explain_io_error, is_target_skipped, log_shared, DirLockTable, InstallOutcome, SharedState,
    WorkerEvent,
};

/// 单个 ZIP 解压安全上限（16 GiB），防范恶意伪造头部的 ZIP 炸弹耗尽磁盘
const MAX_ZIP_EXTRACT_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// 单个条目相对声明大小允许的最大偏差（128 MiB），防范 header 伪报 0 字节
const MAX_ENTRY_OVERRUN_BYTES: u64 = 128 * 1024 * 1024;
/// 同盘套壳 ZIP 暂存根目录名（位于目标安装目录内部，避免爆 C 盘 %TEMP%）
pub(super) const PANDA_STAGE_DIR_NAME: &str = ".panda-stage";

static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// 创建套壳 ZIP 解压暂存目录：
/// 优先建在目标安装目录内部的 `.panda-stage/<pid>-<seq>`（与安装目标同盘，避免爆 C 盘 `%TEMP%`）；
/// 仅当目标目录为空或不可写时，才安全回退到 `%TEMP%\panda-installer-stage\<pid>-<seq>`。
pub(super) fn create_stage_dir(install_dir: &str) -> Result<PathBuf, String> {
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let leaf = format!("{}-{}", std::process::id(), seq);
    let trimmed = install_dir.trim();
    if !trimmed.is_empty() {
        let preferred_root = PathBuf::from(trimmed).join(PANDA_STAGE_DIR_NAME);
        let preferred = preferred_root.join(&leaf);
        if fs::create_dir_all(&preferred).is_ok() {
            return Ok(preferred);
        }
    }
    let fallback = std::env::temp_dir()
        .join("panda-installer-stage")
        .join(&leaf);
    fs::create_dir_all(&fallback).map_err(|e| {
        format!(
            "无法创建套壳包暂存目录 {}: {}",
            fallback.display(),
            explain_io_error(&e)
        )
    })?;
    Ok(fallback)
}

/// 清理单个套壳暂存目录（带杀软/子进程刚退出瞬间短锁重试），并在父级 `.panda-stage` / `panda-installer-stage` 为空时顺手删除
pub(super) fn cleanup_stage_dir(stage_dir: &Path) {
    for attempt in 0..5 {
        if !stage_dir.exists() {
            break;
        }
        if fs::remove_dir_all(stage_dir).is_ok() || !stage_dir.exists() {
            break;
        }
        if attempt < 4 {
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
    }
    if let Some(parent) = stage_dir.parent() {
        let is_stage_root = parent
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| {
                n.eq_ignore_ascii_case(PANDA_STAGE_DIR_NAME)
                    || n.eq_ignore_ascii_case("panda-installer-stage")
            });
        if is_stage_root {
            // fs::remove_dir 仅在目录为空时成功，并发安全且绝不误删其它任务的暂存目录
            let _ = fs::remove_dir(parent);
        }
    }
}

/// 显式使用 Windows CP936 (GBK) 解码字节串（不使用受系统区域影响的 CP_ACP）
#[cfg(target_os = "windows")]
fn decode_cp936(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > i32::MAX as usize {
        return None;
    }
    const CP_GBK: u32 = 936;
    const MB_ERR_INVALID_CHARS: u32 = 0x0000_0008;
    #[link(name = "kernel32")]
    extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            dw_flags: u32,
            lp_multi_byte_str: *const u8,
            cb_multi_byte: i32,
            lp_wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }
    let len = bytes.len() as i32;
    let needed = unsafe {
        MultiByteToWideChar(
            CP_GBK,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            std::ptr::null_mut(),
            0,
        )
    };
    if needed <= 0 {
        return None;
    }
    let mut wide = vec![0u16; needed as usize];
    let written = unsafe {
        MultiByteToWideChar(
            CP_GBK,
            MB_ERR_INVALID_CHARS,
            bytes.as_ptr(),
            len,
            wide.as_mut_ptr(),
            needed,
        )
    };
    if written <= 0 {
        return None;
    }
    wide.truncate(written as usize);
    String::from_utf16(&wide).ok()
}

#[cfg(not(target_os = "windows"))]
fn decode_cp936(_bytes: &[u8]) -> Option<String> {
    None
}

/// 解码并严格校验 ZIP 条目相对路径（预检与解压循环共用）：
/// 1) UTF-8 合法时直接解析；否则若非显式 UTF-8 标志则按严格 CP936 (GBK) 解码；
/// 2) 严格拦截 NUL、绝对路径、UNC 前缀、Windows 盘符前缀（如 `C:`）及 `..` 穿越段，并统一规范 `/` 与 `\`。
pub(super) fn decode_zip_entry_path(name_raw: &[u8], is_utf8: bool) -> Option<PathBuf> {
    if name_raw.is_empty() || name_raw.contains(&0) {
        return None;
    }
    let decoded = if let Ok(s) = std::str::from_utf8(name_raw) {
        s.to_string()
    } else if !is_utf8 {
        decode_cp936(name_raw)?
    } else {
        return None;
    };

    if decoded.is_empty() || decoded.contains('\0') {
        return None;
    }
    // 拦截绝对路径、UNC 路径（\\server\share 或 //server/share）
    if decoded.starts_with('/') || decoded.starts_with('\\') {
        return None;
    }
    // 拦截 Windows 盘符前缀（如 C:\foo 或 C:foo）
    let mut chars = decoded.chars();
    if let (Some(first), Some(':')) = (chars.next(), chars.next()) {
        if first.is_ascii_alphabetic() {
            return None;
        }
    }

    let mut clean = PathBuf::new();
    for seg in decoded.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains(':') || seg.contains('\0') {
            return None;
        }
        clean.push(seg);
    }

    if clean.as_os_str().is_empty() || clean.is_absolute() {
        return None;
    }
    if clean
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(clean)
}

/// 商用级防覆盖准备：若目标目录已存在且非空，先原子重命名为 `.bak_时间戳` 备份目录；
/// 若目录正被进程占用无法重命名，则直接拒绝覆盖以保护用户原有数据。
pub(super) fn prepare_safe_zip_target(target_dir: &Path) -> Result<Option<PathBuf>, String> {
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
pub(super) fn rollback_zip_target(target_dir: &Path, backup_dir: Option<&Path>) {
    let _ = fs::remove_dir_all(target_dir);
    if let Some(bak) = backup_dir {
        if bak.exists() {
            let _ = fs::rename(bak, target_dir);
        }
    }
}

/// 解压前先通过 ZIP 目录头快速预判是否为套壳安装程序（无 .panda-main.txt，且仅含 1 个 MSI 或 1 个安装器命名的 EXE），
/// 命中时直接解压至独立临时目录，全程不触碰/不重命名用户已有的 target_dir
pub(super) fn archive_looks_like_wrapped_installer<R: Read + std::io::Seek>(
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
        let Some(rel) = decode_zip_entry_path(entry.name_raw(), false) else {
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
pub(super) fn install_zip(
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
    let safe_folder = install_subdir_name(&item.name);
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
            return InstallOutcome::failed_msg(format!("打开压缩包失败: {}", explain_io_error(&e)));
        }
    };

    let mut archive = match zip::ZipArchive::new(file) {
        Ok(a) => a,
        Err(e) => {
            return InstallOutcome::failed_msg(format!("ZIP 文件损坏或格式不支持: {}", e));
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
        return InstallOutcome::failed_msg(format!(
            "安全拦截：ZIP 声明解压体积达 {}，超过单包安全上限 16 GB",
            crate::model::format_bytes_human(unpacked_total)
        ));
    }

    let pre_detected_wrapped = archive_looks_like_wrapped_installer(&mut archive);
    let (extract_dir, backup_dir, pre_stage_dir) = if pre_detected_wrapped {
        let stage = match create_stage_dir(portable_dir) {
            Ok(p) => p,
            Err(msg) => return InstallOutcome::failed_msg(msg),
        };
        (stage.clone(), None, Some(stage))
    } else {
        let backup = match prepare_safe_zip_target(&final_target_dir) {
            Ok(b) => b,
            Err(msg) => return InstallOutcome::failed_msg(msg),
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
            cleanup_stage_dir(dir);
        } else {
            rollback_zip_target(dir, backup_dir.as_deref());
        }
    };

    #[cfg(target_os = "windows")]
    if let Some((avail, _)) = crate::model::win_pos::disk_space_for_path(&extract_dir) {
        let needed = unpacked_total.saturating_add(32 * 1024 * 1024);
        if avail < needed {
            cleanup_on_abort(&extract_dir);
            return InstallOutcome::failed_msg(format!(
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
                return InstallOutcome::failed_msg(format!("读取压缩项失败: {}", e));
            }
        };

        // 安全跳过 ZIP 内部符号链接，杜绝软链逃逸写任意文件
        if entry.is_symlink() {
            continue;
        }

        let Some(rel_path) = decode_zip_entry_path(entry.name_raw(), false) else {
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
                    return InstallOutcome::failed_msg(format!(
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
                        InstallOutcome::failed_msg(format!("刷盘写入失败: {}", explain_io_error(&e)))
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
        // 极少数情况预判为套壳但实际内部不是安装程序：安全清理暂存目录
        cleanup_stage_dir(&stage_dir);
        return InstallOutcome::failed_msg("ZIP 归档结构异常，无法识别可执行安装入口");
    }

    // 优先读取桌面提取时写入的精准主入口标记 .panda-main.txt，读完顺手清理
    let marker_path = extract_dir.join(PANDA_MAIN_MARKER);
    let has_panda_marker = marker_path.is_file();

    // 二次兜底识别普通命名但 PE 字节命中安装引擎的「ZIP 套壳安装包」
    if !has_panda_marker {
        if let Some((inst_path, inst_kind)) =
            detect_wrapped_installer(&exe_candidates, &msi_candidates)
        {
            let (staged_path, stage_dir) = stage_wrapped_installer(&inst_path, portable_dir);
            if stage_dir.is_some() {
                cleanup_on_abort(&extract_dir);
                return InstallOutcome::DeferredInstaller {
                    installer_path: staged_path,
                    stage_dir,
                    detected_kind: inst_kind,
                };
            } else {
                cleanup_on_abort(&extract_dir);
                return InstallOutcome::failed_msg(
                    "识别为 ZIP 套壳安装包，但转移至临时目录失败（已自动回滚原目录）",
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

    InstallOutcome::ok()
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
                    return Err(InstallOutcome::failed_msg(
                        "安全拦截：检测到异常压缩比或超出安全解压上限（疑似损坏包/ZIP 炸弹）",
                    ));
                }
                if let Some(chunk) = buf.get(..n) {
                    if let Err(e) = writer.write_all(chunk) {
                        return Err(InstallOutcome::failed_msg(format!(
                            "解压写入失败: {}",
                            explain_io_error(&e)
                        )));
                    }
                }
            }
            Err(e) => return Err(InstallOutcome::failed_msg(format!("解压读取失败: {}", e))),
        }
    }
}

/// 严格校验 .panda-main.txt 入口标记，防止恶意 ZIP 借绝对路径或 `..` 路径穿越指向任意系统程序
pub(super) fn resolve_safe_marker_exe(target_dir: &Path, raw_rel: &str) -> Option<PathBuf> {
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
        || rel.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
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

/// 将从 ZIP 识别出的套壳安装程序转移到同盘暂存目录运行，避免覆盖自身目录、残留 Setup.exe 或爆 C 盘
fn stage_wrapped_installer(extracted_path: &Path, portable_dir: &str) -> (PathBuf, Option<PathBuf>) {
    let Ok(stage_dir) = create_stage_dir(portable_dir) else {
        return (extracted_path.to_path_buf(), None);
    };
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
    cleanup_stage_dir(&stage_dir);
    (extracted_path.to_path_buf(), None)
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

pub(super) fn looks_like_installer_name(stem: &str) -> bool {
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
