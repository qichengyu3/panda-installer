# 熊猫装机盒 (Panda Installer) 开发与变更日志

本文件记录各版本的真实修改内容、根因分析、审查结论与待办路线图，便于版本回溯以及后续 AI 会话快速接手上下文。

---

## v1.0.10（提取弹窗严格所见即所得，杜绝跨标签残留勾选）

- **严格按当前筛选标签提取（`src/ui/extract_modal.rs` / `src/ui.rs`）**：点击「全部选择 / 未提取 / 全部不选」自动清除其它隐藏标签页的残留勾选，且底部计数与「提取到软件包」严格只处理当前筛选可见的已勾选项；切到「原安装包 (20)」只会提取这 20 个，绝不再把隐藏的桌面软件一并带出。

---

## v1.0.9（强制优先 EXE 原安装包 + 套壳 ZIP 自动抽出 EXE）

- **同名去重强制优先 `.exe` / `.msi`（`src/desktop.rs` / `src/scanner.rs`）**：无论是主装机列表还是桌面提取列表，同一软件同时存在 `.exe`/`.msi` 与 `.zip`（如 `v2rayN`、`geek`）时，强制优先保留 `.exe`/`.msi`，同类再保留最新修改的那 1 份。
- **套壳 ZIP 入库自动抽出内部 `.exe` / `.msi`（`src/desktop.rs`）**：提取原安装包 `.zip` 时，若检测到内部仅含 1 个 `.exe`/`.msi` 且不含 `.dll`/`.pak`/`.asar`/`.panda-main.txt`（如 `devecostudio-windows-26.0.0.851.zip`、`v2rayN.zip`），直接流式抽出内部 `.exe`/`.msi` 存入 `packages/`，不再多套一层 `.zip`；含 `.dll` 的绿色便携包保持原样。
- **跳过后台服务锁文件（`src/desktop.rs`）**：`should_skip_junk_file` 新增跳过 `.lock` / `.lck` / `.pid`，避免 MuMu 模拟器等后台运行锁文件阻断打包。

---

## v1.0.8（启用 ZIP64 大文件支持）

- **修复 >4 GB 大包写入报错 `Large file option has not been set`（`src/desktop.rs`）**：为 `pack_dir_to_zip` 与 `pack_single_exe_to_zip` 的 `SimpleFileOptions` 启用 `.large_file(true)`（ZIP64 格式），解决打包含超大镜像/组件（如腾讯应用宝等 >4 GB 目录）时的 ZIP32 4 GB 上限报错。

---

## v1.0.7（主列表与桌面提取同名软件自动去重）

- **统一规范名去重算法（`src/model.rs` `canonical_dedup_key`）**：自动剥离版本号、`x64`/`win`/`windows`/`setup`/`desktop`/`portable`/`免安装版` 及 `(1)`/`(64bit)` 等修饰词，保留 `Dev`/`Beta`/`Pro` 等产品变体线（避免误合并 Edge 与 Edge Dev）。
- **主装机列表扫描自动去重（`src/scanner.rs`）**：若 `packages/` 中存在同一软件的多版本或重复包（如 `Antigravity`、`geek`、`v2rayN`），列表仅加载**最后添加/修改时间最新**的那 1 份，不误删用户硬盘文件。
- **桌面提取扫描自动去重（`src/desktop.rs`）**：同一软件同时存在官方原安装包（`PKG`）与桌面快捷方式（`LNK`）时，仅加载官方原安装包（如 `DevEco Studio`）；同类重复原包仅保留最后添加/修改的那 1 份。

---

## v1.0.6（3 线程并发提取打包 + 自动去重优先原安装包）

- **3 线程并发提取/打包（`src/desktop.rs` / `src/ui/extract_modal.rs`）**：提取队列升级为多线程并发池（默认 **3 线程**，顶部支持 `1~4 线程` 一键切换），配合同名输出文件互斥锁与共享停止标志，显著提速 Deflate 6 级压缩打包。
- **「未提取」自动去重、优先官方原安装包（`src/desktop.rs` / `src/ui/extract_modal.rs`）**：当桌面/下载目录已扫描到某软件的官方原安装包时，点击「未提取」自动只勾原安装包并跳过其重复的 `LNK` 快捷方式目录（如 DevEco Studio），无需用户手动取消勾选。

---

## v1.0.5（桌面提取体验精修与误报修复）

