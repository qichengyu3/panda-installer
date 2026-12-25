use crate::model::{AppItem, InstallStatus, InstallerKind, SavedAppEntry, SavedConfig};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 解析默认安装包目录：优先取 exe 同级的 packages/，不存在则取当前工作目录的 packages/
pub fn resolve_default_packages_dir() -> PathBuf {
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            let candidate = exe_dir.join("packages");
            if candidate.exists() {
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
    items: &[AppItem],
) -> Result<(), String> {
    let cfg = SavedConfig {
        install_dir: install_dir.to_string(),
        apply_install_dir,
        create_desktop_shortcut_for_zip: create_shortcut,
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
    fs::write(config_path, text).map_err(|e| format!("写入配置文件失败: {}", e))?;
    Ok(())
}

/// 扫描指定文件夹下的 .exe / .msi / .zip 文件（支持一层子文件夹作为分类）
pub fn scan_packages_dir(packages_dir: &Path, saved: &SavedConfig, install_dir: &str) -> Vec<AppItem> {
    let mut saved_map: HashMap<String, &SavedAppEntry> = HashMap::new();
    for entry in &saved.apps {
        saved_map.insert(entry.rel_path.clone(), entry);
    }

    let installed_names = collect_installed_app_keywords(install_dir);

    let mut items = Vec::new();
    collect_dir(
        packages_dir,
        packages_dir,
        "默认",
        &saved_map,
        install_dir,
        &installed_names,
        &mut items,
        0,
    );

    // 按分类 + 名称排序
    items.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    items
}

fn collect_dir(
    root: &Path,
    current: &Path,
    category: &str,
    saved_map: &HashMap<String, &SavedAppEntry>,
    install_dir: &str,
    installed_keywords: &[String],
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
                collect_dir(
                    root,
                    &path,
                    &sub_cat,
                    saved_map,
                    install_dir,
                    installed_keywords,
                    out,
                    depth + 1,
                );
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
            .strip_prefix(root)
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

        let (name, silent_args, saved_selected) = if let Some(saved) = saved_map.get(&rel_path) {
            (
                saved.name.clone(),
                saved.silent_args.clone(),
                Some(saved.selected),
            )
        } else {
            (default_name, kind.default_silent_args().to_string(), None)
        };

        let installed_locally = is_app_installed_locally(&name, install_dir, installed_keywords);
        // 新扫描到的软件：如果本机已经装过，默认取消勾选防止重复装
        let selected = saved_selected.unwrap_or(!installed_locally);

        out.push(AppItem {
            rel_path,
            full_path: path,
            name,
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

    // 2. 用户桌面与公共桌面的快捷方式名称
    let mut desktop_dirs = Vec::new();
    if let Ok(up) = std::env::var("USERPROFILE") {
        desktop_dirs.push(PathBuf::from(up).join("Desktop"));
    }
    let pub_dir = std::env::var("PUBLIC").unwrap_or_else(|_| r"C:\Users\Public".to_string());
    desktop_dirs.push(PathBuf::from(pub_dir).join("Desktop"));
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

    // 3. Windows 注册表 Uninstall 列表 DisplayName
    let script = r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$paths = @(
  'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*'
)
Get-ItemProperty $paths -ErrorAction SilentlyContinue |
  Where-Object { $_.DisplayName } |
  ForEach-Object { $_.DisplayName }
"#;
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", script]);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    if let Ok(output) = cmd.output() {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                set.insert(trimmed.to_lowercase());
            }
        }
    }

    set.into_iter().collect()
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
        if matches!(chars[i], '-' | '_' | ' ')
            && (chars[i + 1].is_ascii_digit()
                || (chars[i + 1] == 'v'
                    && i + 2 < chars.len()
                    && chars[i + 2].is_ascii_digit()))
        {
            s = chars[..i].iter().collect();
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
fn detect_installer_kind(path: &Path, ext_lower: &str) -> InstallerKind {
    match ext_lower {
        "msi" => return InstallerKind::Msi,
        "zip" => return InstallerKind::ZipPortable,
        _ => {}
    }

    // 读取前 512KB 和后 256KB 进行特征匹配，兼顾速度与准确率
    let Ok(mut file) = File::open(path) else {
        return InstallerKind::ExeGeneric;
    };

    let mut sample = Vec::new();
    let mut head = vec![0u8; 512 * 1024];
    if let Ok(n) = file.read(&mut head) {
        sample.extend_from_slice(&head[..n]);
    }

    if let Ok(len) = file.metadata().map(|m| m.len()) {
        if len > 512 * 1024 {
            let tail_size = (256 * 1024).min(len - 512 * 1024);
            if file.seek(SeekFrom::End(-(tail_size as i64))).is_ok() {
                let mut tail = vec![0u8; tail_size as usize];
                if let Ok(n) = file.read(&mut tail) {
                    sample.extend_from_slice(&tail[..n]);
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
