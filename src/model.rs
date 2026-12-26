use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallerKind {
    Msi,
    InnoSetup,
    Nsis,
    InstallShield,
    Squirrel,
    WixBurn,
    ExeGeneric,
    ZipPortable,
}

impl InstallerKind {
    pub fn label(&self) -> &'static str {
        match self {
            InstallerKind::Msi => "MSI 安装包",
            InstallerKind::InnoSetup => "EXE (Inno)",
            InstallerKind::Nsis => "EXE (NSIS)",
            InstallerKind::InstallShield => "EXE (InstallShield)",
            InstallerKind::Squirrel => "EXE (Squirrel)",
            InstallerKind::WixBurn => "EXE (WiX)",
            InstallerKind::ExeGeneric => "EXE 安装包",
            InstallerKind::ZipPortable => "ZIP 绿色包",
        }
    }

    pub fn default_silent_args(&self) -> &'static str {
        match self {
            InstallerKind::Msi => "/qn /norestart",
            InstallerKind::InnoSetup => "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART",
            InstallerKind::Nsis => "/S",
            InstallerKind::InstallShield => "/s",
            InstallerKind::Squirrel => "--silent",
            InstallerKind::WixBurn => "/quiet /norestart",
            InstallerKind::ExeGeneric => "",
            InstallerKind::ZipPortable => "",
        }
    }

    pub fn is_auto_silent(&self) -> bool {
        !self.default_silent_args().is_empty() || matches!(self, InstallerKind::ZipPortable)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallStatus {
    Pending,
    Installing,
    Success,
    SuccessRebootRequired,
    SuccessWithWarning(String),
    Failed(String),
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallRelation {
    /// 本机未检测到该软件
    NotInstalled,
    /// 本机已安装且版本号一致
    SameVersion,
    /// 安装包版本高于本机版本
    CanUpgrade,
    /// 本机版本高于安装包版本（降级风险）
    DowngradeRisk,
    /// 本机已安装，但无法确定其中一方版本号
    InstalledUnknownVersion,
}

/// 语义化版本号比对（如 "1.10.2" > "1.9.8"）
pub fn compare_version_str(pkg_ver: &str, local_ver: &str) -> std::cmp::Ordering {
    let parse_nums = |s: &str| -> Vec<u64> {
        s.trim_start_matches(['v', 'V'])
            .split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse::<u64>().ok())
            .collect()
    };
    let a = parse_nums(pkg_ver);
    let b = parse_nums(local_ver);
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let av = a.get(i).copied().unwrap_or(0);
        let bv = b.get(i).copied().unwrap_or(0);
        if av != bv {
            return av.cmp(&bv);
        }
    }
    std::cmp::Ordering::Equal
}

pub fn compute_install_relation(
    installed_locally: bool,
    pkg_version: Option<&str>,
    local_version: Option<&str>,
) -> InstallRelation {
    if !installed_locally {
        return InstallRelation::NotInstalled;
    }
    match (pkg_version, local_version) {
        (Some(pv), Some(lv)) => match compare_version_str(pv, lv) {
            std::cmp::Ordering::Greater => InstallRelation::CanUpgrade,
            std::cmp::Ordering::Equal => InstallRelation::SameVersion,
            std::cmp::Ordering::Less => InstallRelation::DowngradeRisk,
        },
        _ => InstallRelation::InstalledUnknownVersion,
    }
}

#[derive(Debug, Clone)]
pub struct AppItem {
    /// 相对于 packages 根目录的路径，用作唯一键（例如 "开发/VSCodeSetup.exe"）
    pub rel_path: String,
    pub full_path: PathBuf,
    pub name: String,
    pub version: Option<String>,
    pub category: String,
    pub kind: InstallerKind,
    pub size_bytes: u64,
    pub silent_args: String,
    pub installed_locally: bool,
    pub installed_version: Option<String>,
    pub installed_source: Option<String>,
    pub install_relation: InstallRelation,
    pub selected: bool,
    pub status: InstallStatus,
}

impl AppItem {
    pub fn size_display(&self) -> String {
        const MB: f64 = 1024.0 * 1024.0;
        const KB: f64 = 1024.0;
        let b = self.size_bytes as f64;
        if b >= MB {
            format!("{:.1} MB", b / MB)
        } else if b >= KB {
            format!("{:.0} KB", b / KB)
        } else {
            format!("{} B", self.size_bytes)
        }
    }

