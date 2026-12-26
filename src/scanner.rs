use crate::model::{
    append_version_to_stem, compute_install_relation, extract_version_from_name,
    normalize_version_str, AppItem, InstallStatus, InstallerKind, SavedAppEntry, SavedConfig,
};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// 解析默认安装包目录：
/// - 独立打包运行（非 target/debug、target/release）时，始终锁定 exe 同级的 packages/（避免 UAC 提权后 CWD 落到 System32）
/// - 开发态 cargo run 时，优先取工作目录的 packages/
pub fn resolve_default_packages_dir() -> PathBuf {
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            let candidate = exe_dir.join("packages");
            if candidate.exists() {
                return candidate;
            }
            let dir_low = exe_dir.display().to_string().to_lowercase();
            let in_cargo_target =
                dir_low.ends_with(r"\target\debug") || dir_low.ends_with(r"\target\release");
            if !in_cargo_target {
                let _ = fs::create_dir_all(&candidate);
                return candidate;
            }
        }
    }
    let cwd_candidate = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("packages");
    if !cwd_candidate.exists() {
        let _ = fs::create_dir_all(&cwd_candidate);
    }
    cwd_candidate
}

/// 配置文件路径（位于 packages 同级目录的 apps.toml）
pub fn config_path_for_packages_dir(packages_dir: &Path) -> PathBuf {
    packages_dir
        .parent()
        .unwrap_or(packages_dir)
        .join("apps.toml")
}

pub fn load_saved_config(config_path: &Path) -> SavedConfig {
    match fs::read_to_string(config_path) {
        Ok(content) => toml::from_str(&content).unwrap_or_default(),
        Err(_) => SavedConfig::default(),
    }
}

pub fn save_config(
    config_path: &Path,
    install_dir: &str,
    apply_install_dir: bool,
    create_shortcut: bool,
    zip_concurrency: usize,
    items: &[AppItem],
) -> Result<(), String> {
    let cfg = SavedConfig {
        install_dir: install_dir.to_string(),
        apply_install_dir,
        create_desktop_shortcut_for_zip: create_shortcut,
        zip_concurrency: zip_concurrency.clamp(1, 4),
        apps: items
            .iter()
            .map(|it| SavedAppEntry {
                rel_path: it.rel_path.clone(),
                name: it.name.clone(),
                silent_args: it.silent_args.clone(),
                selected: it.selected,
            })
            .collect(),
    };
    let text = toml::to_string_pretty(&cfg).map_err(|e| format!("序列化配置失败: {}", e))?;
    crate::model::atomic_write_text(config_path, &text)?;
    Ok(())
}

#[derive(Debug, Clone)]
pub enum PackageScanEvent {
    Progress { frac: f32, detail: String },
    Finished(Vec<AppItem>),
}

/// 扫描指定文件夹下的 .exe / .msi / .zip 文件（支持一层子文件夹作为分类，测试便捷封装）
#[cfg(test)]
pub fn scan_packages_dir(packages_dir: &Path, saved: &SavedConfig, install_dir: &str) -> Vec<AppItem> {
    scan_packages_dir_with_progress(packages_dir, saved, install_dir, |_, _| {})
}

/// 带真实阶段进度上报的软件包扫描（供手动「重新扫描」弹窗加载展示）
pub fn scan_packages_dir_with_progress<F>(
    packages_dir: &Path,
    saved: &SavedConfig,
    install_dir: &str,
    mut on_progress: F,
) -> Vec<AppItem>
where
    F: FnMut(f32, String),
{
    on_progress(0.08, "正在读取本机注册表与已安装软件索引...".to_string());
    let mut saved_map: HashMap<String, &SavedAppEntry> = HashMap::new();
    for entry in &saved.apps {
        saved_map.insert(entry.rel_path.clone(), entry);
    }

    let installed_index = collect_installed_index(install_dir);

    on_progress(0.42, "正在扫描软件包目录与识别安装引擎...".to_string());
    let ctx = ScanContext {
        root: packages_dir,
        saved_map: &saved_map,
        install_dir,
        installed_index: &installed_index,
    };
    let mut items = Vec::new();
    collect_dir(&ctx, packages_dir, "默认", &mut items, 0);

    on_progress(
        0.72,
        format!("已发现 {} 个文件，正在读取版本元数据...", items.len()),
    );
    // 为文件名里尚未带版本号的软件包补充检测 PE 版本元数据（一次性批量查询，毫秒级）
    enrich_package_versions(&mut items, install_dir);

    on_progress(0.88, "正在比对本机版本与安装状态...".to_string());
    // 结合补全后的安装包版本号与本机版本号，统一计算四态安装关系
    for item in &mut items {
        item.install_relation = compute_install_relation(
            item.installed_locally,
            item.version.as_deref(),
            item.installed_version.as_deref(),
        );
    }

    // 同名软件自动去重：按规范软件名合并重复包（如多版本/副本 (1)/exe+zip），仅保留最后修改（最新添加）的那 1 个
    let items = deduplicate_scanned_items(items);

    // 按分类 + 名称排序
    let mut items = items;
    items.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    on_progress(1.0, "扫描完成，正在汇总结果...".to_string());
    items
}