- **快捷选择精简为「全部选择 / 未提取 / 全部不选」（`src/ui/extract_modal.rs`）**：点「全部选择」全选当前可见全部项目、点「未提取」精准勾选 `packages/` 中尚不存在的全部项目，不再自作主张漏选任何条目。
- **修复「目录超过 1.2 GB」误报（`src/desktop.rs`）**：仅在真实扫描体积 ≥ 1.2 GB 时提示，不再因 Electron/Node 软件小文件数超过 1500 个而误报。
- **放宽单包熔断上限至 6 GiB（`src/desktop.rs`）**：允许 DevEco Studio 等大型软件正常打包，同时依然拦截 Steam 几十 GB 游戏库。

---

## v1.0.4（桌面提取全面防呆与磁盘保护）

- **排除游戏库、AI 模型与平台大目录（`src/desktop.rs`）**：`should_skip_cache_dir` 新增跳过 `steamapps`、`depotcache`、`appcache`、`workshop`、`downloading`、`package`、`htmlcache`、`wegameapps`、`rail_apps`、`epic games`、`games`、`mods`、`saves`、`replays`、`recordings`、`virtual machines`、`models`、`checkpoints`、`huggingface`、`.ollama`、`.git` 等目录，彻底防止打包 Steam / 本地 AI 工具时把几十 GB 游戏或大模型权重一并打入 ZIP。
- **2 GB 单包体积安全熔断（`src/desktop.rs`）**：`pack_dir_to_zip` 增加 `MAX_PACK_DIR_BYTES = 2 GiB` 硬熔断；一旦过滤后目录仍超过 2 GB，立即中止打包、删除 `.part` 半成品并给出明确提示。
- **提取前目标盘空间预检 + 防递归打包 + 安全原子替换（`src/desktop.rs`）**：逐项提取前预检 `packages/` 所在盘剩余空间（同盘移动自动豁免）；跳过包含输出目录的递归路径与 `.part` 文件；落盘重命名新增 3 次 × 120ms 重试防杀软占锁。
- **「全选可提」自动跳过超大目录（`src/ui/extract_modal.rs`）**：一键全选自动跳过超过 1.2 GB 的大型目录并弹出 Toast 提示，避免误勾大型客户端/IDE，确需打包时可手动单独勾选。
- **修复桌面提取重扫仍按旧缓存误判「已有」（`src/ui.rs`）**：桌面扫描改为直接实时读取 `packages/` 磁盘文件列表（含一层分类子目录），并在主界面重扫完成后同步刷新提取弹窗的「已有 / 可提取」状态；手动删除本地软件包后重扫即可立刻恢复为「可提取」。
- **默认优先提取原安装包 + 省空间高压缩（`src/ui.rs` / `src/desktop.rs`）**：提取弹窗默认开启「含下载目录」、默认定位「原安装包」标签、默认启用「省空间压缩（Deflate 6 级，自动跳过已压缩媒体/归档）」；若桌面/下载已有同名原安装包，对应快捷方式项自动提示优先提取原包。

---

## v1.0.3（两阶段高稳调度 + Batch 1B 全部落地）

**基线提交**：`a7e0da1`（`feat(v1.0.2): Batch 1A stability fixes, 2MB engine probe, and runner/ui modularization`）

### 1. 两阶段安装调度与同盘暂存（RCA 根治方案）
- **两阶段调度（`src/runner.rs`）**：将原先 ZIP 并发解压与 EXE/MSI 并行跑的模式升级为**阶段 1（ZIP 并发解压池全部完成）→ 阶段 2（EXE/MSI 串行安装 + ZIP 套壳安装包）→ 阶段 3（每批 20 个分批建快捷方式）**，彻底避免低配虚拟机磁盘 I/O 与 Defender 实时锁文件冲突导致的 NSIS 退出码 2。
- **同盘 `.panda-stage` 暂存目录（`src/runner/zip_engine.rs`）**：套壳 ZIP 优先解压到目标安装目录内部的 `.panda-stage/<pid>-<seq>`（与目标安装盘同盘，不爆 C 盘 `%TEMP%`）；仅当目标目录为空或不可写时才安全回退 `%TEMP%\panda-installer-stage`，任务结束/中止自动清理子目录与空的 `.panda-stage`。