    /// 文件名是否还缺少已识别到的版本号
    pub fn filename_missing_version(&self) -> bool {
        let Some(ref ver) = self.version else {
            return false;
        };
        let stem = self
            .full_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        !stem_contains_version(stem, ver)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedConfig {
    #[serde(default = "default_install_dir", alias = "portable_install_dir")]
    pub install_dir: String,
    #[serde(default = "default_true")]
    pub apply_install_dir: bool,
    #[serde(default = "default_true")]
    pub create_desktop_shortcut_for_zip: bool,
    #[serde(default = "default_zip_concurrency")]
    pub zip_concurrency: usize,
    #[serde(default)]
    pub apps: Vec<SavedAppEntry>,
}

pub fn default_zip_concurrency() -> usize {
    2
}

/// 真实探测指定目录是否具备创建与写入权限（防止 D 盘为光驱、只读恢复分区或受权限保护时报错 os error 5）
pub fn is_dir_writable(dir: &std::path::Path) -> bool {
    let existed = dir.exists();
    if !existed && std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".panda-write-probe-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"ok").is_ok();
    let _ = std::fs::remove_file(&probe);
    if !existed && !ok {
        let _ = std::fs::remove_dir(dir);
    }
    ok
}

pub fn default_install_dir() -> String {
    #[cfg(target_os = "windows")]
    {
        for letter in ['D', 'E', 'F', 'C'] {
            let root = format!("{}:\\", letter);
            if win_pos::is_fixed_drive_available(&root) {
                let candidate = format!("{}:\\Software", letter);
                if is_dir_writable(std::path::Path::new(&candidate)) {
                    return candidate;
                }
            }
        }
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let fallback = std::path::PathBuf::from(local_app).join("PandaSoftware");
            if is_dir_writable(&fallback) {
                return fallback.display().to_string();
            }
        }
        "C:\\Software".to_string()
    }
    #[cfg(not(target_os = "windows"))]
    {
        "D:\\Software".to_string()
    }
}

/// 判断路径是否为纯盘符根目录（如 `D:`、`D:\`、`E:/`），防止软件直接铺在盘符根目录
pub fn normalize_drive_root_dir(raw: &str) -> (String, bool) {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &trimmed[2..];
        if rest.is_empty() || rest.chars().all(|c| c == '\\' || c == '/') {
            let letter = (bytes[0] as char).to_ascii_uppercase();
            return (format!("{}:\\Software", letter), true);
        }
    }
    (trimmed.to_string(), false)
}

/// 提取 Windows 路径的大写盘符字母（兼容普通路径 `D:\...` 与扩展前缀 `\\?\D:\...`）
pub fn extract_drive_letter(path: &std::path::Path) -> Option<char> {
    let raw = path.to_string_lossy();
    let s = raw.trim().strip_prefix(r"\\?\").unwrap_or(raw.trim());
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        Some((bytes[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

/// 校验安装目录是否在本机存在且真正可写；若为纯盘符根自动补 `\Software`，若指向只读盘/无权限盘/不存在盘，自动回退到首个可写固定盘
pub fn ensure_valid_install_dir(raw: &str) -> (String, bool) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (default_install_dir(), true);
    }
    let (normalized, root_fixed) = normalize_drive_root_dir(trimmed);
    #[cfg(target_os = "windows")]
    {
        let path = std::path::Path::new(&normalized);
        let bytes = normalized.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let root = format!("{}:\\", (bytes[0] as char).to_ascii_uppercase());
            if !std::path::Path::new(&root).exists() || !is_dir_writable(path) {
                return (default_install_dir(), true);
            }
        }
    }
    (normalized, root_fixed)
}

fn default_true() -> bool {
    true
}

impl Default for SavedConfig {
    fn default() -> Self {
        Self {
            install_dir: default_install_dir(),
            apply_install_dir: true,
            create_desktop_shortcut_for_zip: true,
            zip_concurrency: default_zip_concurrency(),
            apps: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedAppEntry {
    pub rel_path: String,
    pub name: String,
    pub silent_args: String,
    pub selected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowState {
    /// Windows 虚拟桌面真实物理像素坐标（跨 4K/2K/1K 多屏无缩放误差）
    pub phys_x: i32,
    pub phys_y: i32,
    pub logical_w: f32,
    pub logical_h: f32,
    #[serde(default = "default_ui_zoom")]
    pub ui_zoom: f32,
}

fn default_ui_zoom() -> f32 {
    1.0
}

impl WindowState {
    pub fn load(path: &std::path::Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let state: Self = toml::from_str(&text).ok()?;
        if state.phys_x < -16000
            || state.phys_y < -16000
            || !state.logical_w.is_finite()
            || !state.logical_h.is_finite()
            || !state.ui_zoom.is_finite()
            || state.logical_w < 400.0
            || state.logical_h < 300.0
        {
            return None;
        }
        Some(state)
    }

    pub fn save(&self, path: &std::path::Path) {
        if let Ok(text) = toml::to_string_pretty(self) {
            let _ = atomic_write_text(path, &text);
        }
    }
}

/// 原子写文本文件（写 .tmp 后带杀软锁文件重试重命名，失败自动清理 .tmp 不留垃圾）
pub fn atomic_write_text(path: &std::path::Path, content: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, content).map_err(|e| format!("写入临时文件失败: {}", e))?;
    for attempt in 0..3 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) if attempt < 2 => {
                let _ = e;
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("替换目标文件失败: {}", e));
            }
        }
    }
    Ok(())
}

/// 解析 Windows 系统目录下受信任的绝对可执行路径（防止管理员提权进程遭遇 PATH / 当前目录劫持）
pub fn win_system_exe(rel_under_system_root: &str) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let sys_root = std::env::var("SystemRoot")
            .or_else(|_| std::env::var("WINDIR"))
            .unwrap_or_else(|_| r"C:\Windows".to_string());
        let full = PathBuf::from(sys_root).join(rel_under_system_root);
        if full.is_file() {
            return full;
        }
    }
    PathBuf::from(rel_under_system_root)
}

