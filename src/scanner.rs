use crate::model::{
    append_version_to_stem, extract_version_from_name, normalize_version_str, AppItem,
    InstallStatus, InstallerKind, SavedAppEntry, SavedConfig,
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

/// 扫描指定文件夹下的 .exe / .msi / .zip 文件（支持一层子文件夹作为分类）
pub fn scan_packages_dir(packages_dir: &Path, saved: &SavedConfig, install_dir: &str) -> Vec<AppItem> {
    let mut saved_map: HashMap<String, &SavedAppEntry> = HashMap::new();
    for entry in &saved.apps {
        saved_map.insert(entry.rel_path.clone(), entry);
    }

    let installed_names = collect_installed_app_keywords(install_dir);

    let ctx = ScanContext {
        root: packages_dir,
        saved_map: &saved_map,
        install_dir,
        installed_keywords: &installed_names,
    };
    let mut items = Vec::new();
    collect_dir(&ctx, packages_dir, "默认", &mut items, 0);

    // 为文件名里尚未带版本号的软件包补充检测 PE 版本元数据（一次性批量查询，毫秒级）
    enrich_package_versions(&mut items, install_dir);

    // 按分类 + 名称排序
    items.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    items
}

/// 一键为 packages/ 中尚无版本号的文件名补全 -v<版本号>
pub fn rename_packages_with_versions(items: &[AppItem]) -> (usize, Vec<String>) {
    let mut renamed = 0usize;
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

    (renamed, logs)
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

fn enrich_package_versions(items: &mut [AppItem], install_dir: &str) {
    let mut query_paths: Vec<PathBuf> = Vec::new();
    // item_idx -> probe_exe_path
    let mut probe_map: Vec<(usize, PathBuf)> = Vec::new();

    for (idx, item) in items.iter().enumerate() {
        if item.version.is_some() {
            continue;
        }
        match item.kind {
            InstallerKind::ZipPortable => {
                // 若本机安装目录里已经解压过该绿色包，顺手读取里面主程序的版本号
                let installed_sub = Path::new(install_dir.trim()).join(&item.name);
                if let Some(exe) = find_shallow_exe(&installed_sub) {
                    query_paths.push(exe.clone());
                    probe_map.push((idx, exe));
                }
            }
            InstallerKind::Msi => {}
            _ => {
                query_paths.push(item.full_path.clone());
                probe_map.push((idx, item.full_path.clone()));
            }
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
        }
    }
    fallback
}

struct ScanContext<'a> {
    root: &'a Path,
    saved_map: &'a HashMap<String, &'a SavedAppEntry>,
    install_dir: &'a str,
    installed_keywords: &'a [String],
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

        let installed_locally =
            is_app_installed_locally(&name, ctx.install_dir, ctx.installed_keywords);
        // 新扫描到的软件：如果本机已经装过，默认取消勾选防止重复装
        let selected = saved_selected.unwrap_or(!installed_locally);

        let version = extract_version_from_name(&name)
            .or_else(|| extract_version_from_name(&rel_path));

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
            selected,
            status: InstallStatus::Pending,
        });
    }
}

/// 收集本机已安装软件关键字（目标安装目录子文件夹 + 桌面快捷方式名 + Windows 卸载注册表 DisplayName）
fn collect_installed_app_keywords(install_dir: &str) -> Vec<String> {
    let mut set: HashSet<String> = HashSet::new();

    // 1. 目标安装目录中已存在的子目录
    let target_root = Path::new(install_dir.trim());
    if target_root.is_dir() {
        if let Ok(rd) = fs::read_dir(target_root) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    if let Some(n) = e.file_name().to_str() {
                        set.insert(n.to_lowercase());
                    }
                }
            }
        }
    }

    // 2. 用户桌面与公共桌面的快捷方式名称（通过 SHGetKnownFolderPath 自动兼容 OneDrive 重定向桌面）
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
                        set.insert(stem.to_lowercase());
                    }
                }
            }
        }
    }

    // 3. 原生 Win32 注册表枚举 Uninstall DisplayName（~2ms，无 PowerShell 冷启动）
    #[cfg(target_os = "windows")]
    win32_native::collect_uninstall_display_names(&mut set);

    set.into_iter().collect()
}

