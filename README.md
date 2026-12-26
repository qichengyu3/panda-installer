# 🐼 熊猫装机盒 (Panda Installer)

[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](./LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows_10_%7C_11-0078D6.svg)](https://github.com/qichengyu3/panda-installer/releases)
[![Release](https://img.shields.io/badge/Release-v1.0.10-60A5FA.svg)](https://github.com/qichengyu3/panda-installer/releases/latest)
[![Rust](https://img.shields.io/badge/Built_with-Rust_%2B_egui_%2B_wgpu-orange.svg)](https://www.rust-lang.org/)

> **重装电脑不再一个个点安装！** 原生 Rust 编写的 Windows 10 / 11 纯离线一键软件安装器 —— 单文件零依赖、不依赖 WebView2、不依赖 VC++ 运行库、没装显卡驱动的新装系统也能秒开。

---

## 📦 最新版本与安装包下载

| 项目 | 说明 |
| :--- | :--- |
| **最新版本** | **`v1.0.10`**（所见即所得分页提取 + 优先 EXE + 套壳 ZIP 拆包 + 3 线程并发，详见 [CHANGELOG](./docs/CHANGELOG.md)） |
| **直接下载** | 👉 **[前往 Releases 下载：熊猫装机盒-v1.0.10.exe](https://github.com/qichengyu3/panda-installer/releases/latest)** |
| **文件形态** | 单文件便携运行（约 12.6 MB，静态链接 `+crt-static`，开箱即用无需任何运行库） |
| **适用系统** | Windows 10（1809–22H2）与 Windows 11 全版本（含未装显卡驱动的全新重装系统） |

### 📝 v1.0.10 正式版特性一览

| 模块 | 核心能力 | 实际效果 |
| :--- | :--- | :--- |
| ☀️ **极简双色界面** | 纯白画布 + 浅蓝（`#60A5FA`）/ 浅红（`#F87180`）双主色；顶部 `全部 / 可安装 / 已安装` 筛选 + 右上角独立「本地软件提取」大弹窗 + 「重新扫描」分阶段进度与结果汇总弹窗 | 视觉清晰零杂色，主副操作彻底隔离，待机 CPU 零占用 |
| 🚀 **两阶段高稳加速引擎** | **阶段 1**：ZIP 绿色包 1~4 线程并发解压（512 KB 写缓冲 + CP936 GBK 中文文件名兼容）；**阶段 2**：EXE/MSI 严格串行安装（`msi.dll` 动态探测目录属性 + Job Object 进程树回收）；末尾每批 20 个分批建桌面快捷方式 | 彻底消除虚拟机磁盘 I/O 与 Defender 锁竞争导致的 NSIS 退出码 2，停止/跳过干净回收进程树 |
| 🧠 **同盘暂存与去版本号目录** | 套壳 ZIP 优先在目标盘 `.panda-stage` 同盘暂存不爆 C 盘；ZIP/EXE/MSI 统一采用去版本号干净目录名（兼容识别老用户旧版带版本号目录）；绿色包覆盖前原子备份 `.bak_时间戳` | 无需拆包保持 `packages/` 整洁；升级不残留多份旧版目录；失败/取消自动 100% 回滚 |
| 🖥️ **Win10 / 11 深度兼容** | DirectX 12（`wgpu`）+ 系统内置 DX12 WARP 软渲染 + OpenGL（`Glow`）三级自动降级；`PerMonitorV2` 4K/2K/1K 异 DPI 防抖自适应 + 记忆窗口物理位置 | 刚装完未装独显/核显驱动的新系统也能秒开，跨屏拖放不漂移不掉帧 |
| 📊 **空间预警与排查报告** | 实时显示目标盘剩余空间与不足红标预警；重启生效码（3010/1641）单列、非阻断装后核验提醒、UAC 跨账号温和提示；自动输出 `reports\install-report-*.txt` | 提前规避磁盘爆满与无权限报错，故障一键打开报告秒定位 |
| 🛡️ **企业级安全加固** | `.panda-main.txt` 与 CP936 解码后双重路径穿越拦截、ZIP 软链与解压炸弹双限、PowerShell UTF-16LE `-EncodedCommand` 防注入、绝对路径防 PATH/DLL 劫持、盘符根自动归一化 | 通过严格 `clippy -D warnings`（禁用 `unwrap`/`expect`/`panic`）0 警告与 40 项单测 |

---

## 🖼️ 界面预览

![熊猫装机盒界面预览](docs/preview.jpg)

---

## ✨ 核心功能矩阵

| 功能 | 说明 |
| :--- | :--- |
| **纯离线批量装机** | 自动扫描同级 `packages/` 下的 `.exe` / `.msi` / `.zip`（支持一层子文件夹分类），智能识别 Inno Setup / NSIS / InstallShield / Squirrel / WiX Burn / MSI / ZIP 引擎并自动填入静默参数（支持行内自定义修改）。 |
| **统一安装目录** | 默认自动检测首个可写固定盘（`D:\Software` → `E:\Software` → `C:\Software`），支持一键更换，自动拼接 `/DIR=`、`/D=`、`INSTALLDIR=` 或 ZIP 解压目录并创建桌面快捷方式。 |
| **本机已装与版本比对** | 原生 Win32 注册表、安装目录与 OneDrive/系统桌面快捷方式三路毫秒级比对，自动标注 `本机已装同版` / `可升级` / `本机更新（降级风险）`，默认不勾选已装项防止误覆盖。 |
| **本地软件安全提取** | 扫描用户桌面、公共桌面与可选下载目录的原安装包和软件快捷方式（`.lnk`），极速归档（Stored）入库 `packages/` 并补全版本号（`-vX.Y.Z`）；自动剔除聊天记录、登录态与缓存（`tdata`、`User Data`、`WeChat Files`、`Tencent Files`、`GPUCache`、`.log/.dmp/.bak` 等），自带盘符根目录防误打包保护。 |

---

## 🚀 快速使用（新电脑重装装机）

只需将以下两个内容拷到 U 盘或移动硬盘，在新电脑任意位置双击即可一键装机：

```text
任意目录/
├── 熊猫装机盒-v1.0.10.exe    # 本软件单文件主程序
├── packages/                 # 放入你的 .exe / .msi / .zip 安装包（可建子文件夹分类）
└── apps.toml                 # 可选：更改设置或退出时自动保存，记住自定义静默参数与并发数
```

---

## 🛠️ 从源码编译

需要 Rust 工具链（`x86_64-pc-windows-msvc`）：

```powershell
# 运行严格静态检查与单元测试
cargo clippy --all-targets -- -D warnings -D clippy::unwrap_used -D clippy::expect_used -D clippy::panic
cargo test

# 一键编译 Release 并输出带版本号的独立 EXE
.\build-release.ps1
```

---

## 📜 开源协议与署名要求

本项目基于 **[Apache License 2.0](./LICENSE)** 开源，详见 [LICENSE](./LICENSE) 与 [NOTICE](./NOTICE)。

> **使用与二次开发须知（重要）**：  
> 你可以自由使用、学习、修改和分发本项目（包括商业用途），但**任何修改、二次开发或再分发必须保留原版权声明与 `NOTICE` 文件，明确注明原始作者与出处仓库（`https://github.com/qichengyu3/panda-installer`），并说明所做的修改**。
