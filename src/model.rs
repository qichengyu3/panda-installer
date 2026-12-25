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