### 2. Batch 1B 五项企业级增强全部落地
- **P0-5 全局安装目录去版本号 + 旧目录兼容（`src/model.rs` / `src/scanner.rs` / `src/runner/`）**：ZIP 绿色包、EXE（`/DIR=`、`/D=`）、MSI 与装后核验统一采用 `install_subdir_name`（去除版本号段，如 `Telegram-v7.4.4` → `Telegram`）；`src/scanner.rs` 保留对老用户已有带版本号目录（如 `D:\Software\Telegram-v7.4.4`）的兼容识别，并忽略 `.panda-stage`。
- **P0-3 Win32 Job Object 进程树回收（`src/runner/win_job.rs` / `src/runner/exe_msi.rs`）**：为同完整性级别直接子进程挂载带 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 RAII `WinJobObject`，点击停止/跳过时干净回收整棵直接子进程树；对 UAC 提权与 `msiexec` 服务端安装如实记录无法强制中断提示。
- **GBK ZIP 文件名兼容（方案 B，`src/runner/zip_engine.rs`）**：新增共享函数 `decode_zip_entry_path`，对非 UTF-8 ZIP 条目显式调用 Win32 `MultiByteToWideChar(936, MB_ERR_INVALID_CHARS, ...)`（严格 CP936，不依赖系统 `CP_ACP`）解码，并在解码后强制执行 NUL / 绝对路径 / UNC / 盘符前缀 / `..` / ADS 冒号路径穿越拦截；预检与解压共用同一校验入口。
- **MSI 目录属性动态探测（方案 A，`src/runner/msi_probe.rs` / `src/runner/exe_msi.rs`）**：通过 `System32\msi.dll` 绝对路径动态加载并查询 MSI `Property` 表，按 `INSTALLDIR` → `INSTALLFOLDER` → `APPLICATIONFOLDER` → `APPDIR` → `INSTALLLOCATION` 优先级自动匹配目录属性；`DllGuard` 与 `MsiHandle` RAII 保证 100% `MsiCloseHandle` / `FreeLibrary` 释放，探测失败或未命中时安全回退不传目录参数。
- **UAC 身份差异温和提醒（`src/model.rs` / `src/ui.rs` / `src/ui/main_view.rs`）**：启动时检测当前进程用户与交互桌面路径所有者是否跨账号不一致，存在差异时仅记录温和日志与非阻断提醒，不阻塞装机流程。

### 3. 发布前企业级终审与收尾打磨
- **Win32 FFI 与内存/句柄安全加固**：
  - `src/scanner.rs`：`VerQueryValueW` 返回指针增加缓冲区边界校验并改用 `ptr::read_unaligned` / 小端字节重组消除潜在未对齐引用 UB；`RegEnumKeyExW` 遇 `ERROR_MORE_DATA (234)` 跳过超长子键不中断枚举，且对切片长度与 NUL 终止做显式钳位。
  - `src/model.rs`：`SHGetKnownFolderPath` 与 `WTSQuerySessionInformationW` 改为 RAII 守卫释放（覆盖非零错误码但返回非空指针路径）；`EnumWindows` 回调增补 `lparam == 0` 判空防线。
  - `src/runner/msi_probe.rs`：新增 `MsiViewGuard` RAII 确保 `MsiViewClose` 在所有返回路径上先于 `MsiCloseHandle` 执行；`msi.dll` 回退加载改为 `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` 杜绝当前目录 DLL 劫持；`MsiRecordGetStringW` 截断嵌入 NUL。
- **按 `InstallerKind` 细分退出码解释（`src/runner/report.rs` / `src/runner/exe_msi.rs`）**：精准区分 NSIS（1/2）、Inno Setup（1/2/3/4/5/6/7/8）、MSI（1602/1603/1618/1619/1625/1638/3010/1641）与通用 EXE 退出码语义；Inno Setup 退出码 2 不再无意义重试，且重试前 3 秒冷却拆分为 100ms 步进即时响应「停止」与「跳过」。
- **双盘空间预检与排查报告增强（`src/runner.rs` / `src/runner/report.rs`）**：新增 `%TEMP%` 跨盘空间预警（当 `%TEMP%` 与目标盘不同且剩余空间小于 `2×包体积 + 128 MB` 时写入明确预警日志），并在排查报告头附带 `%TEMP%` 盘安装前后剩余空间；套壳 ZIP 阶段 2 同步纳入空间预检。
- **暂存清理重试与 UI 轮询加固（`src/runner/zip_engine.rs` / `src/runner.rs` / `src/ui.rs`）**：`cleanup_stage_dir` 增加 5 次×120ms 防锁重试与批次末尾空 `.panda-stage` 清扫；移除 `src/runner.rs` 无用 `#[allow(unused_imports)]`；`pkg_scan_rx` / `desktop_scan_rx` 补全 `TryRecvError::Disconnected` 恢复保护；手选盘符根目录自动经 `normalize_drive_root_dir` 归一化。

