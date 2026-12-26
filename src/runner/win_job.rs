//! Win32 Job Object RAII 封装：用于对同完整性级别的直接子进程树设置 `KILL_ON_JOB_CLOSE`，
//! 确保用户点击「停止」或「跳过」时干净回收直接子进程及其派生子进程，且绝不泄漏句柄。

use std::process::Child;

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(
            lp_job_attributes: *mut c_void,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn SetInformationJobObject(
            h_job: *mut c_void,
            job_object_information_class: u32,
            lp_job_object_information: *const c_void,
            cb_job_object_information_length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(h_job: *mut c_void, h_process: *mut c_void) -> i32;
        fn TerminateJobObject(h_job: *mut c_void, u_exit_code: u32) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    pub(crate) struct WinJobObject {
        handle: *mut c_void,
    }

    impl WinJobObject {
        /// 创建一个启用 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的匿名 Job Object。
        /// 创建或配置失败时自动关闭句柄并返回 `None`，由调用方安全降级。
        pub(crate) fn new_kill_on_close() -> Option<Self> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let job = Self { handle };
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    job.handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &info as *const JobObjectExtendedLimitInformation as *const c_void,
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
                ) != 0
            };
            if ok {
                Some(job)
            } else {
                // `job` 离开作用域时由 Drop 自动 CloseHandle
                None
            }
        }

        /// 将直接子进程绑定到当前 Job Object。
        /// 若宿主环境存在嵌套 Job 限制导致绑定失败，静默返回 `false`，绝不报错中断安装。
        pub(crate) fn assign_child(&self, child: &Child) -> bool {
            if self.handle.is_null() {
                return false;
            }
            let proc_handle = child.as_raw_handle();
            if proc_handle.is_null() {
                return false;
            }
            unsafe { AssignProcessToJobObject(self.handle, proc_handle) != 0 }
        }

        /// 终止整个 Job 进程树并立即关闭 Job 句柄（RAII 防止重复关闭）。
        pub(crate) fn terminate_and_close(mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = TerminateJobObject(self.handle, 1);
                    let _ = CloseHandle(self.handle);
                }
                self.handle = std::ptr::null_mut();
            }
        }
    }

    impl Drop for WinJobObject {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
                self.handle = std::ptr::null_mut();
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use std::process::Child;

    pub(crate) struct WinJobObject;

    impl WinJobObject {
        pub(crate) fn new_kill_on_close() -> Option<Self> {
            None
        }

        pub(crate) fn assign_child(&self, _child: &Child) -> bool {
            false
        }

        pub(crate) fn terminate_and_close(self) {}
    }
}

pub(crate) use imp::WinJobObject;

/// 为已启动的直接子进程尝试挂载 `KILL_ON_JOB_CLOSE` Job Object；
/// 绑定成功返回 `Some(job)`，否则返回 `None`（调用方回退到普通 `child.kill()`）。
pub(crate) fn attach_child_to_job(child: &Child) -> Option<WinJobObject> {
    let job = WinJobObject::new_kill_on_close()?;
    if job.assign_child(child) {
        Some(job)
    } else {
        None
    }
}