/// 将 PowerShell 脚本编码为 UTF-16LE Base64（配合 `-EncodedCommand` 彻底免疫命令注入、引号逃逸与 GBK 编码乱码）
pub fn encode_powershell_utf16le_base64(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let (chunks, rem) = bytes.as_chunks::<3>();
    for c in chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(TABLE[(n & 0x3F) as usize] as char);
    }
    match rem {
        [b0] => {
            let n = (*b0 as u32) << 16;
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [b0, b1] => {
            let n = ((*b0 as u32) << 16) | ((*b1 as u32) << 8);
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

#[cfg(target_os = "windows")]
pub mod win_pos {
    use std::ffi::c_void;
    use std::path::PathBuf;

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct RtlOsVersionInfoW {
        dw_os_version_info_size: u32,
        dw_major_version: u32,
        dw_minor_version: u32,
        dw_build_number: u32,
        dw_platform_id: u32,
        sz_csd_version: [u16; 128],
    }

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOZORDER: u32 = 0x0004;
    const MONITOR_DEFAULTTONULL: u32 = 0;
    const DRIVE_FIXED: u32 = 3;

    // FOLDERID_Desktop {B4BFCC3A-DB2C-424C-B029-7FE99A87C641}
    const FOLDERID_DESKTOP: Guid = Guid {
        data1: 0xB4BF_CC3A,
        data2: 0xDB2C,
        data3: 0x424C,
        data4: [0xB0, 0x29, 0x7F, 0xE9, 0x9A, 0x87, 0xC6, 0x41],
    };
    // FOLDERID_PublicDesktop {C4AA340D-F20F-4863-AFEF-F87EF2E6BA25}
    const FOLDERID_PUBLIC_DESKTOP: Guid = Guid {
        data1: 0xC4AA_340D,
        data2: 0xF20F,
        data3: 0x4863,
        data4: [0xAF, 0xEF, 0xF8, 0x7E, 0xF2, 0xE6, 0xBA, 0x25],
    };
    // FOLDERID_Downloads {374DE290-123F-4565-9164-39C4925E467B}
    const FOLDERID_DOWNLOADS: Guid = Guid {
        data1: 0x374D_E290,
        data2: 0x123F,
        data3: 0x4565,
        data4: [0x91, 0x64, 0x39, 0xC4, 0x92, 0x5E, 0x46, 0x7B],
    };

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> *mut c_void;
        fn EnumWindows(
            lp_enum_func: unsafe extern "system" fn(*mut c_void, isize) -> i32,
            l_param: isize,
        ) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
        fn ShowWindow(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
        fn GetWindowRect(hwnd: *mut c_void, lp_rect: *mut Rect) -> i32;
        fn IsIconic(hwnd: *mut c_void) -> i32;
        fn MonitorFromPoint(pt: Point, dw_flags: u32) -> *mut c_void;
        fn SetWindowPos(
            hwnd: *mut c_void,
            hwnd_insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn WTSGetActiveConsoleSessionId() -> u32;
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
        fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
        fn GetModuleHandleA(lp_module_name: *const i8) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const i8) -> *mut c_void;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHGetKnownFolderPath(
            rfid: *const Guid,
            dw_flags: u32,
            h_token: *mut c_void,
            ppsz_path: *mut *mut u16,
        ) -> i32;
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoTaskMemFree(pv: *mut c_void);
    }

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn GetUserNameW(lp_buffer: *mut u16, pcb_buffer: *mut u32) -> i32;
    }

    /// 获取真实 Windows 构建号（通过 ntdll!RtlGetVersion，不受兼容层版本伪装影响）
    /// Win10: 10240..19045；Win11 21H2: 22000；Win11 22H2+: >= 22621
    pub fn windows_build_number() -> u32 {
        unsafe {
            let hmod = GetModuleHandleA(c"ntdll.dll".as_ptr());
            if hmod.is_null() {
                return 0;
            }
            let proc = GetProcAddress(hmod, c"RtlGetVersion".as_ptr());
            if proc.is_null() {
                return 0;
            }
            type RtlGetVersionFn = unsafe extern "system" fn(*mut RtlOsVersionInfoW) -> i32;
            let func: RtlGetVersionFn = std::mem::transmute(proc);
            let mut info = RtlOsVersionInfoW {
                dw_os_version_info_size: std::mem::size_of::<RtlOsVersionInfoW>() as u32,
                dw_major_version: 0,
                dw_minor_version: 0,
                dw_build_number: 0,
                dw_platform_id: 0,
                sz_csd_version: [0; 128],
            };
            if func(&mut info) == 0 {
                info.dw_build_number
            } else {
                0
            }
        }
    }

    /// 判断指定盘符（如 "D:\\"）是否为本机存在的固定硬盘分区
    pub fn is_fixed_drive_available(root: &str) -> bool {
        let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { GetDriveTypeW(wide.as_ptr()) == DRIVE_FIXED }
    }

    /// 查询指定路径所在磁盘的当前可用空间与总空间（字节）
    pub fn disk_space_for_path(path: &std::path::Path) -> Option<(u64, u64)> {
        // 即使目标子目录尚未创建，提取盘符根（如 D:\）依然可以准确查到剩余空间
        let probe_str = {
            let s = path.display().to_string();
            let bytes = s.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                format!("{}:\\", (bytes[0] as char).to_ascii_uppercase())
            } else {
                s
            }
        };
        let wide: Vec<u16> = probe_str.encode_utf16().chain(std::iter::once(0)).collect();
        let mut avail: u64 = 0;
        let mut total: u64 = 0;
        let mut free: u64 = 0;
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut free) != 0
        };
        if ok {
            Some((avail, total))
        } else {
            None
        }
    }

    /// 通过 Win32 SHGetKnownFolderPath 精准读取已知目录（自动兼容 OneDrive 重定向桌面/自定义下载目录）
    fn query_known_folder(guid: &Guid) -> Option<PathBuf> {
        struct CoTaskMemGuard(*mut u16);
        impl Drop for CoTaskMemGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        CoTaskMemFree(self.0 as *mut c_void);
                    }
                    self.0 = std::ptr::null_mut();
                }
            }
        }

        let mut raw_ptr: *mut u16 = std::ptr::null_mut();
        let hr = unsafe { SHGetKnownFolderPath(guid, 0, std::ptr::null_mut(), &mut raw_ptr) };
        let _guard = CoTaskMemGuard(raw_ptr);
        if hr != 0 || raw_ptr.is_null() {
            return None;
        }
        const MAX_WIN_PATH: usize = 32_768;
        let mut len = 0usize;
        unsafe {
            while len < MAX_WIN_PATH && *raw_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(raw_ptr, len);
            let path = PathBuf::from(String::from_utf16_lossy(slice));
            if path.exists() {
                Some(path)
            } else {
                None
            }
        }
    }

    pub fn known_user_desktop() -> Option<PathBuf> {
        query_known_folder(&FOLDERID_DESKTOP).or_else(|| {
            std::env::var("USERPROFILE")
                .ok()
                .map(|p| PathBuf::from(p).join("Desktop"))
                .filter(|p| p.exists())
        })
    }

    pub fn known_public_desktop() -> Option<PathBuf> {
        query_known_folder(&FOLDERID_PUBLIC_DESKTOP).or_else(|| {
            let pub_dir =
                std::env::var("PUBLIC").unwrap_or_else(|_| r"C:\Users\Public".to_string());
            let p = PathBuf::from(pub_dir).join("Desktop");
            p.exists().then_some(p)
        })
    }

    pub fn known_downloads_dir() -> Option<PathBuf> {
        query_known_folder(&FOLDERID_DOWNLOADS).or_else(|| {
            std::env::var("USERPROFILE")
                .ok()
                .map(|p| PathBuf::from(p).join("Downloads"))
                .filter(|p| p.exists())
        })
    }

    /// 查找并缓存当前进程的主窗口 HWND（按当前 PID 精准校验，杜绝误匹配其它窗口）
    pub fn find_window_handle(title: &str) -> Option<isize> {
        struct SearchState {
            pid: u32,
            found: *mut c_void,
        }
        unsafe extern "system" fn enum_proc(hwnd: *mut c_void, lparam: isize) -> i32 {
            if lparam == 0 {
                return 0;
            }
            let st = &mut *(lparam as *mut SearchState);
            let mut win_pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut win_pid);
            if win_pid == st.pid && IsWindowVisible(hwnd) != 0 {
                let mut r = Rect::default();
                if GetWindowRect(hwnd, &mut r) != 0 && (r.right - r.left) > 200 {
                    st.found = hwnd;
                    return 0;
                }
            }
            1
        }

        let pid = unsafe { GetCurrentProcessId() };
        let mut st = SearchState {
            pid,
            found: std::ptr::null_mut(),
        };
        unsafe {
            let _ = EnumWindows(enum_proc, &mut st as *mut SearchState as isize);
        }
        if !st.found.is_null() {
            return Some(st.found as isize);
        }

        // 兜底按标题查找
        let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) };
        if hwnd.is_null() {
            None
        } else {
            Some(hwnd as isize)
        }
    }

    /// 为 Windows 10 / 11 应用清爽明亮的白天原生标题栏与 Win11 原生圆角
    pub fn apply_daylight_window_chrome(hwnd_val: isize) -> bool {
        let hwnd = hwnd_val as *mut c_void;
        if hwnd.is_null() {
            return false;
        }
        let build = windows_build_number();
        unsafe {
            // 强制启用浅色标题栏（即使系统处于深色模式，也与白天界面保持一体大气）
            let dark_mode: u32 = 0;
            let hr_dark = DwmSetWindowAttribute(
                hwnd,
                20,
                &dark_mode as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            if hr_dark != 0 {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    19,
                    &dark_mode as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                );
            }

            // Windows 11 (build >= 22000)：原生圆角 + 纯白瓷色标题栏融合顶栏 + 深墨标题字
            if build >= 22000 {
                let corner_round: u32 = 2; // DWMWCP_ROUND
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    33,
                    &corner_round as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                );

                // DWMWA_CAPTION_COLOR = 35（COLORREF 0x00BBGGRR = RGB #FFFFFF）
                let caption_color: u32 = 0x00FF_FFFF;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    35,
                    &caption_color as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                );

                // DWMWA_TEXT_COLOR = 36（COLORREF = RGB #0F172A）
                let text_color: u32 = 0x002A_170F;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    36,
                    &text_color as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                );

                // DWMWA_BORDER_COLOR = 34（柔和淡灰边 #CBD5E1）
                let border_color: u32 = 0x00E1_D5CB;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    34,
                    &border_color as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                );
            }
            true
        }
    }

    /// 立即隐藏窗口（用于点击关闭按钮时 0ms 瞬时消失，避免等待 wgpu DX12 销毁造成的卡顿感）
    pub fn hide_window(hwnd_val: isize) {
        let hwnd = hwnd_val as *mut c_void;
        if !hwnd.is_null() {
            unsafe {
                let _ = ShowWindow(hwnd, 0); // SW_HIDE = 0
            }
        }
    }

    /// 获取本窗口当前的真实物理像素左上角坐标（使用缓存 HWND，零堆分配）
    pub fn get_physical_pos(hwnd_val: isize) -> Option<(i32, i32)> {
        let hwnd = hwnd_val as *mut c_void;
        if hwnd.is_null() {
            return None;
        }
        unsafe {
            if IsIconic(hwnd) != 0 {
                return None;
            }
            let mut r = Rect::default();
            if GetWindowRect(hwnd, &mut r) != 0 && r.left > -16000 && r.top > -16000 {
                Some((r.left, r.top))
            } else {
                None
            }
        }
    }

    /// 将本窗口移动到指定的真实物理像素位置（先校验目标点位于有效显示器内）
    pub fn restore_physical_pos(hwnd_val: isize, x: i32, y: i32) -> bool {
        let hwnd = hwnd_val as *mut c_void;
        if hwnd.is_null() {
            return false;
        }
        unsafe {
            let hmon = MonitorFromPoint(
                Point {
                    x: x.saturating_add(60),
                    y: y.saturating_add(40),
                },
                MONITOR_DEFAULTTONULL,
            );
            if hmon.is_null() {
                return false;
            }
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER,
            ) != 0
        }
    }

    /// 获取当前进程运行的 Windows 用户名（优先 GetUserNameW，失败回退 USERNAME 环境变量）
    pub fn current_process_username() -> Option<String> {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let ok = unsafe { GetUserNameW(buf.as_mut_ptr(), &mut len) != 0 };
        if ok && len > 1 {
            let slice_len = (len as usize).saturating_sub(1).min(buf.len());
            if let Some(slice) = buf.get(..slice_len) {
                let s = String::from_utf16_lossy(slice);
                if !s.trim().is_empty() {
                    return Some(s);
                }
            }
        }
        std::env::var("USERNAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
    }

    /// 通过动态加载 wtsapi32.dll 查询当前活动交互桌面会话的登录用户名（不阻塞、无额外静态链接依赖）
    pub fn active_console_username() -> Option<String> {
        const WTS_USER_NAME: u32 = 5;
        type WtsQuerySessionInformationWFn =
            unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut u16, *mut u32) -> i32;
        type WtsFreeMemoryFn = unsafe extern "system" fn(*mut c_void);

        struct WtsDllGuard(*mut c_void);
        impl Drop for WtsDllGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        let _ = FreeLibrary(self.0);
                    }
                    self.0 = std::ptr::null_mut();
                }
            }
        }

        let session_id = unsafe { WTSGetActiveConsoleSessionId() };
        if session_id == u32::MAX {
            return None;
        }
        let dll_path = super::win_system_exe(r"System32\wtsapi32.dll");
        let wide: Vec<u16> = dll_path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let hmod = unsafe { LoadLibraryW(wide.as_ptr()) };
        if hmod.is_null() {
            return None;
        }
        let _dll = WtsDllGuard(hmod);

        let p_query = unsafe { GetProcAddress(hmod, c"WTSQuerySessionInformationW".as_ptr()) };
        let p_free = unsafe { GetProcAddress(hmod, c"WTSFreeMemory".as_ptr()) };
        if p_query.is_null() || p_free.is_null() {
            return None;
        }
        let query_fn: WtsQuerySessionInformationWFn = unsafe { std::mem::transmute(p_query) };
        let free_fn: WtsFreeMemoryFn = unsafe { std::mem::transmute(p_free) };

        struct WtsMemGuard {
            ptr: *mut u16,
            free_fn: WtsFreeMemoryFn,
        }
        impl Drop for WtsMemGuard {
            fn drop(&mut self) {
                if !self.ptr.is_null() {
                    unsafe {
                        (self.free_fn)(self.ptr as *mut c_void);
                    }
                    self.ptr = std::ptr::null_mut();
                }
            }
        }

        let mut buf_ptr: *mut u16 = std::ptr::null_mut();
        let mut bytes_returned: u32 = 0;
        let ok = unsafe {
            query_fn(
                std::ptr::null_mut(),
                session_id,
                WTS_USER_NAME,
                &mut buf_ptr,
                &mut bytes_returned,
            ) != 0
        };
        let _mem_guard = WtsMemGuard {
            ptr: buf_ptr,
            free_fn,
        };
        if !ok || buf_ptr.is_null() {
            return None;
        }
        let result = unsafe {
            let max_u16 = (bytes_returned as usize / 2).min(512);
            let mut len = 0usize;
            while len < max_u16 && *buf_ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(buf_ptr, len);
            String::from_utf16_lossy(slice)
        };
        if result.trim().is_empty() {
            None
        } else {
            Some(result)
        }
    }
}