/// 同名软件去重：同一个软件存在多个包时，优先保留 `.exe` / `.msi` 原安装包（优于 `.zip`）；
/// 同级别再优先保留最后修改/添加时间最新的那一个，若时间相同优先版本号更新者。绝不删除用户硬盘文件。
fn deduplicate_scanned_items(items: Vec<AppItem>) -> Vec<AppItem> {
    let mut best_by_key: HashMap<String, (bool, std::time::SystemTime, AppItem)> = HashMap::new();
    for item in items {
        let key = crate::model::canonical_dedup_key(&item.name);
        let is_exe_or_msi = item.kind != InstallerKind::ZipPortable;
        let mtime = fs::metadata(&item.full_path)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        match best_by_key.get(&key) {
            None => {
                best_by_key.insert(key, (is_exe_or_msi, mtime, item));
            }
            Some((prev_exe_or_msi, prev_mtime, prev_item)) => {
                let replace = if is_exe_or_msi != *prev_exe_or_msi {
                    is_exe_or_msi
                } else {
                    match mtime.cmp(prev_mtime) {
                        std::cmp::Ordering::Greater => true,
                        std::cmp::Ordering::Less => false,
                        std::cmp::Ordering::Equal => match (&item.version, &prev_item.version) {
                            (Some(v_new), Some(v_old)) => {
                                crate::model::compare_version_str(v_new, v_old)
                                    == std::cmp::Ordering::Greater
                            }
                            (Some(_), None) => true,
                            _ => false,
                        },
                    }
                };
                if replace {
                    best_by_key.insert(key, (is_exe_or_msi, mtime, item));
                }
            }
        }
    }
    best_by_key.into_values().map(|(_, _, it)| it).collect()
}

/// 一键为 packages/ 中尚无版本号的文件名补全 -v<版本号>，返回 (成功数, [(旧rel_path, 新rel_path)], 日志)
pub fn rename_packages_with_versions(
    items: &[AppItem],
) -> (usize, Vec<(String, String)>, Vec<String>) {
    let mut renamed = 0usize;
    let mut renamed_pairs = Vec::new();
    let mut logs = Vec::new();

    for item in items {
        if !item.filename_missing_version() {
            continue;
        }
        let Some(ref ver) = item.version else {
            continue;
        };
        let Some(parent) = item.full_path.parent() else {
            continue;
        };
        let Some(stem) = item.full_path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let ext = item
            .full_path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default();

        let new_stem = append_version_to_stem(stem, Some(ver));
        if new_stem == stem {
            continue;
        }
        let new_name = if ext.is_empty() {
            new_stem
        } else {
            format!("{}.{}", new_stem, ext)
        };
        let new_path = parent.join(&new_name);
        if new_path.exists() {
            logs.push(format!("跳过重命名（目标已存在）: {}", new_name));
            continue;
        }
        match fs::rename(&item.full_path, &new_path) {
            Ok(()) => {
                renamed += 1;
                let new_rel = match item.rel_path.rsplit_once('/') {
                    Some((prefix, _)) => format!("{}/{}", prefix, new_name),
                    None => new_name.clone(),
                };
                renamed_pairs.push((item.rel_path.clone(), new_rel));
                logs.push(format!(
                    "已补全版本文件名: {} -> {}",
                    item.full_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy(),
                    new_name
                ));
            }
            Err(e) => {
                logs.push(format!("重命名 {} 失败: {}", item.name, e));
            }
        }
    }

    (renamed, renamed_pairs, logs)
}

/// 批量读取多个 Windows EXE 文件的 PE ProductVersion / FileVersion（原生 Win32 version.dll，<1ms）
pub fn query_exe_versions_batch(paths: &[PathBuf]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    #[cfg(target_os = "windows")]
    for p in paths {
        if let Some(ver) = win32_native::get_file_version(p) {
            map.insert(p.display().to_string().to_lowercase(), ver);
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = paths;
    map
}

fn enrich_package_versions(items: &mut [AppItem], _install_dir: &str) {
    let mut query_paths: Vec<PathBuf> = Vec::new();
    // item_idx -> probe_exe_path
    let mut probe_map: Vec<(usize, PathBuf)> = Vec::new();

    for (idx, item) in items.iter().enumerate() {
        if item.version.is_some() {
            continue;
        }
        // 严禁把本机已安装目录里的旧 EXE 版本冒充为 ZIP 安装包版本（否则新版无版本号 ZIP 恒判 SameVersion）
        if !matches!(item.kind, InstallerKind::ZipPortable | InstallerKind::Msi) {
            query_paths.push(item.full_path.clone());
            probe_map.push((idx, item.full_path.clone()));
        }
    }

    if query_paths.is_empty() {
        return;
    }

    let versions = query_exe_versions_batch(&query_paths);
    for (idx, probe_path) in probe_map {
        if let Some(ver) = versions.get(&probe_path.display().to_string().to_lowercase()) {
            if let Some(slot) = items.get_mut(idx) {
                slot.version = Some(ver.clone());
            }
        }
    }
}

fn find_shallow_exe(dir: &Path) -> Option<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return None;
    };
    let mut fallback = None;
    let mut subdirs = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension()
                .and_then(|s| s.to_str())
                .map(|e| e.eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
        {
            let low = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_lowercase();
            if !low.contains("unins") && !low.contains("update") && !low.contains("crash") {
                return Some(p);
            }
            if fallback.is_none() {
                fallback = Some(p);
            }
        } else if p.is_dir() && subdirs.len() < 16 {
            subdirs.push(p);
        }
    }
    if fallback.is_some() {
        return fallback;
    }
    // 兼容一层子目录内含主程序（如 bin/app.exe），但不递归整棵目录树
    for sub in subdirs {
        let Ok(sub_rd) = fs::read_dir(&sub) else {
            continue;
        };
        for entry in sub_rd.flatten() {
            let p = entry.path();
            if p.is_file()
                && p.extension()
                    .and_then(|s| s.to_str())
                    .map(|e| e.eq_ignore_ascii_case("exe"))
                    .unwrap_or(false)
            {
                let low = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_lowercase();
                if !low.contains("unins") && !low.contains("update") && !low.contains("crash") {
                    return Some(p);
                }
                if fallback.is_none() {
                    fallback = Some(p);
                }
            }
        }
    }
    fallback
}

struct ScanContext<'a> {
    root: &'a Path,
    saved_map: &'a HashMap<String, &'a SavedAppEntry>,
    install_dir: &'a str,
    installed_index: &'a InstalledIndex,
}

