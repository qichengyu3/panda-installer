# 🐼 熊猫装机盒 (Panda Installer)

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](./LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows_10_%7C_11-0078D6.svg)](https://github.com/qichengyu3/panda-installer/releases)
[![Release](https://img.shields.io/badge/Release-v0.8.0-60A5FA.svg)](https://github.com/qichengyu3/panda-installer/releases/latest)
[![Rust](https://img.shields.io/badge/Built_with-Rust_%2B_egui_%2B_wgpu-orange.svg)](https://www.rust-lang.org/)

> **重装电脑不再一个个点安装！** 原生 Rust 编写的 Windows 10 / 11 纯离线一键软件安装器 —— 单文件零依赖、不依赖 WebView2、不依赖 VC++ 运行库、没装显卡驱动的新装系统也能秒开。

---

## 📦 最新版本说明与安装包下载

### 🔽 直接下载
👉 **[前往 Releases 下载最新版：熊猫装机盒-v0.8.0.exe](https://github.com/qichengyu3/panda-installer/releases/latest)**

- **单文件便携运行**（仅 ~12.6 MB，静态链接 `+crt-static`，开箱即用无需安装运行库）
- **适用系统**：Windows 10（1809–22H2）& Windows 11（全版本，含未装独显/核显驱动的全新系统）

### 📝 v0.8.0 版本更新说明
- **☀️ 极简纯白浅蓝·浅红双色设计**：
  - 全窗纯白通透留白 + 顶部一体化导航与 `全部 / 可安装 / 已安装` 筛选条 + 右上角浅红独立「本地软件提取」大弹窗 + 底部播放器风格悬浮操作条；
  - 新增「重新扫描」分阶段进度加载弹窗与扫描结果汇总卡片（展示共发现/可安装/已安装数量、变化明细与耗时）；
  - 全部按钮与状态标签统一收束为**浅蓝色（`#60A5FA`）**与**浅红色（`#F87180`）**双主色调，克制干净、层次分明，待机 CPU 零占用。
- **🚀 双通道混合多线程加速引擎**：
  - ZIP 绿色包开启 **1~4 线程并发解压**（默认 2 线程，顶部胶囊一键切换），配合 512 KB 写缓冲；
  - EXE / MSI 安装包在独立串行通道中与 ZIP 池**同时并行推进**，彻底杜绝 Windows `msiexec` 退出码 `1618` 全局锁冲突；
  - 全部 ZIP 解压结束后仅调用 **1 次** PowerShell 批量创建桌面快捷方式，虚拟机环境立省 20~40 秒。
- **🧠 智能识别「ZIP 套壳安装包」**：
  - 无需手动拆包，`packages/` 保持统一 `.zip` 存放；若 ZIP 内仅包着单个 `Setup.exe` / `.msi`，自动转入临时暂存目录并走串行安装流程，安装完毕自动清理暂存文件，绝不把安装向导错建到桌面上。
- **🖥️ Windows 10 & 11 深度兼容**：
  - 内置 DirectX 12 (`wgpu`) + Windows 内置 **DX12 WARP 软渲染** + OpenGL 三级自适应引擎，刚重装完没装显卡驱动的 Win10 / Win11 也能秒开；
  - 适配 Win11 纯白标题栏与 Win10 浅色外观，统一主题配色杜绝输入框发白与拖动掉帧；
  - `PerMonitorV2` 多屏异 DPI（4K / 2K / 1K）防抖自适应 + 记忆上次关闭前显示器物理位置。
- **📊 磁盘空间预警与独立排查报告**：
  - 顶部实时显示目标盘剩余空间并在空间不足时标红预警；真实探测盘符写权限，自动跳过只读盘/不存在的 D 盘；
  - 失败项直接在卡片和完成弹窗中展示中文原因，并在 `reports\install-report-YYYYMMDD-HHMMSS.txt` 生成独立排查报告（支持一键打开）。
- **🛡️ 企业级安全加固**：
  - 修复 `.panda-main.txt` 路径穿越校验、ZIP 软链与 ZIP 炸弹防护、PowerShell UTF-16LE `-EncodedCommand` 防注入、系统工具绝对路径防 PATH 劫持、并发 ZIP 目录互斥锁、按项精准跳过与全屏模态隔离，通过 `cargo clippy -D warnings`（禁止 `unwrap`/`expect`/`panic`）0 警告与 22 项单元测试。

---

## 🖼️ 界面预览

![熊猫装机盒界面预览](docs/preview.jpg)

---

## ✨ 核心功能

- **纯离线批量装机**：自动扫描同级 `packages/` 文件夹下的 `.exe` / `.msi` / `.zip`（支持一层子文件夹自动分类），智能识别 **Inno Setup / NSIS / InstallShield / Squirrel / WiX Burn / MSI / ZIP** 安装引擎并自动填入静默参数（支持行内自定义修改）。
- **统一安装目录**：支持自选安装根目录（默认自动检测本机可写盘符 `D:\Software` → `E:\Software` → `C:\Software`），自动拼接 `/DIR=`、`/D=`、`INSTALLDIR=` 或 ZIP 解压目录并创建桌面快捷方式。
- **本机已装智能检测**：通过原生 Win32 注册表、目标目录与 OneDrive/系统桌面快捷方式毫秒级比对，自动标出「本机已有」并默认取消勾选防重复安装。
- **桌面软件扫描与隐私安全提取**：
  - 扫描用户桌面、公共桌面与可选下载目录的原安装包和软件快捷方式（`.lnk`），一键收集到 `packages/` 并自动补全版本号文件名（`-vX.Y.Z`）；
  - 极速归档（Stored）跑满 SSD 速度，**自动排除聊天记录、登录态与缓存**（`tdata`、`User Data`、`WeChat Files`、`Tencent Files`、`GPUCache`、`logs`、`.log/.dmp/.bak` 等），自带盘符根目录防误打包保护。

---

## 🚀 快速使用（新电脑重装装机）

只需将以下两个内容拷到 U 盘或移动硬盘，在新电脑任意位置双击即可一键装机：

```text
任意目录/
├── 熊猫装机盒-v0.8.0.exe     # 本软件单文件主程序
├── packages/                 # 放入你的 .exe / .msi / .zip 安装包（可建子文件夹分类）
└── apps.toml                 # 可选：更改设置或退出时自动保存，记住自定义静默参数与并发数
```

---

## 🛠️ 从源码编译

需要 Rust 工具链（`x86_64-pc-windows-msvc`）：

```powershell
# 运行严格静态检查与单元测试
cargo clippy --all-targets -- -D warnings
cargo test

# 一键编译 Release 并输出带版本号的独立 EXE
.\build-release.ps1
```

---

## 📜 开源协议与署名要求

本项目基于 **[Apache License 2.0](./LICENSE)** 开源，详见 [LICENSE](./LICENSE) 与 [NOTICE](./NOTICE)。

> **使用与二次开发须知（重要）**：  
> 你可以自由使用、学习、修改和分发本项目（包括商业用途），但**任何修改、二次开发或再分发必须保留原版权声明与 `NOTICE` 文件，明确注明原始作者与出处仓库（`https://github.com/qichengyu3/panda-installer`），并说明所做的修改**。