/// 规范化 PE VersionInfo 或文本中的版本号字符串（剔除 0.0.0.0 / 逗号 / 尾部多余 .0）
pub fn normalize_version_str(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .replace(',', ".")
        .replace(' ', "");
    let stripped = cleaned.trim_start_matches(['v', 'V']);

    // 只截取开头的数字与点号组成的主版本串（例如 "2.3.2+abc" -> "2.3.2"）
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in stripped.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if ch == '.' {
            if cur.is_empty() {
                break;
            }
            parts.push(std::mem::take(&mut cur));
        } else {
            break;
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }

    if parts.len() < 2 || parts.len() > 4 {
        return None;
    }
    // 过滤明显无效的全 0 版本（如 0.0.0.0）
    if parts.iter().all(|p| p.chars().all(|c| c == '0')) {
        return None;
    }
    // 过滤日期/超大数字误识别（比如 20261204）
    if parts[0].len() > 4 {
        return None;
    }
    // 4 段版本若末尾是 .0（如 7.4.4.0），精简为 3 段 7.4.4
    if parts.len() == 4 && parts[3] == "0" {
        parts.pop();
    }

    Some(parts.join("."))
}

/// 从文件名中提取版本号（例如 "BT-Xterm-Setup-0.2.3-x64" -> Some("0.2.3"), "winrarcn-1.5.2sc" -> Some("1.5.2")）
pub fn extract_version_from_name(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            // 要求前面是开头或常见分隔符（- _ 空格 v V (）
            let valid_prev = i == 0
                || matches!(
                    bytes[i - 1] as char,
                    '-' | '_' | ' ' | 'v' | 'V' | '(' | '.'
                )
                || !bytes[i - 1].is_ascii_alphanumeric();
            if valid_prev {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                let candidate = name[start..i].trim_end_matches('.');
                if candidate.contains('.') {
                    if let Some(ver) = normalize_version_str(candidate) {
                        return Some(ver);
                    }
                }
                continue;
            }
        }
        i += 1;
    }
    None
}

