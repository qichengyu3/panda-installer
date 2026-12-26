//! MSI 目录属性动态探测（方案 A）：
//! 通过动态加载 `msi.dll` 查询 MSI 数据库的 `Property` 表，
//! 按优先级识别安装器支持的目录属性名，所有 `MSIHANDLE` 均由 RAII 严格关闭。

use std::path::Path;

/// 按优先级依次检查的 MSI 目录属性名
pub(super) const MSI_DIR_PROPERTIES: [&str; 5] = [
    "INSTALLDIR",
    "INSTALLFOLDER",
    "APPLICATIONFOLDER",
    "APPDIR",
    "INSTALLLOCATION",
];

/// 按优先级从探测到的属性名集合中挑选首个受支持的目录属性
pub(super) fn select_msi_dir_property(available_props: &[String]) -> Option<&'static str> {
    MSI_DIR_PROPERTIES
        .iter()
        .find(|&&candidate| {
            available_props
                .iter()
                .any(|p| p.trim().eq_ignore_ascii_case(candidate))
        })
        .copied()
}

/// 动态探测指定 `.msi` 文件 `Property` 表中的安装目录属性名。
/// 若系统缺少 `msi.dll`、文件不可读、或未命中任何受支持属性，安全返回 `None`。
pub(super) fn probe_msi_dir_property(msi_path: &Path) -> Option<&'static str> {
    if !msi_path.is_file() {
        return None;
    }
    #[cfg(target_os = "windows")]
    {
        let props = win_impl::read_msi_property_names(msi_path)?;
        select_msi_dir_property(&props)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = msi_path;
        None
    }
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::ffi::c_void;
    use std::path::Path;

    const ERROR_SUCCESS: u32 = 0;
    const ERROR_MORE_DATA: u32 = 234;
    const ERROR_NO_MORE_ITEMS: u32 = 259;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;

    type MsiOpenDatabaseWFn =
        unsafe extern "system" fn(*const u16, *const u16, *mut u32) -> u32;
    type MsiDatabaseOpenViewWFn = unsafe extern "system" fn(u32, *const u16, *mut u32) -> u32;
    type MsiViewExecuteFn = unsafe extern "system" fn(u32, u32) -> u32;
    type MsiViewFetchFn = unsafe extern "system" fn(u32, *mut u32) -> u32;
    type MsiViewCloseFn = unsafe extern "system" fn(u32) -> u32;
    type MsiRecordGetStringWFn =
        unsafe extern "system" fn(u32, u32, *mut u16, *mut u32) -> u32;
    type MsiCloseHandleFn = unsafe extern "system" fn(u32) -> u32;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
        fn LoadLibraryExW(
            lp_lib_file_name: *const u16,
            h_file: *mut c_void,
            dw_flags: u32,
        ) -> *mut c_void;
        fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const i8) -> *mut c_void;
        fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
    }

    /// RAII 封装 DLL 模块句柄，确保退出作用域必然 `FreeLibrary`
    struct DllGuard {
        hmod: *mut c_void,
    }

    impl DllGuard {
        fn load_abs(abs_path: &str) -> Option<Self> {
            let wide: Vec<u16> = abs_path.encode_utf16().chain(std::iter::once(0)).collect();
            let hmod = unsafe { LoadLibraryW(wide.as_ptr()) };
            if hmod.is_null() {
                None
            } else {
                Some(Self { hmod })
            }
        }

        fn load_system32_only(dll_name: &str) -> Option<Self> {
            let wide: Vec<u16> = dll_name.encode_utf16().chain(std::iter::once(0)).collect();
            let hmod = unsafe {
                LoadLibraryExW(
                    wide.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if hmod.is_null() {
                None
            } else {
                Some(Self { hmod })
            }
        }

        fn proc_addr(&self, symbol: &std::ffi::CStr) -> Option<*mut c_void> {
            let ptr = unsafe { GetProcAddress(self.hmod, symbol.as_ptr()) };
            if ptr.is_null() {
                None
            } else {
                Some(ptr)
            }
        }
    }

    impl Drop for DllGuard {
        fn drop(&mut self) {
            if !self.hmod.is_null() {
                unsafe {
                    let _ = FreeLibrary(self.hmod);
                }
                self.hmod = std::ptr::null_mut();
            }
        }
    }

    /// RAII 封装 MSI 句柄，确保数据库/视图/记录句柄均严格调用 `MsiCloseHandle`
    struct MsiHandle {
        raw: u32,
        close_fn: MsiCloseHandleFn,
    }

    impl MsiHandle {
        fn new(raw: u32, close_fn: MsiCloseHandleFn) -> Option<Self> {
            if raw == 0 {
                None
            } else {
                Some(Self { raw, close_fn })
            }
        }

        fn raw(&self) -> u32 {
            self.raw
        }
    }

    impl Drop for MsiHandle {
        fn drop(&mut self) {
            if self.raw != 0 {
                unsafe {
                    let _ = (self.close_fn)(self.raw);
                }
                self.raw = 0;
            }
        }
    }

    /// RAII 封装已打开的 MSI 视图：退出作用域时先调用 `MsiViewClose` 释放结果集，再由字段 `MsiHandle` 自动调用 `MsiCloseHandle`
    struct MsiViewGuard {
        view: MsiHandle,
        view_close: Option<MsiViewCloseFn>,
    }

    impl MsiViewGuard {
        fn raw(&self) -> u32 {
            self.view.raw()
        }
    }

    impl Drop for MsiViewGuard {
        fn drop(&mut self) {
            if let Some(vc) = self.view_close {
                unsafe {
                    let _ = vc(self.view.raw());
                }
            }
        }
    }

    struct MsiApi {
        _dll: DllGuard,
        open_database: MsiOpenDatabaseWFn,
        open_view: MsiDatabaseOpenViewWFn,
        view_execute: MsiViewExecuteFn,
        view_fetch: MsiViewFetchFn,
        view_close: Option<MsiViewCloseFn>,
        record_get_string: MsiRecordGetStringWFn,
        close_handle: MsiCloseHandleFn,
    }

    impl MsiApi {
        fn load() -> Option<Self> {
            // 严格仅从 System32 加载 msi.dll（先绝对路径，失败则使用 LOAD_LIBRARY_SEARCH_SYSTEM32），杜绝当前目录 DLL 劫持
            let dll_path = crate::model::win_system_exe(r"System32\msi.dll");
            let dll_path_str = dll_path.as_os_str().to_string_lossy();
            let dll = DllGuard::load_abs(&dll_path_str)
                .or_else(|| DllGuard::load_system32_only("msi.dll"))?;

            let p_open_db = dll.proc_addr(c"MsiOpenDatabaseW")?;
            let p_open_view = dll.proc_addr(c"MsiDatabaseOpenViewW")?;
            let p_exec = dll.proc_addr(c"MsiViewExecute")?;
            let p_fetch = dll.proc_addr(c"MsiViewFetch")?;
            let p_rec_str = dll.proc_addr(c"MsiRecordGetStringW")?;
            let p_close = dll.proc_addr(c"MsiCloseHandle")?;
            let p_view_close = dll.proc_addr(c"MsiViewClose");

            unsafe {
                Some(Self {
                    _dll: dll,
                    open_database: std::mem::transmute::<*mut c_void, MsiOpenDatabaseWFn>(
                        p_open_db,
                    ),
                    open_view: std::mem::transmute::<*mut c_void, MsiDatabaseOpenViewWFn>(
                        p_open_view,
                    ),
                    view_execute: std::mem::transmute::<*mut c_void, MsiViewExecuteFn>(p_exec),
                    view_fetch: std::mem::transmute::<*mut c_void, MsiViewFetchFn>(p_fetch),
                    view_close: p_view_close
                        .map(|p| std::mem::transmute::<*mut c_void, MsiViewCloseFn>(p)),
                    record_get_string: std::mem::transmute::<*mut c_void, MsiRecordGetStringWFn>(
                        p_rec_str,
                    ),
                    close_handle: std::mem::transmute::<*mut c_void, MsiCloseHandleFn>(p_close),
                })
            }
        }
    }

    pub(super) fn read_msi_property_names(msi_path: &Path) -> Option<Vec<String>> {
        let api = MsiApi::load()?;

        let path_w: Vec<u16> = msi_path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        // MSIDBOPEN_READONLY = (LPCTSTR)0
        let mut raw_db: u32 = 0;
        let rc = unsafe { (api.open_database)(path_w.as_ptr(), std::ptr::null(), &mut raw_db) };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let db = MsiHandle::new(raw_db, api.close_handle)?;

        let query_w: Vec<u16> = "SELECT `Property` FROM `Property`"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut raw_view: u32 = 0;
        let rc = unsafe { (api.open_view)(db.raw(), query_w.as_ptr(), &mut raw_view) };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let view = MsiViewGuard {
            view: MsiHandle::new(raw_view, api.close_handle)?,
            view_close: api.view_close,
        };

        let rc = unsafe { (api.view_execute)(view.raw(), 0) };
        if rc != ERROR_SUCCESS {
            return None;
        }

        let mut props = Vec::new();
        // 限制最大读取行数防止异常 MSI 死循环
        const MAX_ROWS: usize = 4096;
        for _ in 0..MAX_ROWS {
            let mut raw_rec: u32 = 0;
            let rc = unsafe { (api.view_fetch)(view.raw(), &mut raw_rec) };
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            if rc != ERROR_SUCCESS {
                break;
            }
            let Some(rec) = MsiHandle::new(raw_rec, api.close_handle) else {
                break;
            };

            let mut buf = vec![0u16; 128];
            let mut cch = buf.len() as u32;
            let mut s_rc = unsafe {
                (api.record_get_string)(rec.raw(), 1, buf.as_mut_ptr(), &mut cch)
            };
            if s_rc == ERROR_MORE_DATA {
                // MsiRecordGetStringW 在 ERROR_MORE_DATA 时返回的 cch 不含结尾 NUL，需 +1 扩容
                let needed = (cch as usize).saturating_add(1);
                if needed <= 4096 {
                    buf.resize(needed, 0);
                    cch = buf.len() as u32;
                    s_rc = unsafe {
                        (api.record_get_string)(rec.raw(), 1, buf.as_mut_ptr(), &mut cch)
                    };
                }
            }
            if s_rc == ERROR_SUCCESS && cch > 0 {
                let len = (cch as usize).min(buf.len());
                if let Some(slice) = buf.get(..len) {
                    let clean: Vec<u16> = slice.iter().copied().take_while(|&u| u != 0).collect();
                    let s = String::from_utf16_lossy(&clean);
                    if !s.is_empty() {
                        props.push(s);
                    }
                }
            }
        }

        Some(props)
    }
}
