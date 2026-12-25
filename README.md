# 熊猫装机盒（win-installer）

基于 Rust + `egui` 开发的 Windows 10/11 原生离线一键装机桌面工具，单文件无 WebView2 依赖，熊猫原色简洁可爱风格。

## 主要功能
- **离线扫描装机**：自动扫描 `packages/` 目录下的 `.exe` / `.msi` / `.zip`（支持子文件夹分类），智能识别 Inno Setup / NSIS / InstallShield / Squirrel / WiX 等静默安装参数。
- **统一安装位置**：支持选择默认安装根目录（如 `D:\Software`），自动为 Inno / NSIS / MSI / ZIP 传入目标安装路径。
- **本机已装检测**：自动比对目标目录、桌面快捷方式与 Windows 卸载注册表，标出「本机已有」避免重复安装。
- **桌面扫描提取**：支持扫描用户桌面、公共桌面与下载目录，将原安装包直接复制/移动到 `packages/`，或将独立软件目录打包为 `.zip` 提取（自动剔除缓存并记录主程序入口 `.panda-main.txt`）。
- **一次提权 + 日志落盘**：Release 版自带 Windows 管理员提权 Manifest 和熊猫原色图标，安装日志自动写入 `install.log`。

## 编译正式版
```powershell
cargo build --release
Copy-Item .\target\release\win-installer.exe .\熊猫装机盒.exe -Force
```