---

## v1.0.2（Batch 1A 稳定性、引擎识别与容错加固）

**基线提交**：`f6205d6`（`chore: snapshot uncommitted v1.0.2 retry baseline before 1A fixes`）

### 1. 安装引擎识别与本机已装索引 (`src/scanner.rs`)
- **扩容安装引擎采样窗口**：`detect_installer_kind` 采样范围从 `256 KB + 64 KB` 扩大至 **`HEAD_CAP = 2 MB` + `TAIL_CAP = 256 KB`**，并新增 **`JR.Inno.Setup`** 特征签名，解决大体积 Inno Setup / NSIS 安装包（如 83.7 MB 的 `v2rayN-Desktop-Setup-x64-7.24.1.exe`）因特征字节靠后而被误判为 `ExeGeneric` 的问题。
- **消除扫描期双份内存分配与短读隐患**：改用 `file.by_ref().take(HEAD_CAP as u64).read_to_end(&mut sample)`，省去 2 MB 临时 `chunk` 缓冲与重复 `memcpy`，同时避免 `File::read` 单次短读漏读头部。
- **收紧本机安装目录已装判定**：`collect_installed_index` 扫描安装目录一级子目录时，新增 `find_shallow_exe`（最多向下 2 层），要求目录内必须存在至少一个 `.exe` 文件才视为已安装软件（不依赖 `.panda-main.txt`，因为该标记在解压完成后即被清理），排除 `*.bak_*` 备份目录与纯资料文件夹误判。

### 2. 安装执行引擎与容错 (`src/runner.rs`)
- **结构化退出码（P0-2）**：将 `InstallOutcome::Failed(String)` 重构为 `InstallOutcome::Failed { code: Option<i32>, msg: String }`，并提供 `ok()`、`failed_msg()`、`failed_code()` 构造器，彻底移除脆弱的中文字符串反解析函数 `parse_exit_code`。
- **提权重试保留安装目录（P0-1）**：抽取 `compute_exe_dir_args(item, install_dir, apply_install_dir)` 供 `install_exe` 与 `install_exe_with_retry` 共用，修复退出码 5 触发 UAC 重试时丢失 `/DIR=` 或 `/D=` 参数的问题。
- **Inno Setup 退出码 5 语义修正**：Inno Setup 的退出码 5 表示安装过程被中止/取消，不再盲目触发 UAC 提权重试，直接返回明确中文原因。
- **重启生效码单列（3010 / 1641）**：`wait_child` 将 Windows 重启生效退出码 `3010` / `1641` 识别为 `InstallOutcome::Success { reboot_required: true, warning: None }`，不再误判为失败，并透传至 UI 完成弹窗与排查报告。
- **非阻断式装后核验（P0-4 折中方案）**：新增 `attach_post_install_warning` 与 `has_matching_desktop_shortcut`；对 EXE/MSI 返回成功但未在目标目录或桌面发现对应落盘结果的条目，**不改判失败**，而是挂接“未检测到安装结果”提醒并写入排查报告。
- **分批创建桌面快捷方式**：`create_desktop_shortcuts_batch` 按每批 20 个 (`entries.chunks(20)`) 分批调用 PowerShell，避开大批量安装 ZIP（>50 个）时触发 Windows `CreateProcessW` 32,767 字符命令行上限。
- **文案纠错**：修复 `explain_exit_code(2)` 中的错别字 `"安装脑本"` → `"安装脚本"`。
- **排查报告增强**：`write_troubleshooting_report` 新增「需要重启后生效的项目」与「安装后核验提醒（未判定失败）」独立区块。