fn contains_version_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut start = 0usize;
    while let Some(sub) = haystack.get(start..) {
        let Some(pos) = sub.find(needle) else {
            break;
        };
        let abs = start + pos;
        let end = abs + needle.len();
        let before_ok = abs == 0 || bytes.get(abs - 1).is_none_or(|b| !b.is_ascii_digit());
        let after_ok = bytes.get(end).is_none_or(|b| !b.is_ascii_digit());
        if before_ok && after_ok {
            return true;
        }
        let step = haystack
            .get(abs..)
            .and_then(|s| s.chars().next())
            .map_or(1, char::len_utf8);
        start = abs + step;
    }
    false
}

pub fn stem_contains_version(stem: &str, ver: &str) -> bool {
    let low = stem.to_lowercase();
    let ver_low = ver.to_lowercase();
    if contains_version_boundary(&low, &ver_low) {
        return true;
    }
    // 兼容 4 段 vs 3 段（如 stem 里已有 "1.5.2"，ver 是 "1.5.2.0"）
    let short: Vec<&str> = ver_low.split('.').take(3).collect();
    if short.len() >= 2 && contains_version_boundary(&low, &short.join(".")) {
        return true;
    }
    false
}

pub fn format_bytes_human(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.0} MB", b / MB)
    }
}