fn collect_dir(
    ctx: &ScanContext<'_>,
    current: &Path,
    category: &str,
    out: &mut Vec<AppItem>,
    depth: usize,
) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            // 安全跳过符号链接目录，防止循环软链导致异常递归
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                continue;
            }
            // 最多递归 2 层，第一层子文件夹名作为分类名
            if depth < 2 {
                let sub_cat = if depth == 0 {
                    path.file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("默认")
                        .to_string()
                } else {
                    category.to_string()
                };
                collect_dir(ctx, &path, &sub_cat, out, depth + 1);
            }
            continue;
        }

        let Some(ext) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };
        let ext_lower = ext.to_ascii_lowercase();
        if !matches!(ext_lower.as_str(), "exe" | "msi" | "zip") {
            continue;
        }

        let rel_path = path
            .strip_prefix(ctx.root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");

        let size_bytes = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let kind = detect_installer_kind(&path, &ext_lower);

        let default_name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("未知软件")
            .to_string();

        let (name, silent_args, saved_selected) = if let Some(saved) = ctx.saved_map.get(&rel_path)
        {
            (
                saved.name.clone(),
                saved.silent_args.clone(),
                Some(saved.selected),
            )
        } else {
            (default_name, kind.default_silent_args().to_string(), None)
        };

        let pe_meta = if ext_lower == "exe" {
            #[cfg(target_os = "windows")]
            {
                win32_native::get_pe_metadata(&path)
            }
            #[cfg(not(target_os = "windows"))]
            {
                PeMetadata::default()
            }
        } else {
            PeMetadata::default()
        };

        let detect = detect_local_installation(&name, &pe_meta, ctx.install_dir, ctx.installed_index);
        let installed_locally = detect.installed;
        // 新扫描到的软件：如果本机已经装过，默认取消勾选防止重复装
        let selected = saved_selected.unwrap_or(!installed_locally);

        let version = extract_version_from_name(&name)
            .or_else(|| extract_version_from_name(&rel_path))
            .or(pe_meta.version);

        let install_relation = compute_install_relation(
            installed_locally,
            version.as_deref(),
            detect.version.as_deref(),
        );

        out.push(AppItem {
            rel_path,
            full_path: path,
            name,
            version,
            category: category.to_string(),
            kind,
            size_bytes,
            silent_args,
            installed_locally,
            installed_version: detect.version,
            installed_source: detect.source,
            install_relation,
            selected,
            status: InstallStatus::Pending,
        });
    }
}

#[derive(Debug, Default, Clone)]
struct PeMetadata {
    version: Option<String>,
    product_name: Option<String>,
    original_filename: Option<String>,
    file_description: Option<String>,
}

#[derive(Debug, Clone)]
struct InstalledRecord {
    display_name: String,
    display_name_lower: String,
    display_version: Option<String>,
    install_location_lower: Option<String>,
    source_kind: &'static str,
}

#[derive(Debug, Default)]
struct InstalledIndex {
    records: Vec<InstalledRecord>,
    app_paths: HashSet<String>,
}

struct LocalDetectResult {
    installed: bool,
    version: Option<String>,
    source: Option<String>,
}

/// 系统级收集本机已安装软件多维索引：
/// 1) Windows 卸载注册表 (DisplayName + DisplayVersion + InstallLocation)
/// 2) Windows App Paths 注册表 (系统级可执行程序名)
/// 3) 目标安装目录子文件夹 + 内部主 EXE 版本号
/// 4) 用户桌面与公共桌面快捷方式
fn collect_installed_index(install_dir: &str) -> InstalledIndex {
    let mut index = InstalledIndex::default();

    // 1. 原生 Win32 注册表枚举 Uninstall 结构化记录 + App Paths（~3ms）
    #[cfg(target_os = "windows")]
    {
        win32_native::collect_uninstall_records(&mut index.records);
        win32_native::collect_app_paths(&mut index.app_paths);
    }

    // 2. 目标安装目录中已存在的子目录（跳过安全覆盖产生的 .bak_ 备份目录，且要求至少包含一个 .exe 才算已装软件，防止普通资料目录误判）
    let target_root = Path::new(install_dir.trim());
    if target_root.is_dir() {
        if let Ok(rd) = fs::read_dir(target_root) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    if let Some(n) = e.file_name().to_str() {
                        if n.contains(".bak_") || n.eq_ignore_ascii_case(".panda-stage") {
                            continue;
                        }
                        let Some(exe_path) = find_shallow_exe(&e.path()) else {
                            continue;
                        };
                        let ver = extract_version_from_name(n).or_else(|| {
                            #[cfg(target_os = "windows")]
                            {
                                win32_native::get_file_version(&exe_path)
                            }
                            #[cfg(not(target_os = "windows"))]
                            {
                                let _ = &exe_path;
                                None
                            }
                        });
                        index.records.push(InstalledRecord {
                            display_name: n.to_string(),
                            display_name_lower: n.to_lowercase(),
                            display_version: ver,
                            install_location_lower: Some(
                                e.path().display().to_string().to_lowercase(),
                            ),
                            source_kind: "安装目录",
                        });
                    }
                }
            }
        }
    }

    // 3. 用户桌面与公共桌面的快捷方式名称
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
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(up) = std::env::var("USERPROFILE") {
            desktop_dirs.push(PathBuf::from(up).join("Desktop"));
        }
    }
    for d in desktop_dirs {
        if let Ok(rd) = fs::read_dir(d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension()
                    .and_then(|s| s.to_str())
                    .map(|x| x.eq_ignore_ascii_case("lnk"))
                    .unwrap_or(false)
                {
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        index.records.push(InstalledRecord {
                            display_name: stem.to_string(),
                            display_name_lower: stem.to_lowercase(),
                            display_version: extract_version_from_name(stem),
                            install_location_lower: None,
                            source_kind: "桌面快捷方式",
                        });
                    }
                }
            }
        }
    }

    index
}

