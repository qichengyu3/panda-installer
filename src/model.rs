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
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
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
        // 过滤最小化/异常离屏坐标
        if !state.x.is_finite()
            || !state.y.is_finite()
            || state.x < -10000.0
            || state.y < -10000.0
            || state.width < 400.0
            || state.height < 300.0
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