#[cfg(target_os = "windows")]
mod win32_native {
    use super::normalize_version_str;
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

    pub fn collect_uninstall_display_names(out: &mut HashSet<String>) {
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

        let val_name = to_wide("DisplayName");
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
                if res != 0 {
                    break;
                }
                idx += 1;

                let mut child: *mut c_void = std::ptr::null_mut();
                if unsafe { RegOpenKeyExW(hkey, sub_buf.as_ptr(), 0, KEY_READ, &mut child) } == 0 {
                    let mut reg_type = 0u32;
                    let mut byte_len = data_buf.len() as u32;
                    let q = unsafe {
                        RegQueryValueExW(
                            child,
                            val_name.as_ptr(),
                            std::ptr::null_mut(),
                            &mut reg_type,
                            data_buf.as_mut_ptr(),
                            &mut byte_len,
                        )
                    };
                    if q == 0 && (reg_type == REG_SZ || reg_type == REG_EXPAND_SZ) && byte_len >= 2
                    {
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
                                out.insert(trimmed.to_lowercase());
                            }
                        }
                    }
                    unsafe { RegCloseKey(child) };
                }
            }

            unsafe { RegCloseKey(hkey) };
        }
    }

    pub fn get_file_version(path: &Path) -> Option<String> {
        let wide = to_wide(&path.display().to_string());
        let mut handle = 0u32;
        let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        if unsafe {
            GetFileVersionInfoW(wide.as_ptr(), handle, size, buf.as_mut_ptr() as *mut c_void)
        } == 0
        {
            return None;
        }

        let root = to_wide("\\");
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if unsafe { VerQueryValueW(buf.as_ptr() as *const c_void, root.as_ptr(), &mut ptr, &mut len) }
            == 0
            || ptr.is_null()
            || (len as usize) < std::mem::size_of::<VsFixedFileInfo>()
        {
            return None;
        }

        let info = unsafe { &*(ptr as *const VsFixedFileInfo) };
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
        normalize_version_str(&prod_str).or_else(|| normalize_version_str(&file_str))
    }
}

fn is_app_installed_locally(app_name: &str, install_dir: &str, keywords: &[String]) -> bool {
    let target_dir = Path::new(install_dir.trim()).join(app_name);
    if target_dir.is_dir() {
        if let Ok(mut rd) = fs::read_dir(&target_dir) {
            if rd.next().is_some() {
                return true;
            }
        }
    }

    let core = extract_core_app_token(app_name);
    if core.chars().count() < 3 {
        return false;
    }

    keywords.iter().any(|kw| {
        kw == &core
            || kw.starts_with(&format!("{} ", core))
            || kw.starts_with(&format!("{}-", core))
            || kw.starts_with(&format!("{}_", core))
            || (core.chars().count() >= 4 && kw.contains(&core))
    })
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

    // 预分配单次 384KB 采样缓冲（前 256KB + 后 128KB），减少磁盘 I/O 与堆重分配
    const HEAD_CAP: usize = 256 * 1024;
    const TAIL_CAP: usize = 128 * 1024;
    let Ok(mut file) = File::open(path) else {
        return InstallerKind::ExeGeneric;
    };

    let mut sample = Vec::with_capacity(HEAD_CAP + TAIL_CAP);
    let mut chunk = vec![0u8; HEAD_CAP];
    if let Ok(n) = file.read(&mut chunk) {
        if let Some(slice) = chunk.get(..n) {
            sample.extend_from_slice(slice);
        }
    }

    if let Ok(len) = file.metadata().map(|m| m.len()) {
        if len > HEAD_CAP as u64 {
            let tail_size = (TAIL_CAP as u64).min(len - HEAD_CAP as u64) as usize;
            if file.seek(SeekFrom::End(-(tail_size as i64))).is_ok() {
                if let Some(tail_buf) = chunk.get_mut(..tail_size) {
                    if let Ok(n) = file.read(tail_buf) {
                        if let Some(slice) = tail_buf.get(..n) {
                            sample.extend_from_slice(slice);
                        }
                    }
                }
            }
        }
    }

    if contains_bytes(&sample, b"Inno Setup") || contains_bytes(&sample, b"InnoSetup") {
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
