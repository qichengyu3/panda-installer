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
    Failed(String),
    Skipped,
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
    #[serde(default)]
    pub apps: Vec<SavedAppEntry>,
}

fn default_install_dir() -> String {
    "D:\\Software".to_string()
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
    0.92
}

impl WindowState {
    pub fn load(path: &std::path::Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let state: Self = toml::from_str(&text).ok()?;
        if state.phys_x < -16000
            || state.phys_y < -16000
            || !state.logical_w.is_finite()
            || !state.logical_h.is_finite()
            || state.logical_w < 400.0
            || state.logical_h < 300.0
        {
            return None;
        }
        Some(state)
    }

    pub fn save(&self, path: &std::path::Path) {
        if let Ok(text) = toml::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

#[cfg(target_os = "windows")]
pub mod win_pos {
    use std::ffi::c_void;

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

    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const MONITOR_DEFAULTTONULL: u32 = 0;
    const MONITOR_DEFAULTTONEAREST: u32 = 2;

    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> *mut c_void;
        fn GetWindowRect(hwnd: *mut c_void, lp_rect: *mut Rect) -> i32;
        fn IsIconic(hwnd: *mut c_void) -> i32;
        fn MonitorFromPoint(pt: Point, dw_flags: u32) -> *mut c_void;
        fn MonitorFromWindow(hwnd: *mut c_void, dw_flags: u32) -> *mut c_void;
        fn GetMonitorInfoW(h_monitor: *mut c_void, lpmi: *mut MonitorInfo) -> i32;
        fn GetDpiForWindow(hwnd: *mut c_void) -> u32;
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

    /// 获取当前窗口所在显示器的真实 DPI（96=100%, 144=150%, 192=200%）
    pub fn get_window_dpi(title: &str) -> Option<u32> {
        let hwnd = find_app_hwnd(title);
        if hwnd.is_null() {
            return None;
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi >= 72 {
            Some(dpi)
        } else {
            None
        }
    }

    /// 跨不同 DPI 显示器拖动后，按目标屏幕真实 DPI 重新校准物理窗口尺寸并限制不超出当前屏幕工作区
    pub fn fit_window_to_current_monitor(
        title: &str,
        logical_w: f32,
        logical_h: f32,
    ) -> bool {
        let hwnd = find_app_hwnd(title);
        if hwnd.is_null() {
            return false;
        }
        unsafe {
            if IsIconic(hwnd) != 0 {
                return false;
            }
            let dpi = GetDpiForWindow(hwnd).max(96) as f32;
            let scale = dpi / 96.0;

            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if hmon.is_null() {
                return false;
            }
            let mut mi = MonitorInfo {
                cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                rc_monitor: Rect::default(),
                rc_work: Rect::default(),
                dw_flags: 0,
            };
            if GetMonitorInfoW(hmon, &mut mi) == 0 {
                return false;
            }

            let work_w = (mi.rc_work.right - mi.rc_work.left).max(640);
            let work_h = (mi.rc_work.bottom - mi.rc_work.top).max(460);

            let max_w = ((work_w as f32) * 0.90) as i32;
            let max_h = ((work_h as f32) * 0.88) as i32;

            let target_w = ((logical_w * scale).round() as i32).clamp(640, max_w.max(640));
            let target_h = ((logical_h * scale).round() as i32).clamp(460, max_h.max(460));

            let mut cur = Rect::default();
            if GetWindowRect(hwnd, &mut cur) == 0 {
                return false;
            }

            let new_x = cur
                .left
                .clamp(mi.rc_work.left, (mi.rc_work.right - target_w).max(mi.rc_work.left));
            let new_y = cur
                .top
                .clamp(mi.rc_work.top, (mi.rc_work.bottom - target_h).max(mi.rc_work.top));

            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                new_x,
                new_y,
                target_w,
                target_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            ) != 0
        }
    }

    #[repr(C)]
    struct Margins {
        cx_left_width: i32,
        cx_right_width: i32,
        cy_top_height: i32,
        cy_bottom_height: i32,
    }

    #[repr(C)]
    struct AccentPolicy {
        accent_state: u32,
        accent_flags: u32,
        gradient_color: u32,
        animation_id: u32,
    }

    #[repr(C)]
    struct WindowCompositionAttribData {
        attrib: u32,
        pv_data: *mut c_void,
        cb_data: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleA(lp_module_name: *const u8) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *mut c_void;
    }

    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmExtendFrameIntoClientArea(hwnd: *mut c_void, p_mar_inset: *const Margins) -> i32;
        fn DwmSetWindowAttribute(
            hwnd: *mut c_void,
            dw_attribute: u32,
            pv_attribute: *const c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    /// 开启 Windows 11 暗色原生 Acrylic 毛玻璃（兼容 Win10 降级）+ 深色标题栏
    pub fn apply_gemini_frosted_glass(title: &str) -> bool {
        let hwnd = find_app_hwnd(title);
        if hwnd.is_null() {
            return false;
        }
        unsafe {
            // 1. 深色标题栏（DWMWA_USE_IMMERSIVE_DARK_MODE = 20, value = 1）
            let dark_mode: u32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                20,
                &dark_mode as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );

            // 2. 将毛玻璃材质铺满整个客户区
            let margins = Margins {
                cx_left_width: -1,
                cx_right_width: -1,
                cy_top_height: -1,
                cy_bottom_height: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            // 3. Windows 11 原生 Acrylic 毛玻璃（DWMSBT_TRANSIENTWINDOW = 3）
            let backdrop_acrylic: u32 = 3;
            let hr = DwmSetWindowAttribute(
                hwnd,
                38,
                &backdrop_acrylic as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );

            // 4. Win10 兜底：动态加载 SetWindowCompositionAttribute
            if hr != 0 {
                let hmod = GetModuleHandleA(b"user32.dll\0".as_ptr());
                if !hmod.is_null() {
                    let proc = GetProcAddress(hmod, b"SetWindowCompositionAttribute\0".as_ptr());
                    if !proc.is_null() {
                        type SetWcaFn = unsafe extern "system" fn(
                            *mut c_void,
                            *mut WindowCompositionAttribData,
                        ) -> i32;
                        let func: SetWcaFn = std::mem::transmute(proc);
                        let mut policy = AccentPolicy {
                            accent_state: 4,
                            accent_flags: 2,
                            gradient_color: 0x7020_1F1E,
                            animation_id: 0,
                        };
                        let mut data = WindowCompositionAttribData {
                            attrib: 19,
                            pv_data: &mut policy as *mut AccentPolicy as *mut c_void,
                            cb_data: std::mem::size_of::<AccentPolicy>(),
                        };
                        let _ = func(hwnd, &mut data);
                    }
                }
            }
            true
        }
    }

    fn find_app_hwnd(title: &str) -> *mut c_void {
        let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) }
    }

    /// 获取本窗口当前的真实物理像素左上角坐标（最小化时返回 None）
    pub fn get_physical_pos(title: &str) -> Option<(i32, i32)> {
        let hwnd = find_app_hwnd(title);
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
    pub fn restore_physical_pos(title: &str, x: i32, y: i32) -> bool {
        let hwnd = find_app_hwnd(title);
        if hwnd.is_null() {
            return false;
        }
        unsafe {
            // 校验目标窗口左上角偏内 (x+60, y+40) 确实落在当前已连接的某块显示器上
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

pub fn stem_contains_version(stem: &str, ver: &str) -> bool {
    let low = stem.to_lowercase();
    let ver_low = ver.to_lowercase();
    if low.contains(&ver_low) {
        return true;
    }
    // 兼容 4 段 vs 3 段（如 stem 里已有 "1.5.2"，ver 是 "1.5.2.0"）
    let short: Vec<&str> = ver_low.split('.').take(3).collect();
    if short.len() >= 2 && low.contains(&short.join(".")) {
        return true;
    }
    false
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