/// 将版本号干净地拼接到文件名主干上（若已包含则不重复拼）
pub fn append_version_to_stem(stem: &str, version: Option<&str>) -> String {
    let Some(ver) = version else {
        return stem.to_string();
    };
    if ver.is_empty() || stem_contains_version(stem, ver) {
        return stem.to_string();
    }
    format!("{}-v{}", stem, ver)
}

/// 去掉版本号段得到干净安装目录名（例如 `Telegram-v7.4.4` -> `Telegram`、`Antigravity-x64-v2.35.2` -> `Antigravity-x64`）
pub fn clean_install_name(name: &str) -> String {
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

/// 统一计算软件安装子目录名：先去版本号再过滤非法路径字符，供 ZIP / EXE / MSI 与装后核验全局共用
pub fn install_subdir_name(name: &str) -> String {
    crate::desktop::sanitize_filename(&clean_install_name(name))
}

/// 从 `C:\Users\<Account>\...` 路径中提取用户目录所属账户名（忽略 Public / Default）
fn extract_users_folder_account(path: &std::path::Path) -> Option<String> {
    let mut saw_users = false;
    for comp in path.components() {
        if let std::path::Component::Normal(seg) = comp {
            let s = seg.to_string_lossy();
            if saw_users {
                let low = s.to_ascii_lowercase();
                if matches!(low.as_str(), "public" | "default" | "default user" | "all users") {
                    return None;
                }
                return Some(s.into_owned());
            }
            if s.eq_ignore_ascii_case("users") {
                saw_users = true;
            }
        }
    }
    None
}

/// 评估当前进程运行用户与桌面会话/桌面目录所属用户是否存在明显身份差异（纯逻辑，便于单元测试）
pub fn evaluate_uac_identity_mismatch(
    proc_user: &str,
    console_user: Option<&str>,
    desktop_path: Option<&std::path::Path>,
) -> Option<String> {
    let cur = proc_user.trim();
    if cur.is_empty() {
        return None;
    }
    if let Some(sess) = console_user.map(str::trim).filter(|s| !s.is_empty()) {
        if !cur.eq_ignore_ascii_case(sess) {
            return Some(format!(
                "温和提示：当前进程以用户 [{}] 运行，与当前登录桌面用户 [{}] 不一致（常见于 UAC 切换管理员账号启动）。不影响正常安装，但桌面快捷方式与部分用户配置可能写入管理员目录。",
                cur, sess
            ));
        }
    }
    if let Some(desk_user) = desktop_path.and_then(extract_users_folder_account) {
        if !cur.eq_ignore_ascii_case(&desk_user) {
            return Some(format!(
                "温和提示：当前进程用户 [{}] 与桌面路径所属用户 [{}] 不一致（常见于 UAC 提权或环境变量重定向）。不影响正常安装，请留意快捷方式生成位置。",
                cur, desk_user
            ));
        }
    }
    None
}

/// 启动时检测当前进程用户与交互桌面用户/桌面路径所有者是否存在差异（非阻断，仅温和提醒）
pub fn detect_uac_identity_mismatch() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let proc_user = win_pos::current_process_username()?;
        let console_user = win_pos::active_console_username();
        let desktop_path = win_pos::known_user_desktop();
        evaluate_uac_identity_mismatch(&proc_user, console_user.as_deref(), desktop_path.as_deref())
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// 生成用于「同名软件去重」的规范键：
/// 自动剥离版本号（如 `v2.43.1`、`26.0.0.851`、`导航栏1.0.0`）、副本编号 `(1)`、
/// 架构/打包词（`x64`/`win`/`windows`/`amd64`/`setup`/`desktop`/`portable`/`免安装版` 等）与空白/连字符，
/// 同时保留 `dev`/`beta`/`pro`/`studio` 等产品变体词，避免误合并不同版本线（如 Edge 与 Edge Dev）。
pub fn canonical_dedup_key(raw: &str) -> String {
    // 1. 先移除常见括号后缀：(1)、(2)、(64bit)、(32bit)、(x64)
    let mut cleaned = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '(' {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == ')') {
                let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                let inner_low = inner.trim().to_ascii_lowercase();
                let is_noise_paren = (!inner_low.is_empty()
                    && inner_low.chars().all(|c| c.is_ascii_digit()))
                    || matches!(
                        inner_low.as_str(),
                        "64bit" | "32bit" | "x64" | "x86" | "amd64" | "arm64" | "win64" | "win32"
                    );
                if is_noise_paren {
                    cleaned.push(' ');
                    i += rel_end + 2;
                    continue;
                }
            }
        }
        cleaned.push(chars[i]);
        i += 1;
    }

    // 2. 分词并过滤版本号段与架构/打包修饰词
    let mut kept = String::new();
    for tok in cleaned.split(['-', '_', ' ', '(', ')', '[', ']']) {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            continue;
        }
        // 剥离贴在词尾的版本号（如 VMware17.6 / 导航栏1.0.0 / C闲鱼搬运助手v2.1.9）
        let stripped = strip_trailing_inline_version(trimmed);
        if stripped.is_empty() {
            continue;
        }
        let low = stripped.to_lowercase();
        let ver_candidate = low
            .trim_start_matches('v')
            .trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let is_version_tok = ver_candidate.contains('.')
            && ver_candidate.chars().next().is_some_and(|c| c.is_ascii_digit())
            && ver_candidate
                .chars()
                .all(|c| c.is_ascii_digit() || c == '.');
        if is_version_tok {
            continue;
        }
        let is_noise_tok = matches!(
            low.as_str(),
            "x64"
                | "x86"
                | "win"
                | "win32"
                | "win64"
                | "windows"
                | "amd64"
                | "arm64"
                | "64bit"
                | "32bit"
                | "setup"
                | "installer"
                | "install"
                | "desktop"
                | "portable"
                | "unsigned"
                | "signed"
                | "免安装版"
                | "绿色版"
                | "官方版"
                | "安装包"
        );
        if is_noise_tok {
            continue;
        }
        for ch in low.chars() {
            if ch.is_alphanumeric() {
                kept.push(ch);
            }
        }
    }

    if kept.is_empty() {
        raw.trim().to_lowercase()
    } else {
        kept
    }
}

