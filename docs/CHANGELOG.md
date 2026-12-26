# 熊猫装机盒 (Panda Installer) 开发与变更日志

本文件记录各版本的真实修改内容、根因分析、审查结论与待办路线图，便于版本回溯以及后续 AI 会话快速接手上下文。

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

## 待办路线图：Batch 1B（已确认方案，延后至下一独立批次实现）

以下项目已在审查中敲定技术路线，刻意与 1A 隔离以控制单次改动风险：

1. **P0-5 安装目录去版本号**：全局统一使用 `clean_install_name` 作为安装子目录名，同时在 `scanner.rs` 中保留对老用户已有带版本号目录（如 `D:\Software\Telegram-v7.4.4`）的兼容识别，并补齐映射单测。
2. **P0-3 Win32 Job Object 进程树回收**：仅承诺对**同完整性级别直接子进程树**使用 Job Object（`KILL_ON_JOB_CLOSE`）确保停止/跳过时干净回收；对 UAC 提权（经 AppInfo 拉起）与 `msiexec` 服务端安装，UI 明确提示“无法强制中断”，不做不实承诺。
3. **GBK ZIP 文件名兼容（方案 B）**：显式使用 Win32 代码页 **CP936**（不使用受系统区域影响的 `CP_ACP`）解码非 UTF-8 ZIP 文件名；预检与解压共用同一个解码函数，且解码后必须重做 `..` / 绝对路径 / 盘符前缀路径穿越校验。
4. **MSI 目录属性动态探测（方案 A）**：通过 `msi.dll` 查询 MSI `Property` 表（依次检查 `INSTALLDIR` / `INSTALLFOLDER` / `APPLICATIONFOLDER` / `APPDIR` / `INSTALLLOCATION`），确保每个句柄严格调用 `MsiCloseHandle`，探测失败时安全回退为不传目录参数。
5. **UAC 身份差异提醒**：现阶段继续保留 Release 清单的 `requireAdministrator`；后续可增加检测，当当前进程用户与原登录桌面用户不一致时给出温和提示。