### 3. 数据模型与边界加固 (`src/model.rs`)
- **新增安装状态**：`InstallStatus` 新增 `SuccessRebootRequired` 与 `SuccessWithWarning(String)`。
- **盘符根目录归一化（P0-7）**：新增 `normalize_drive_root_dir`，`ensure_valid_install_dir` 自动将裸盘符根目录（如 `D:\`、`E:`）归一化为 `D:\Software` / `E:\Software`，防止软件直接铺满盘符根目录。
- **窗口缩放合法性校验**：`WindowState::load` 校验 `state.ui_zoom.is_finite()`，防止手工改坏配置产生 `NaN`/`inf` 导致 UI 异常。
- **版本号词边界与 UTF-8 安全**：`stem_contains_version` 新增 `contains_version_boundary`，前后要求非 ASCII 数字边界（`2.1` 不再误匹配 `2.10` 或 `12.1`），并使用 `get()` + `char::len_utf8()` 步进杜绝任何切片 panic。

### 4. 界面交互与异常恢复 (`src/ui.rs`)
- **完成弹窗动态高度与防裁切**：`CompletionModal` 根据失败项数量与是否含需重启项动态计算弹窗高度与 `ScrollArea` 高度；3 条失败项完整展示零裁切，超过 3 条时强制显示滚动条（`ScrollBarVisibility::AlwaysVisible`）；新增需重启项蓝色提示条。
- **后台线程异常断开保护**：`worker` 与 `extract_worker` 轮询显式处理 `mpsc::TryRecvError::Disconnected`，自动清空句柄、写入异常日志并弹出 Toast，防止后台线程意外退出导致 `is_busy()` 永久为真、窗口无法关闭死锁。
- **新状态行内展示**：列表行完整支持 `SuccessRebootRequired`（浅蓝“需重启”）与 `SuccessWithWarning`（浅红/提醒悬停提示）。

### 5. 全面代码审查结论（业务 / 性能 / 多线程 / 内存与句柄）
- **Win32 FFI 与句柄安全**：审查全部 33 处 `unsafe` 调用；`RegOpenKeyExW` / `RegCloseKey`（`scanner.rs`）、`SHGetKnownFolderPath` / `CoTaskMemFree`（`model.rs`）、`GetFileVersionInfoW` / `VerQueryValueW`（栈/Vec 缓冲）均配对释放，无句柄泄漏。
- **内存与 UI 资源**：`panda_avatar` 纹理仅在初始化时 `load_texture` 一次（`icon.rs`），无每帧纹理泄漏；UI 日志 `self.logs` 使用 `VecDeque` 并受 `MAX_LOGS` 上限约束，不会无限增长；`DirLockTable` 随单次 `start_install_queue` 创建与销毁，不跨批次残留。
- **CPU 待机占用**：`request_repaint_after` 仅在扫描/安装/提取活跃期触发（25ms/33ms），静默待机时零轮询、零额外 CPU 占用。
- **并发与压测覆盖**：总单测数扩充至 **30 项**（含 `test_concurrent_zip_stress_and_dir_lock_isolation` 4 线程并发解压 + 同目录互斥锁压测、`test_real_v2rayn_zip_exe_detection` 真实 83.7 MB 安装包识别测试、报告区块测试、盘符根与版本边界测试）。

### 6. 源码模块化拆分与可读性优化（Rust 2021 标准目录结构）
采用零外部 API 变更、零行为改动的纯结构重构，将原先两个超大核心文件按单一职责拆分为子模块目录：
- **`src/runner.rs`（88 KB → 49 KB）+ `src/runner/`**：
  - `src/runner.rs`：安装队列调度（ZIP 并发 + EXE/MSI 串行双通道）、共享状态、装后非阻断核验与全部 15 项单元测试。
  - `src/runner/exe_msi.rs`：MSI 安装、EXE 静默安装与 UAC 提权重试、`compute_exe_dir_args` 目录参数构造、子进程等待与参数拆分。
  - `src/runner/zip_engine.rs`：ZIP 安全解压（路径穿越防护、解压上限、备份与原子回滚）、套壳安装包检测与主程序推断。
  - `src/runner/shortcut.rs`：PowerShell 单引号转义与分批（20 个/批）桌面快捷方式生成。
  - `src/runner/report.rs`：I/O 错误与退出码中文解释、独立排查报告写入。
- **`src/ui.rs`（169 KB → 46 KB）+ `src/ui/`**：
  - `src/ui.rs`：应用状态机 `InstallerApp`、后台通道轮询、配置持久化与 `eframe::App` 窗口生命周期。
  - `src/ui/theme.rs`：极简纯白双色设计系统常量、阴影辅助、13 个无状态通用控件及中文字体配置。
  - `src/ui/main_view.rs`：顶部工具栏、两行筛选与开关控制条、主装机软件包列表与底部装机操作栏。
  - `src/ui/extract_modal.rs`：独立的「本地软件提取」大弹窗、桌面候选项列表与底部提取操作栏。
  - `src/ui/modals.rs`：重新扫描进度/汇总弹窗、安装/提取完成弹窗与防覆盖安检确认弹窗。

---

## 路线图归档
- Batch 1A（v1.0.2）与 Batch 1B（v1.0.3）全部 12 项稳定性、安全与兼容目标均已落地并通过严格 `clippy` 与全量单元测试。