#[cfg(target_os = "windows")]
mod win32_native {
    use super::{normalize_version_str, InstalledRecord, PeMetadata};
    use std::collections::HashSet;
    use std::ffi::c_void;
    use std::path::Path;

    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    const HKEY_LOCAL_MACHINE: usize = 0x8000_0002;
    const KEY_READ: u32 = 0x0002_0019;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;

    #[repr(C)]
    struct VsFixedFileInfo {
        dw_signature: u32,
        dw_struc_version: u32,
        dw_file_version_ms: u32,
        dw_file_version_ls: u32,
        dw_product_version_ms: u32,
        dw_product_version_ls: u32,
        dw_file_flags_mask: u32,
        dw_file_flags: u32,
        dw_file_os: u32,
        dw_file_type: u32,
        dw_file_subtype: u32,
        dw_file_date_ms: u32,
        dw_file_date_ls: u32,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: *mut c_void,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut *mut c_void,
        ) -> i32;
        fn RegEnumKeyExW(
            hkey: *mut c_void,
            dw_index: u32,
            lp_name: *mut u16,
            lpcch_name: *mut u32,
            lp_reserved: *mut u32,
            lp_class: *mut u16,
            lpcch_class: *mut u32,
            lpft_last_write_time: *mut c_void,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: *mut c_void,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: *mut c_void) -> i32;
    }

    #[link(name = "version")]
    extern "system" {
        fn GetFileVersionInfoSizeW(lptstr_filename: *const u16, lpdw_handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(
            lptstr_filename: *const u16,
            dw_handle: u32,
            dw_len: u32,
            lp_data: *mut c_void,
        ) -> i32;
        fn VerQueryValueW(
            p_block: *const c_void,
            lp_sub_block: *const u16,
            lplp_buffer: *mut *mut c_void,
            pu_len: *mut u32,
        ) -> i32;
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_reg_sz(hkey: *mut c_void, val_name: &[u16], data_buf: &mut [u8]) -> Option<String> {
        let mut reg_type = 0u32;
        let mut byte_len = data_buf.len() as u32;
        let q = unsafe {
            RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                std::ptr::null_mut(),
                &mut reg_type,
                data_buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if q == 0 && (reg_type == REG_SZ || reg_type == REG_EXPAND_SZ) && byte_len >= 2 {
            let valid_bytes = (byte_len as usize).min(data_buf.len()) & !1usize;
            if let Some(raw_slice) = data_buf.get(..valid_bytes) {
                let wide: Vec<u16> = raw_slice
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .take_while(|&ch| ch != 0)
                    .collect();
                let s = String::from_utf16_lossy(&wide);
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    pub fn collect_uninstall_records(out: &mut Vec<InstalledRecord>) {
        let roots = [
            (
                HKEY_LOCAL_MACHINE as *mut c_void,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_LOCAL_MACHINE as *mut c_void,
                r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
            (
                HKEY_CURRENT_USER as *mut c_void,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            ),
        ];

        let val_display_name = to_wide("DisplayName");
        let val_display_ver = to_wide("DisplayVersion");
        let val_install_loc = to_wide("InstallLocation");
        let mut sub_buf = vec![0u16; 260];
        let mut data_buf = vec![0u8; 512];

        for (root, subkey) in roots {
            let sub_w = to_wide(subkey);
            let mut hkey: *mut c_void = std::ptr::null_mut();
            if unsafe { RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) } != 0 {
                continue;
            }

            let mut idx = 0u32;
            loop {
                let mut name_len = sub_buf.len() as u32;
                let res = unsafe {
                    RegEnumKeyExW(
                        hkey,
                        idx,
                        sub_buf.as_mut_ptr(),
                        &mut name_len,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if res == 234 {
                    idx += 1;
                    continue;
                }
                if res != 0 {
                    break;
                }
                idx += 1;
                if (name_len as usize) >= sub_buf.len() {
                    continue;
                }
                if let Some(slot) = sub_buf.get_mut(name_len as usize) {
                    *slot = 0;
                }

                let mut child: *mut c_void = std::ptr::null_mut();
                if unsafe { RegOpenKeyExW(hkey, sub_buf.as_ptr(), 0, KEY_READ, &mut child) } == 0 {
                    if let Some(display_name) =
                        read_reg_sz(child, &val_display_name, &mut data_buf)
                    {
                        let display_version = read_reg_sz(child, &val_display_ver, &mut data_buf)
                            .and_then(|v| normalize_version_str(&v));
                        let install_location_lower =
                            read_reg_sz(child, &val_install_loc, &mut data_buf)
                                .map(|p| p.to_lowercase());
                        out.push(InstalledRecord {
                            display_name_lower: display_name.to_lowercase(),
                            display_name,
                            display_version,
                            install_location_lower,
                            source_kind: "系统注册表",
                        });
                    }
                    unsafe { RegCloseKey(child) };
                }
            }

            unsafe { RegCloseKey(hkey) };
        }
    }

    pub fn collect_app_paths(out: &mut HashSet<String>) {
        let roots = [
            (
                HKEY_LOCAL_MACHINE as *mut c_void,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
            ),
            (
                HKEY_CURRENT_USER as *mut c_void,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths",
            ),
        ];
        let mut sub_buf = vec![0u16; 260];
        for (root, subkey) in roots {
            let sub_w = to_wide(subkey);
            let mut hkey: *mut c_void = std::ptr::null_mut();
            if unsafe { RegOpenKeyExW(root, sub_w.as_ptr(), 0, KEY_READ, &mut hkey) } != 0 {
                continue;
            }
            let mut idx = 0u32;
            loop {
                let mut name_len = sub_buf.len() as u32;
                let res = unsafe {
                    RegEnumKeyExW(
                        hkey,
                        idx,
                        sub_buf.as_mut_ptr(),
                        &mut name_len,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if res == 234 {
                    idx += 1;
                    continue;
                }
                if res != 0 {
                    break;
                }
                idx += 1;
                let clamped = (name_len as usize).min(sub_buf.len());
                let Some(name_slice) = sub_buf.get(..clamped) else {
                    continue;
                };
                let raw = String::from_utf16_lossy(name_slice).to_lowercase();
                if let Some(stem) = raw.strip_suffix(".exe") {
                    if stem.len() >= 3 {
                        out.insert(stem.to_string());
                    }
                }
            }
            unsafe { RegCloseKey(hkey) };
        }
    }

    /// 校验 `VerQueryValueW` 返回的内部指针严格落在 `buf` 范围内且有足够剩余字节，杜绝越界与未对齐引用 UB
    fn ptr_offset_within_buf(buf: &[u8], ptr: *const c_void, needed_bytes: usize) -> Option<usize> {
        if ptr.is_null() || needed_bytes == 0 {
            return None;
        }
        let base = buf.as_ptr() as usize;
        let addr = ptr as usize;
        let offset = addr.checked_sub(base)?;
        let end = offset.checked_add(needed_bytes)?;
        if end <= buf.len() {
            Some(offset)
        } else {
            None
        }
    }

    fn query_string_info(buf: &[u8], lang_cp: &str, key: &str) -> Option<String> {
        let sub = to_wide(&format!("\\StringFileInfo\\{}\\{}", lang_cp, key));
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if unsafe { VerQueryValueW(buf.as_ptr() as *const c_void, sub.as_ptr(), &mut ptr, &mut len) }
            != 0
            && !ptr.is_null()
            && len > 1
        {
            let byte_len = (len as usize).checked_mul(2)?;
            let offset = ptr_offset_within_buf(buf, ptr, byte_len)?;
            let raw_slice = buf.get(offset..offset + byte_len)?;
            let trimmed: Vec<u16> = raw_slice
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .take_while(|&c| c != 0)
                .collect();
            let s = String::from_utf16_lossy(&trimmed).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
        None
    }

    pub fn get_pe_metadata(path: &Path) -> PeMetadata {
        let mut meta = PeMetadata::default();
        let wide = to_wide(&path.display().to_string());
        let mut handle = 0u32;
        let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
        if size == 0 {
            return meta;
        }
        let mut buf = vec![0u8; size as usize];
        if unsafe {
            GetFileVersionInfoW(wide.as_ptr(), handle, size, buf.as_mut_ptr() as *mut c_void)
        } == 0
        {
            return meta;
        }

        // 1. VS_FIXEDFILEINFO 版本号
        let root = to_wide("\\");
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if unsafe { VerQueryValueW(buf.as_ptr() as *const c_void, root.as_ptr(), &mut ptr, &mut len) }
            != 0
            && !ptr.is_null()
            && (len as usize) >= std::mem::size_of::<VsFixedFileInfo>()
            && ptr_offset_within_buf(&buf, ptr, std::mem::size_of::<VsFixedFileInfo>()).is_some()
        {
            let info = unsafe { std::ptr::read_unaligned(ptr as *const VsFixedFileInfo) };
            let prod_str = format!(
                "{}.{}.{}.{}",
                info.dw_product_version_ms >> 16,
                info.dw_product_version_ms & 0xFFFF,
                info.dw_product_version_ls >> 16,
                info.dw_product_version_ls & 0xFFFF
            );
            let file_str = format!(
                "{}.{}.{}.{}",
                info.dw_file_version_ms >> 16,
                info.dw_file_version_ms & 0xFFFF,
                info.dw_file_version_ls >> 16,
                info.dw_file_version_ls & 0xFFFF
            );
            meta.version =
                normalize_version_str(&prod_str).or_else(|| normalize_version_str(&file_str));
        }

        // 2. VarFileInfo\Translation 获取真实语言代码页，再读取 ProductName / OriginalFilename / FileDescription
        let mut lang_cps: Vec<String> = Vec::new();
        let trans_q = to_wide("\\VarFileInfo\\Translation");
        let mut tptr: *mut c_void = std::ptr::null_mut();
        let mut tlen = 0u32;
        if unsafe {
            VerQueryValueW(
                buf.as_ptr() as *const c_void,
                trans_q.as_ptr(),
                &mut tptr,
                &mut tlen,
            )
        } != 0
            && !tptr.is_null()
            && tlen >= 4
        {
            if let Some(off) = ptr_offset_within_buf(&buf, tptr, 4) {
                if let Some(raw) = buf.get(off..off + 4) {
                    let lang = u16::from_le_bytes([raw[0], raw[1]]);
                    let cp = u16::from_le_bytes([raw[2], raw[3]]);
                    lang_cps.push(format!("{:04x}{:04x}", lang, cp));
                }
            }
        }
        for fallback in ["080404b0", "040904b0", "040904e4"] {
            if !lang_cps.iter().any(|x| x.eq_ignore_ascii_case(fallback)) {
                lang_cps.push(fallback.to_string());
            }
        }

        for lc in &lang_cps {
            if meta.product_name.is_none() {
                meta.product_name = query_string_info(&buf, lc, "ProductName");
            }
            if meta.original_filename.is_none() {
                meta.original_filename = query_string_info(&buf, lc, "OriginalFilename");
            }
            if meta.file_description.is_none() {
                meta.file_description = query_string_info(&buf, lc, "FileDescription");
            }
            if meta.product_name.is_some()
                && meta.original_filename.is_some()
                && meta.file_description.is_some()
            {
                break;
            }
        }
        meta
    }

    pub fn get_file_version(path: &Path) -> Option<String> {
        get_pe_metadata(path).version
    }
}

fn is_generic_pe_token(tok: &str) -> bool {
    matches!(
        tok,
        "setup"
            | "installer"
            | "install"
            | "update"
            | "updater"
            | "launcher"
            | "client"
            | "app"
            | "application"
            | "program"
            | "windows"
            | "microsoft"
            | "electron"
    )
}

/// 词边界感知的子串匹配：要求命中词前后为字符串边界或非 ASCII 字母数字，防止 "code" 误中 "codec"、"note" 误中 "onenote"
fn contains_as_word(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let end = pos + needle.len();
        let left_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        // 安全前推到下一个 UTF-8 字符边界
        if let Some(ch) = haystack[pos..].chars().next() {
            start = pos + ch.len_utf8();
        } else {
            break;
        }
    }
    false
}

fn token_matches_record(tok: &str, rec: &InstalledRecord) -> bool {
    let kw = &rec.display_name_lower;
    if kw == tok || (tok.chars().count() >= 4 && contains_as_word(kw, tok)) {
        return true;
    }
    if let Some(ref loc) = rec.install_location_lower {
        // 仅比对安装目录最末一级目录名，避免父路径关键词误命中
        let leaf = Path::new(loc.trim_end_matches(['\\', '/']))
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(loc.as_str());
        if leaf == tok || (tok.chars().count() >= 4 && contains_as_word(leaf, tok)) {
            return true;
        }
    }
    false
}

fn detect_local_installation(
    app_name: &str,
    pe_meta: &PeMetadata,
    install_dir: &str,
    index: &InstalledIndex,
) -> LocalDetectResult {
    // 1. 优先检查目标安装目录：先匹配去版本号的规范目录名，再兼容老用户带版本号目录（如 Telegram-v7.4.4）
    let root = Path::new(install_dir.trim());
    if root.is_dir() {
        let clean_name = crate::model::install_subdir_name(app_name);
        let raw_safe_name = crate::desktop::sanitize_filename(app_name);

        let mut direct_candidates: Vec<(PathBuf, bool)> = Vec::new();
        if !clean_name.is_empty() {
            direct_candidates.push((root.join(&clean_name), false));
        }
        if !raw_safe_name.is_empty() && !raw_safe_name.eq_ignore_ascii_case(&clean_name) {
            direct_candidates.push((root.join(&raw_safe_name), true));
        }
        if !app_name.is_empty()
            && !app_name.eq_ignore_ascii_case(&clean_name)
            && !app_name.eq_ignore_ascii_case(&raw_safe_name)
        {
            direct_candidates.push((root.join(app_name), true));
        }

        for (cand_dir, is_legacy) in direct_candidates {
            if cand_dir.is_dir() {
                if let Some(exe_path) = find_shallow_exe(&cand_dir) {
                    let dir_label = cand_dir
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(app_name);
                    let ver = extract_version_from_name(dir_label).or_else(|| {
                        #[cfg(target_os = "windows")]
                        {
                            win32_native::get_file_version(&exe_path)
                        }
                        #[cfg(not(target_os = "windows"))]
                        {
                            let _ = &exe_path;
                            None
                        }
                    });
                    let src_prefix = if is_legacy {
                        "安装目录已存在(兼容旧版目录)"
                    } else {
                        "安装目录已存在"
                    };
                    return LocalDetectResult {
                        installed: true,
                        version: ver,
                        source: Some(format!("{}: {}", src_prefix, cand_dir.display())),
                    };
                }
            }
        }

        // 兼容老用户已装的其它带版本号目录（例如包名 Telegram-v7.5.0 命中已有目录 D:\Software\Telegram-v7.4.4）
        if !clean_name.is_empty() {
            if let Ok(rd) = fs::read_dir(root) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if !p.is_dir() {
                        continue;
                    }
                    let Some(dir_name) = entry.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    if dir_name.contains(".bak_") || dir_name.eq_ignore_ascii_case(".panda-stage") {
                        continue;
                    }
                    if crate::model::install_subdir_name(&dir_name).eq_ignore_ascii_case(&clean_name)
                    {
                        if let Some(exe_path) = find_shallow_exe(&p) {
                            let ver = extract_version_from_name(&dir_name).or_else(|| {
                                #[cfg(target_os = "windows")]
                                {
                                    win32_native::get_file_version(&exe_path)
                                }
                                #[cfg(not(target_os = "windows"))]
                                {
                                    let _ = &exe_path;
                                    None
                                }
                            });
                            return LocalDetectResult {
                                installed: true,
                                version: ver,
                                source: Some(format!(
                                    "安装目录已存在(兼容旧版目录): {}",
                                    p.display()
                                )),
                            };
                        }
                    }
                }
            }
        }
    }

    // 2. 收集多维候选识别词（文件名核心词 + PE ProductName + PE OriginalFilename + PE FileDescription）
    let mut tokens: Vec<String> = Vec::new();
    let push_tok = |list: &mut Vec<String>, raw: &str| {
        let tok = extract_core_app_token(raw);
        if tok.chars().count() >= 3 && !is_generic_pe_token(&tok) && !list.contains(&tok) {
            list.push(tok);
        }
    };

    push_tok(&mut tokens, app_name);
    if let Some(ref pn) = pe_meta.product_name {
        push_tok(&mut tokens, pn);
    }
    if let Some(ref orig) = pe_meta.original_filename {
        let stem = orig.strip_suffix(".exe").or_else(|| orig.strip_suffix(".EXE")).unwrap_or(orig);
        push_tok(&mut tokens, stem);
    }
    if let Some(ref desc) = pe_meta.file_description {
        push_tok(&mut tokens, desc);
    }

    // 3. 在结构化系统记录中匹配（优先命中带版本号的“系统注册表”记录）
    let mut best: Option<&InstalledRecord> = None;
    for tok in &tokens {
        for rec in &index.records {
            if token_matches_record(tok, rec) {
                let better = match best {
                    None => true,
                    Some(prev) => {
                        let prev_score = (prev.source_kind == "系统注册表") as u8 * 2
                            + prev.display_version.is_some() as u8;
                        let cur_score = (rec.source_kind == "系统注册表") as u8 * 2
                            + rec.display_version.is_some() as u8;
                        cur_score > prev_score
                    }
                };
                if better {
                    best = Some(rec);
                }
            }
        }
    }

    if let Some(rec) = best {
        let src = match &rec.display_version {
            Some(v) => format!("{}: {} (v{})", rec.source_kind, rec.display_name, v),
            None => format!("{}: {}", rec.source_kind, rec.display_name),
        };
        return LocalDetectResult {
            installed: true,
            version: rec.display_version.clone(),
            source: Some(src),
        };
    }

    // 4. 系统 App Paths 精确程序名匹配
    for tok in &tokens {
        if index.app_paths.contains(tok) {
            return LocalDetectResult {
                installed: true,
                version: None,
                source: Some(format!("系统 App Paths: {}.exe", tok)),
            };
        }
    }

    LocalDetectResult {
        installed: false,
        version: None,
        source: None,
    }
}

/// 从安装包名提取核心软件名（如 "winrarcn-1.5.2sc" -> "winrar", "BT-Xterm-Setup-0.2.3-x64" -> "bt-xterm"）
fn extract_core_app_token(raw: &str) -> String {
    let low = raw.trim().to_lowercase();
    // 按常见版本号/架构/安装后缀截断
    let cut_markers = [
        "-setup", "_setup", " setup", "-install", "_install", "-win", "_win", "-x64", "_x64",
        "-x86", "_x86", "-amd64", "(64bit)", "(32bit)",
    ];
    let mut s = low;
    for m in cut_markers {
        if let Some(idx) = s.find(m) {
            if idx >= 2 {
                s.truncate(idx);
            }
        }
    }
    // 截断尾部版本号（如 "-1.5.2sc" 或 "_1.4.7"）
    let chars: Vec<char> = s.chars().collect();
    for i in 2..chars.len().saturating_sub(1) {
        let cur = chars.get(i).copied();
        let next = chars.get(i + 1).copied();
        let next2 = chars.get(i + 2).copied();
        let is_sep = matches!(cur, Some('-' | '_' | ' '));
        let is_ver_start = next.is_some_and(|c| c.is_ascii_digit())
            || (next == Some('v') && next2.is_some_and(|c| c.is_ascii_digit()));
        if is_sep && is_ver_start {
            if let Some(prefix) = chars.get(..i) {
                s = prefix.iter().collect();
            }
            break;
        }
    }
    // 处理类似 "winrarcn" -> "winrar"
    if s.ends_with("cn") && s.len() > 5 {
        s.truncate(s.len() - 2);
    }
    s.trim().to_string()
}

/// 通过扩展名 + EXE 头部/尾部特征字节智能识别安装引擎
pub fn detect_installer_kind(path: &Path, ext_lower: &str) -> InstallerKind {
    match ext_lower {
        "msi" => return InstallerKind::Msi,
        "zip" => return InstallerKind::ZipPortable,
        _ => {}
    }

    // 采样前 2MB + 后 256KB，覆盖大体积安装包中靠后的资源节与引擎签名（如 Inno Setup / NSIS）
    const HEAD_CAP: usize = 2 * 1024 * 1024;
    const TAIL_CAP: usize = 256 * 1024;
    let Ok(mut file) = File::open(path) else {
        return InstallerKind::ExeGeneric;
    };

    let mut sample = Vec::with_capacity(HEAD_CAP + TAIL_CAP);
    let _ = file.by_ref().take(HEAD_CAP as u64).read_to_end(&mut sample);

    if let Ok(len) = file.metadata().map(|m| m.len()) {
        if len > HEAD_CAP as u64 {
            let tail_size = (TAIL_CAP as u64).min(len - HEAD_CAP as u64);
            if file.seek(SeekFrom::End(-(tail_size as i64))).is_ok() {
                let _ = file.by_ref().take(tail_size).read_to_end(&mut sample);
            }
        }
    }

    if contains_bytes(&sample, b"Inno Setup")
        || contains_bytes(&sample, b"InnoSetup")
        || contains_bytes(&sample, b"JR.Inno.Setup")
    {
        InstallerKind::InnoSetup
    } else if contains_bytes(&sample, b"Nullsoft") || contains_bytes(&sample, b"NSIS Error") {
        InstallerKind::Nsis
    } else if contains_bytes(&sample, b"InstallShield") {
        InstallerKind::InstallShield
    } else if contains_bytes(&sample, b"Squirrel") {
        InstallerKind::Squirrel
    } else if contains_bytes(&sample, b"WixBundle") || contains_bytes(&sample, b".wixburn") {
        InstallerKind::WixBurn
    } else {
        InstallerKind::ExeGeneric
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_word_boundary_matching_avoids_false_positives() {
        let rec_codec = InstalledRecord {
            display_name: "K-Lite Codec Pack".to_string(),
            display_name_lower: "k-lite codec pack".to_string(),
            display_version: Some("18.0".to_string()),
            install_location_lower: Some(r"c:\program files\k-lite codec pack".to_string()),
            source_kind: "系统注册表",
        };
        assert!(!token_matches_record("code", &rec_codec));

        let rec_onenote = InstalledRecord {
            display_name: "Microsoft OneNote".to_string(),
            display_name_lower: "microsoft onenote".to_string(),
            display_version: Some("16.0".to_string()),
            install_location_lower: Some(r"c:\program files\microsoft office\onenote".to_string()),
            source_kind: "系统注册表",
        };
        assert!(!token_matches_record("note", &rec_onenote));

        let rec_vscode = InstalledRecord {
            display_name: "Microsoft Visual Studio Code".to_string(),
            display_name_lower: "microsoft visual studio code".to_string(),
            display_version: Some("1.96.0".to_string()),
            install_location_lower: Some(r"d:\apps\vscode".to_string()),
            source_kind: "系统注册表",
        };
        assert!(token_matches_record("code", &rec_vscode));
        assert!(token_matches_record("vscode", &rec_vscode));
        // 父路径含 "apps" 不得误命中
        assert!(!token_matches_record("apps", &rec_vscode));
    }

    #[test]
    fn test_bak_dirs_ignored_and_zip_version_not_polluted_by_local_install() {
        let root = std::env::temp_dir().join("panda-scanner-bak-zip-test");
        let _ = fs::remove_dir_all(&root);
        let install_dir = root.join("installed");
        let pkg_dir = root.join("packages");
        let bak_dir = install_dir.join("MyTool.bak_20261226_100000");
        fs::create_dir_all(&bak_dir).unwrap();
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(bak_dir.join("MyTool.exe"), b"MZ").unwrap();

        // .bak_ 目录绝不应出现在安装目录索引中
        let idx = collect_installed_index(&install_dir.display().to_string());
        assert!(
            !idx.records
                .iter()
                .any(|r| r.display_name.contains(".bak_")),
            ".bak_ 备份目录不应污染已安装索引"
        );

        // 无版本号 ZIP 不应反向从本机目录偷取旧版本
        let zip_path = pkg_dir.join("MyTool.zip");
        fs::write(&zip_path, b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        let mut items = vec![AppItem {
            rel_path: "MyTool.zip".to_string(),
            full_path: zip_path,
            name: "MyTool".to_string(),
            version: None,
            category: "默认".to_string(),
            kind: InstallerKind::ZipPortable,
            size_bytes: 22,
            silent_args: String::new(),
            installed_locally: true,
            installed_version: Some("1.0.0".to_string()),
            installed_source: None,
            install_relation: crate::model::InstallRelation::InstalledUnknownVersion,
            selected: false,
            status: InstallStatus::Pending,
        }];
        enrich_package_versions(&mut items, &install_dir.display().to_string());
        assert_eq!(items[0].version, None);

        // 普通无 .exe 的资料目录不得被误判为已安装软件
        let data_dir = install_dir.join("DocumentsOnly");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("readme.txt"), b"hello").unwrap();
        let idx2 = collect_installed_index(&install_dir.display().to_string());
        assert!(
            !idx2.records.iter().any(|r| r.display_name == "DocumentsOnly"),
            "不含 .exe 的资料目录不应被判为已安装软件"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_detect_installer_kind_large_header_and_jr_inno_setup() {
        let p = std::env::temp_dir().join("panda-large-inno-test.exe");
        let mut buf = vec![0u8; 600 * 1024];
        // 将 JR.Inno.Setup 放在 256KB 之后、2MB 之前，验证扩容采样窗口生效
        let sig = b"JR.Inno.Setup";
        buf[400 * 1024..400 * 1024 + sig.len()].copy_from_slice(sig);
        fs::write(&p, &buf).unwrap();
        assert_eq!(detect_installer_kind(&p, "exe"), InstallerKind::InnoSetup);
        let _ = fs::remove_file(&p);
    }

    #[test]
    fn test_real_v2rayn_zip_exe_detection() {
        let zip_path = Path::new(r"packages\桌面提取\v2rayN-Desktop-Setup-x64-7.24.1.zip");
        if !zip_path.is_file() {
            return;
        }
        let file = File::open(zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        let tmp_exe = std::env::temp_dir().join("panda-v2rayn-real-detect-test.exe");
        let mut extracted = false;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).unwrap();
            if entry.name().to_ascii_lowercase().ends_with(".exe") {
                let mut out = File::create(&tmp_exe).unwrap();
                std::io::copy(&mut entry, &mut out).unwrap();
                extracted = true;
                break;
            }
        }
        assert!(extracted, "应从 v2rayN zip 中提取出 exe");
        let kind = detect_installer_kind(&tmp_exe, "exe");
        eprintln!("[real v2rayN detect] detected kind = {:?}", kind);
        let _ = fs::remove_file(&tmp_exe);
        assert_ne!(
            kind,
            InstallerKind::ExeGeneric,
            "扩容后应能识别 v2rayN 83.7MB 安装包的底层引擎（当前结果: {:?}）",
            kind
        );
    }

    #[test]
    fn test_legacy_versioned_dir_compatibility_and_panda_stage_ignored() {
        let root = std::env::temp_dir().join("panda-scanner-legacy-compat-test");
        let _ = fs::remove_dir_all(&root);
        let install_dir = root.join("Software");
        let legacy_dir = install_dir.join("Telegram-v7.4.4");
        let stage_dir = install_dir.join(".panda-stage").join("1234-0");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::create_dir_all(&stage_dir).unwrap();
        fs::write(legacy_dir.join("Telegram.exe"), b"MZ").unwrap();
        fs::write(stage_dir.join("Setup.exe"), b"MZ").unwrap();

        let install_dir_str = install_dir.display().to_string();
        let idx = collect_installed_index(&install_dir_str);
        assert!(
            !idx.records
                .iter()
                .any(|r| r.display_name.eq_ignore_ascii_case(".panda-stage")),
            ".panda-stage 暂存目录不得污染已安装软件索引"
        );

        // 新版包名 Telegram-v7.5.0 必须兼容识别老用户已有的 Telegram-v7.4.4 目录并提取出旧版本号 7.4.4
        let det = detect_local_installation(
            "Telegram-v7.5.0",
            &PeMetadata::default(),
            &install_dir_str,
            &InstalledIndex::default(),
        );
        assert!(det.installed, "应兼容识别老用户带版本号目录 Telegram-v7.4.4");
        assert_eq!(det.version.as_deref(), Some("7.4.4"));
        assert!(det
            .source
            .as_deref()
            .is_some_and(|s| s.contains("兼容旧版目录")));

        // 同时验证新版去版本号目录（Telegram/）能直接命中
        let clean_dir = install_dir.join("Telegram");
        fs::create_dir_all(&clean_dir).unwrap();
        fs::write(clean_dir.join("Telegram.exe"), b"MZ").unwrap();
        let det_clean = detect_local_installation(
            "Telegram-v7.5.0",
            &PeMetadata::default(),
            &install_dir_str,
            &InstalledIndex::default(),
        );
        assert!(det_clean.installed);
        assert!(det_clean
            .source
            .as_deref()
            .is_some_and(|s| s.contains("安装目录已存在:") && !s.contains("兼容旧版目录")));

        let _ = fs::remove_dir_all(&root);
    }
}