fn strip_trailing_inline_version(tok: &str) -> &str {
    // 从左往右找最后一个 `v?\d+\.\d+...` 尾部版本段并截断
    let bytes = tok.as_bytes();
    for (idx, _) in tok.char_indices() {
        let rest = &tok[idx..];
        let after_v = rest.strip_prefix(['v', 'V']).unwrap_or(rest);
        let ver_body = after_v.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        let is_ver = ver_body.contains('.')
            && ver_body.chars().next().is_some_and(|c| c.is_ascii_digit())
            && ver_body.chars().all(|c| c.is_ascii_digit() || c == '.');
        if is_ver {
            // 避免把纯数字前缀切空时漏掉前面已有内容；若在开头则整个 token 都是版本号
            if idx == 0 || !bytes[idx - 1].is_ascii_digit() {
                return tok[..idx].trim_end_matches(['.', '-', '_']);
            }
        }
    }
    tok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_version() {
        assert_eq!(normalize_version_str("7.4.4.0"), Some("7.4.4".to_string()));
        assert_eq!(normalize_version_str("v2.3.2+abc"), Some("2.3.2".to_string()));
        assert_eq!(normalize_version_str("0.0.0.0"), None);
        assert_eq!(normalize_version_str("20261226.1"), None);
    }

    #[test]
    fn test_extract_and_append_version() {
        assert_eq!(
            extract_version_from_name("BT-Xterm-Setup-0.2.3-x64"),
            Some("0.2.3".to_string())
        );
        assert_eq!(
            extract_version_from_name("winrarcn-1.5.2sc"),
            Some("1.5.2".to_string())
        );
        assert_eq!(append_version_to_stem("Telegram", Some("7.4.4")), "Telegram-v7.4.4");
        assert_eq!(
            append_version_to_stem("Telegram-v7.4.4", Some("7.4.4.0")),
            "Telegram-v7.4.4"
        );
    }

    #[test]
    fn test_ensure_valid_install_dir_missing_drive() {
        let (dir, changed) = ensure_valid_install_dir("Q:\\NonExistentDrive\\Apps");
        assert!(changed);
        assert!(dir.ends_with("\\Software"));
    }

    #[test]
    fn test_encode_powershell_utf16le_base64() {
        // "hi" -> UTF-16LE [0x68, 0x00, 0x69, 0x00] -> Base64 "aABpAA=="
        assert_eq!(encode_powershell_utf16le_base64("hi"), "aABpAA==");
        assert_eq!(encode_powershell_utf16le_base64(""), "");
    }

    #[test]
    fn test_drive_root_normalization_and_version_boundary() {
        assert_eq!(normalize_drive_root_dir("D:\\"), ("D:\\Software".to_string(), true));
        assert_eq!(normalize_drive_root_dir("e:"), ("E:\\Software".to_string(), true));
        assert_eq!(normalize_drive_root_dir("D:\\Software"), ("D:\\Software".to_string(), false));
        assert_eq!(extract_drive_letter(std::path::Path::new(r"d:\Software")), Some('D'));
        assert_eq!(extract_drive_letter(std::path::Path::new(r"\\?\c:\Temp")), Some('C'));
        assert_eq!(extract_drive_letter(std::path::Path::new("relative/path")), None);

        // 2.1 不得误匹配 2.10 或 12.1
        assert!(!stem_contains_version("MyApp-v2.10", "2.1"));
        assert!(!stem_contains_version("MyApp-v12.1", "2.1"));
        assert!(stem_contains_version("MyApp-v2.1-x64", "2.1"));
        assert!(stem_contains_version("winrarcn-1.5.2sc", "1.5.2.0"));
    }

    #[test]
    fn test_window_state_rejects_nan_zoom() {
        let p = std::env::temp_dir().join("panda-winstate-nan-test.toml");
        let _ = std::fs::write(
            &p,
            "phys_x = 100\nphys_y = 100\nlogical_w = 1000.0\nlogical_h = 700.0\nui_zoom = nan\n",
        );
        assert!(WindowState::load(&p).is_none());
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn test_clean_install_name_and_install_subdir_name() {
        assert_eq!(clean_install_name("Telegram-v7.4.4"), "Telegram");
        assert_eq!(
            clean_install_name("Antigravity-x64-v2.35.2"),
            "Antigravity-x64"
        );
        assert_eq!(
            clean_install_name("BT-Xterm-Setup-0.2.3-x64"),
            "BT-Xterm-Setup-x64"
        );
        assert_eq!(clean_install_name("v1.0.0"), "v1.0.0");
        assert_eq!(install_subdir_name("Telegram-v7.4.4"), "Telegram");
        assert_eq!(install_subdir_name("My:Tool*Name-v2.1.0"), "My_Tool_Name");
    }

    #[test]
    fn test_uac_identity_mismatch_evaluation() {
        let alice_desk = PathBuf::from(r"C:\Users\Alice\Desktop");
        let public_desk = PathBuf::from(r"C:\Users\Public\Desktop");
        assert!(evaluate_uac_identity_mismatch("Alice", Some("Alice"), Some(&alice_desk)).is_none());
        assert!(evaluate_uac_identity_mismatch("alice", Some("ALICE"), Some(&alice_desk)).is_none());
        let msg_sess =
            evaluate_uac_identity_mismatch("AdminUser", Some("Alice"), Some(&alice_desk));
        assert!(msg_sess.is_some());
        assert!(msg_sess.as_deref().is_some_and(|s| s.contains("AdminUser") && s.contains("Alice")));
        let msg_desk = evaluate_uac_identity_mismatch("AdminUser", None, Some(&alice_desk));
        assert!(msg_desk.is_some());
        assert!(evaluate_uac_identity_mismatch("AdminUser", None, Some(&public_desk)).is_none());
    }

    #[test]
    fn test_canonical_dedup_key_merges_duplicates_and_preserves_variants() {
        // Antigravity 三个变体应归为同一个软件
        assert_eq!(canonical_dedup_key("Antigravity-v2.43.1"), "antigravity");
        assert_eq!(canonical_dedup_key("Antigravity-x64 (1)-v2.35.2"), "antigravity");
        assert_eq!(canonical_dedup_key("Antigravity-x64-v2.35.2"), "antigravity");

        // DevEco Studio 原安装包与桌面快捷方式归为同一个软件
        assert_eq!(canonical_dedup_key("DevEco Studio"), "devecostudio");
        assert_eq!(canonical_dedup_key("devecostudio-windows-26.0.0.851"), "devecostudio");

        // geek 三个变体归为同一个软件
        assert_eq!(canonical_dedup_key("geek-v1.4.7.142"), "geek");
        assert_eq!(canonical_dedup_key("geek-v1.6.1.201"), "geek");
        assert_eq!(canonical_dedup_key("geek_1.4.7.142"), "geek");

        // v2rayN exe 与 zip 归为同一个软件
        assert_eq!(canonical_dedup_key("v2rayN-Desktop-Setup-x64-7.24.1"), "v2rayn");

        // 中文与贴尾版本号
        assert_eq!(canonical_dedup_key("VMware17.6(64bit)"), "vmware");
        assert_eq!(canonical_dedup_key("导航栏1.0.0"), "导航栏");
        assert_eq!(canonical_dedup_key("花花与玛丽亚桌宠-0.1.12-x64-免安装版"), "花花与玛丽亚桌宠");

        // 不同产品变体线不得误合并
        assert_ne!(
            canonical_dedup_key("Microsoft Edge"),
            canonical_dedup_key("Microsoft Edge Dev")
        );
    }
}
