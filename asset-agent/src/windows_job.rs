#[cfg(windows)]
mod platform {
    use std::{ffi::c_void, io, os::windows::process::CommandExt, process::Command as StdCommand};
    use tokio::process::Command;

    type Handle = *mut c_void;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION: u32 = 15;
    const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: u32 = 0x00000008;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x00002000;
    const JOB_OBJECT_LIMIT_JOB_MEMORY: u32 = 0x00000200;
    const JOB_OBJECT_CPU_RATE_CONTROL_ENABLE: u32 = 0x00000001;
    const JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP: u32 = 0x00000004;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_SET_QUOTA: u32 = 0x0100;
    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const PROCESS_SUSPEND_RESUME: u32 = 0x0800;

    #[repr(C)]
    struct BasicLimitInformation {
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
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }
    #[repr(C)]
    struct ExtendedLimitInformation {
        basic_limit_information: BasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }
    #[repr(C)]
    struct CpuRateControlInformation {
        control_flags: u32,
        cpu_rate: u32,
    }
    #[repr(C)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_physical: u64,
        available_physical: u64,
        total_page_file: u64,
        available_page_file: u64,
        total_virtual: u64,
        available_virtual: u64,
        available_extended_virtual: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> Handle;
        fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> Handle;
        fn SetInformationJobObject(
            job: Handle,
            class: u32,
            info: *const c_void,
            length: u32,
        ) -> i32;
        fn QueryInformationJobObject(
            job: Handle,
            class: u32,
            info: *mut c_void,
            length: u32,
            return_length: *mut u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn GlobalMemoryStatusEx(status: *mut MemoryStatusEx) -> i32;
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtResumeProcess(process: Handle) -> i32;
    }

    fn memory_limit_bytes() -> io::Result<Option<usize>> {
        if let Ok(raw) = std::env::var("CRAI_ASSET_MEMORY_LIMIT_MIB") {
            let mib = raw.parse::<usize>().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "CRAI_ASSET_MEMORY_LIMIT_MIB must be zero or a positive integer",
                )
            })?;
            if mib == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows Asset Agent requires a finite memory limit; zero is not allowed",
                ));
            }
            return mib.checked_mul(1024 * 1024).map(Some).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "CRAI_ASSET_MEMORY_LIMIT_MIB overflows addressable memory",
                )
            });
        }

        let mut status = MemoryStatusEx {
            length: std::mem::size_of::<MemoryStatusEx>() as u32,
            memory_load: 0,
            total_physical: 0,
            available_physical: 0,
            total_page_file: 0,
            available_page_file: 0,
            total_virtual: 0,
            available_virtual: 0,
            available_extended_virtual: 0,
        };
        if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 || status.total_physical == 0 {
            return Err(io::Error::last_os_error());
        }
        let default_limit = status.total_physical.saturating_mul(3) / 4;
        usize::try_from(default_limit).map(Some).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "Detected physical memory limit does not fit this process architecture",
            )
        })
    }

    fn active_process_limit() -> io::Result<u32> {
        const DEFAULT_ACTIVE_PROCESS_LIMIT: u32 = 16;
        const MAX_ACTIVE_PROCESS_LIMIT: u32 = 1024;
        let Some(raw) = std::env::var_os("CRAI_ASSET_MAX_PROCESSES") else {
            return Ok(DEFAULT_ACTIVE_PROCESS_LIMIT);
        };
        let raw = raw.to_string_lossy();
        let limit = raw.parse::<u32>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_ASSET_MAX_PROCESSES must be an integer from 1 to 1024",
            )
        })?;
        if !(1..=MAX_ACTIVE_PROCESS_LIMIT).contains(&limit) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_ASSET_MAX_PROCESSES must be an integer from 1 to 1024",
            ));
        }
        Ok(limit)
    }

    fn cpu_rate() -> io::Result<Option<u32>> {
        if let Ok(raw) = std::env::var("CRAI_ASSET_CPU_LIMIT_PERCENT") {
            let percent = raw.parse::<u32>().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "CRAI_ASSET_CPU_LIMIT_PERCENT must be zero or an integer from 1 to 100",
                )
            })?;
            if percent == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows Asset Agent requires a finite CPU hard cap; zero is not allowed",
                ));
            }
            if percent > 100 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "CRAI_ASSET_CPU_LIMIT_PERCENT must be zero or an integer from 1 to 100",
                ));
            }
            return Ok(Some(percent * 100));
        }
        Ok(Some(8500))
    }

    pub fn quota_requested() -> bool {
        true
    }

    fn validate_windows_sandbox_mode(value: Option<&str>) -> Result<(), String> {
        match value.unwrap_or("resource").trim().to_ascii_lowercase().as_str() {
            "resource" | "quotas" => Ok(()),
            "required" | "strict" => Err(
                "CRAI_ASSET_SANDBOX_MODE=required cannot run on Windows yet: filesystem/network isolation is not implemented; refusing to launch an unsandboxed worker".into()
            ),
            _ => Err("CRAI_ASSET_SANDBOX_MODE must be resource or required".into()),
        }
    }

    fn reject_unsupported_strict_mode() -> Result<(), String> {
        validate_windows_sandbox_mode(
            std::env::var("CRAI_ASSET_SANDBOX_MODE").ok().as_deref(),
        )
    }

    pub fn prepare_async(command: &mut Command) -> Result<(), String> {
        reject_unsupported_strict_mode()?;
        command.as_std_mut().creation_flags(0x00000004);
        Ok(())
    }

    pub fn prepare_std(command: &mut StdCommand) -> Result<(), String> {
        reject_unsupported_strict_mode()?;
        command.creation_flags(0x00000004);
        Ok(())
    }

    pub struct JobGuard {
        handle: Handle,
        memory_limit: Option<usize>,
        cpu_rate: Option<u32>,
        active_process_limit: u32,
        assigned: bool,
    }

    // The owned handle may move between Tokio worker threads. Do not make the
    // guard Sync: termination and quota-preservation operations mutate shared
    // kernel Job Object state and must retain unique ownership at call sites.
    unsafe impl Send for JobGuard {}

    impl JobGuard {
        pub fn attach(process_id: u32) -> io::Result<Self> {
            let process = unsafe {
                OpenProcess(
                    PROCESS_TERMINATE
                        | PROCESS_SET_QUOTA
                        | PROCESS_QUERY_INFORMATION
                        | PROCESS_SUSPEND_RESUME,
                    0,
                    process_id,
                )
            };
            if process.is_null() {
                // The caller still owns the Child handle and must terminate this
                // CREATE_SUSPENDED process on failure. Never resume it outside a Job.
                return Err(io::Error::last_os_error());
            }
            let result = Self::attach_handle(process);
            unsafe {
                CloseHandle(process);
            }
            result
        }

        fn attach_handle(process: Handle) -> io::Result<Self> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if handle.is_null() {
                // Keep the child suspended. The spawn wrapper terminates it after
                // this error, avoiding even a brief unsandboxed execution window.
                return Err(io::Error::last_os_error());
            }
            let mut guard = Self {
                handle,
                memory_limit: None,
                cpu_rate: None,
                active_process_limit: 0,
                assigned: false,
            };
            let configured = (|| {
                let memory_limit = memory_limit_bytes()?;
                let cpu_rate = cpu_rate()?;
                let active_process_limit = active_process_limit()?;
                let mut flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
                let mut job_memory_limit = 0usize;
                if let Some(bytes) = memory_limit {
                    flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                    job_memory_limit = bytes;
                }
                guard.memory_limit = memory_limit;
                guard.cpu_rate = cpu_rate;
                guard.active_process_limit = active_process_limit;
                let mut limits = ExtendedLimitInformation {
                    basic_limit_information: BasicLimitInformation {
                        per_process_user_time_limit: 0,
                        per_job_user_time_limit: 0,
                        limit_flags: flags,
                        minimum_working_set_size: 0,
                        maximum_working_set_size: 0,
                        active_process_limit,
                        affinity: 0,
                        priority_class: 0,
                        scheduling_class: 0,
                    },
                    io_info: IoCounters {
                        read_operation_count: 0,
                        write_operation_count: 0,
                        other_operation_count: 0,
                        read_transfer_count: 0,
                        write_transfer_count: 0,
                        other_transfer_count: 0,
                    },
                    process_memory_limit: 0,
                    job_memory_limit,
                    peak_process_memory_used: 0,
                    peak_job_memory_used: 0,
                };
                let configured = unsafe {
                    SetInformationJobObject(
                        handle,
                        JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                        &mut limits as *mut _ as *const c_void,
                        std::mem::size_of::<ExtendedLimitInformation>() as u32,
                    )
                };
                if configured == 0 {
                    return Err(io::Error::last_os_error());
                }
                if let Some(cpu_rate) = cpu_rate {
                    let mut cpu = CpuRateControlInformation {
                        control_flags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                            | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                        cpu_rate,
                    };
                    let configured = unsafe {
                        SetInformationJobObject(
                            handle,
                            JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION,
                            &mut cpu as *mut _ as *const c_void,
                            std::mem::size_of::<CpuRateControlInformation>() as u32,
                        )
                    };
                    if configured == 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                let assigned = unsafe { AssignProcessToJobObject(handle, process) };
                if assigned == 0 {
                    return Err(io::Error::last_os_error());
                }
                guard.assigned = true;
                let resumed = unsafe { NtResumeProcess(process) };
                if resumed != 0 {
                    return Err(io::Error::other(format!(
                        "NtResumeProcess failed: 0x{:08x}",
                        resumed as u32
                    )));
                }
                Ok(())
            })();
            if let Err(error) = configured {
                // If assignment failed, the child is still suspended and the caller
                // terminates it. If assignment succeeded but resume failed, dropping
                // this guard closes the KILL_ON_JOB_CLOSE Job Object and terminates
                // the assigned process tree. Never resume an uncontained process.
                return Err(error);
            }
            Ok(guard)
        }

        pub fn terminate(&self) {
            if self.assigned {
                unsafe {
                    let _ = TerminateJobObject(self.handle, 1);
                }
            }
        }

        /// Keep the interactive Blender process and its resource limits alive
        /// after the Agent releases its local job handle.
        pub fn preserve_process(&self) -> io::Result<()> {
            // Interactive review must outlive this handle, but it must not lose
            // the process-tree bound when KILL_ON_JOB_CLOSE is removed.
            let mut flags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            let mut memory_limit = 0usize;
            if let Some(bytes) = self.memory_limit {
                flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                memory_limit = bytes;
            }
            // Apply every fallible quota update before clearing KILL_ON_JOB_CLOSE.
            // If any update fails, dropping this guard must still terminate Blender.
            if let Some(cpu_rate) = self.cpu_rate {
                let mut cpu = CpuRateControlInformation {
                    control_flags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                        | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                    cpu_rate,
                };
                let updated = unsafe {
                    SetInformationJobObject(
                        self.handle,
                        JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION,
                        &mut cpu as *mut _ as *const c_void,
                        std::mem::size_of::<CpuRateControlInformation>() as u32,
                    )
                };
                if updated == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            let mut limits = ExtendedLimitInformation {
                basic_limit_information: BasicLimitInformation {
                    per_process_user_time_limit: 0,
                    per_job_user_time_limit: 0,
                    limit_flags: flags,
                    minimum_working_set_size: 0,
                    maximum_working_set_size: 0,
                    active_process_limit: self.active_process_limit,
                    affinity: 0,
                    priority_class: 0,
                    scheduling_class: 0,
                },
                io_info: IoCounters {
                    read_operation_count: 0,
                    write_operation_count: 0,
                    other_operation_count: 0,
                    read_transfer_count: 0,
                    write_transfer_count: 0,
                    other_transfer_count: 0,
                },
                process_memory_limit: 0,
                job_memory_limit: memory_limit,
                peak_process_memory_used: 0,
                peak_job_memory_used: 0,
            };
            let updated = unsafe {
                SetInformationJobObject(
                    self.handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &mut limits as *mut _ as *const c_void,
                    std::mem::size_of::<ExtendedLimitInformation>() as u32,
                )
            };
            if updated == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
            }
        }
    }

    pub fn attach(process_id: u32) -> Result<Option<JobGuard>, String> {
        match JobGuard::attach(process_id) {
            Ok(guard) => Ok(Some(guard)),
            Err(error) if quota_requested() => Err(error.to_string()),
            Err(_) => Ok(None),
        }
    }

    pub fn terminate(guard: Option<&JobGuard>) {
        if let Some(guard) = guard {
            guard.terminate();
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::process::Command as StdCommand;

        #[test]
        fn strict_sandbox_mode_fails_closed_on_windows() {
            assert!(validate_windows_sandbox_mode(None).is_ok());
            assert!(validate_windows_sandbox_mode(Some("resource")).is_ok());
            assert!(validate_windows_sandbox_mode(Some("quotas")).is_ok());
            assert!(validate_windows_sandbox_mode(Some("required")).is_err());
            assert!(validate_windows_sandbox_mode(Some("strict")).is_err());
            assert!(validate_windows_sandbox_mode(Some("unknown")).is_err());
        }

        #[test]
        fn suspended_child_receives_configured_windows_job_object_limits() {
            let mut command = StdCommand::new("cmd.exe");
            command.args(["/C", "ping -n 20 127.0.0.1 >NUL"]);
            prepare_std(&mut command).expect("prepare suspended Windows worker");
            let mut child = command.spawn().expect("spawn suspended Windows worker");
            let guard = JobGuard::attach(child.id().expect("worker PID"))
                .expect("assign worker to a configured Job Object");
            assert!(
                guard.memory_limit.is_some(),
                "Windows worker must have a finite memory cap"
            );
            assert!(
                guard.cpu_rate.is_some(),
                "Windows worker must have a CPU hard cap"
            );
            assert!(
                (1..=1024).contains(&guard.active_process_limit),
                "Windows worker must have a finite active-process cap"
            );

            let mut limits = ExtendedLimitInformation {
                basic_limit_information: BasicLimitInformation {
                    per_process_user_time_limit: 0,
                    per_job_user_time_limit: 0,
                    limit_flags: 0,
                    minimum_working_set_size: 0,
                    maximum_working_set_size: 0,
                    active_process_limit: 0,
                    affinity: 0,
                    priority_class: 0,
                    scheduling_class: 0,
                },
                io_info: IoCounters {
                    read_operation_count: 0,
                    write_operation_count: 0,
                    other_operation_count: 0,
                    read_transfer_count: 0,
                    write_transfer_count: 0,
                    other_transfer_count: 0,
                },
                process_memory_limit: 0,
                job_memory_limit: 0,
                peak_process_memory_used: 0,
                peak_job_memory_used: 0,
            };
            let mut returned = 0u32;
            let queried = unsafe {
                QueryInformationJobObject(
                    guard.handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &mut limits as *mut _ as *mut c_void,
                    std::mem::size_of::<ExtendedLimitInformation>() as u32,
                    &mut returned,
                )
            };
            assert_ne!(queried, 0, "QueryInformationJobObject(memory) failed");
            assert_ne!(
                limits.basic_limit_information.limit_flags & JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
                0,
                "Job Object active-process limit is disabled"
            );
            assert_eq!(
                limits.basic_limit_information.active_process_limit,
                guard.active_process_limit,
                "Job Object active-process limit does not match configured cap"
            );

            if guard.memory_limit.is_some() {
                assert_ne!(
                    limits.basic_limit_information.limit_flags & JOB_OBJECT_LIMIT_JOB_MEMORY,
                    0,
                    "finite Job Object memory limit was not applied"
                );
                assert!(limits.job_memory_limit > 0);
            }

            if guard.cpu_rate.is_some() {
                let mut cpu = CpuRateControlInformation {
                    control_flags: 0,
                    cpu_rate: 0,
                };
                let queried = unsafe {
                    QueryInformationJobObject(
                        guard.handle,
                        JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION,
                        &mut cpu as *mut _ as *mut c_void,
                        std::mem::size_of::<CpuRateControlInformation>() as u32,
                        &mut returned,
                    )
                };
                assert_ne!(queried, 0, "QueryInformationJobObject(CPU) failed");
                assert_ne!(
                    cpu.control_flags & JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
                    0,
                    "Job Object CPU rate control is disabled"
                );
                assert_ne!(
                    cpu.control_flags & JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                    0,
                    "Job Object CPU hard cap is disabled"
                );
                assert!((1..=10_000).contains(&cpu.cpu_rate));
            }

            guard
                .preserve_process()
                .expect("interactive process must retain its configured limits");

            let mut preserved = ExtendedLimitInformation {
                basic_limit_information: BasicLimitInformation {
                    per_process_user_time_limit: 0,
                    per_job_user_time_limit: 0,
                    limit_flags: 0,
                    minimum_working_set_size: 0,
                    maximum_working_set_size: 0,
                    active_process_limit: 0,
                    affinity: 0,
                    priority_class: 0,
                    scheduling_class: 0,
                },
                io_info: IoCounters {
                    read_operation_count: 0,
                    write_operation_count: 0,
                    other_operation_count: 0,
                    read_transfer_count: 0,
                    write_transfer_count: 0,
                    other_transfer_count: 0,
                },
                process_memory_limit: 0,
                job_memory_limit: 0,
                peak_process_memory_used: 0,
                peak_job_memory_used: 0,
            };
            let queried = unsafe {
                QueryInformationJobObject(
                    guard.handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &mut preserved as *mut _ as *mut c_void,
                    std::mem::size_of::<ExtendedLimitInformation>() as u32,
                    &mut returned,
                )
            };
            assert_ne!(queried, 0, "QueryInformationJobObject(preserved) failed");
            assert_ne!(
                preserved.basic_limit_information.limit_flags & JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
                0,
                "interactive process preservation must retain the process-tree cap"
            );
            assert_eq!(
                preserved.basic_limit_information.active_process_limit,
                guard.active_process_limit
            );
            assert_eq!(
                preserved.basic_limit_information.limit_flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                0,
                "interactive process must survive release of the Agent job handle"
            );

            drop(guard);
            assert!(
                child.try_wait().expect("check preserved Blender child").is_none(),
                "interactive process was terminated when the Agent released its Job Object handle"
            );
            child.kill().expect("clean up preserved Windows worker");
            let _ = child.wait();
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use landlock::{
        Access, AccessFs, AccessNet, ABI, BitFlags, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset,
        RulesetAttr, RulesetCreatedAttr,
    };
    use std::{
        collections::{BTreeMap, BTreeSet},
        ffi::{OsStr, OsString},
        io,
        os::unix::process::CommandExt,
        path::{Path, PathBuf},
        process::Command as StdCommand,
    };
    use tokio::process::Command;

    type Rlim = u64;
    #[repr(C)]
    struct RLimit {
        current: Rlim,
        maximum: Rlim,
    }

    const RLIMIT_CPU: i32 = 0;
    const RLIMIT_CORE: i32 = 4;
    const RLIMIT_NOFILE: i32 = 7;
    const RLIMIT_AS: i32 = 9;
    const PR_SET_SECCOMP: i32 = 22;
    const SECCOMP_MODE_FILTER: i32 = 2;
    const PR_SET_NO_NEW_PRIVS: i32 = 38;
    const SIGKILL: i32 = 9;
    const BPF_LD_W_ABS: u16 = 0x20;
    pub(super) const BPF_JMP_JEQ_K: u16 = 0x15;
    #[cfg(target_arch = "x86_64")]
    const BPF_JMP_JGE_K: u16 = 0x35;
    const BPF_RET_K: u16 = 0x06;
    pub(super) const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct SockFilter {
        pub(super) code: u16,
        jt: u8,
        jf: u8,
        pub(super) k: u32,
    }

    #[repr(C)]
    struct SockFprog {
        len: u16,
        filter: *const SockFilter,
    }

    unsafe extern "C" {
        fn setrlimit(resource: i32, limit: *const RLimit) -> i32;
        fn prctl(option: i32, ...) -> i32;
        fn kill(pid: i32, signal: i32) -> i32;
    }

    fn memory_limit_bytes() -> io::Result<u64> {
        if let Ok(raw) = std::env::var("CRAI_ASSET_MEMORY_LIMIT_MIB") {
            let mib = raw.parse::<u64>().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "CRAI_ASSET_MEMORY_LIMIT_MIB must be a positive integer",
                )
            })?;
            if mib == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Linux Asset Agent requires a finite memory limit; zero is not allowed",
                ));
            }
            return mib.checked_mul(1024 * 1024).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "CRAI_ASSET_MEMORY_LIMIT_MIB overflows",
                )
            });
        }

        let meminfo = std::fs::read_to_string("/proc/meminfo")?;
        let total_kib = meminfo
            .lines()
            .find_map(|line| line.strip_prefix("MemTotal:"))
            .and_then(|value| value.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Could not read MemTotal from /proc/meminfo",
                )
            })?;
        let host_limit = total_kib.saturating_mul(1024).saturating_mul(3) / 4;
        let cgroup_limit = cgroup_memory_limit_bytes().map(|value| value.saturating_mul(3) / 4);
        Ok(cgroup_limit.map_or(host_limit, |limit| host_limit.min(limit)))
    }

    pub(super) fn read_cgroup_hierarchy_limit(
        leaf: &Path,
        hierarchy_root: &Path,
        limit_file: &str,
        ignore_at_or_above: Option<u64>,
    ) -> Option<u64> {
        if !leaf.starts_with(hierarchy_root)
            || leaf
                .strip_prefix(hierarchy_root)
                .ok()?
                .components()
                .any(|component| matches!(component, std::path::Component::ParentDir))
        {
            return None;
        }

        let mut current = leaf.to_path_buf();
        let mut effective_limit: Option<u64> = None;
        loop {
            let limit = std::fs::read_to_string(current.join(limit_file))
                .ok()
                .and_then(|raw| raw.trim().parse::<u64>().ok())
                .filter(|value| *value > 0)
                .filter(|value| ignore_at_or_above.is_none_or(|threshold| *value < threshold));
            if let Some(limit) = limit {
                effective_limit = Some(effective_limit.map_or(limit, |current| current.min(limit)));
            }
            if current == hierarchy_root {
                break;
            }
            let parent = current.parent()?;
            if !parent.starts_with(hierarchy_root) {
                break;
            }
            current = parent.to_path_buf();
        }
        effective_limit
    }

    fn cgroup_memory_limit_bytes() -> Option<u64> {
        let membership = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        let mut v2_path = None;
        let mut v1_memory_path = None;
        for line in membership.lines() {
            let mut fields = line.splitn(3, ':');
            let _hierarchy = fields.next();
            let controllers = fields.next().unwrap_or_default();
            let relative = fields.next().unwrap_or_default().trim_start_matches('/');
            if controllers.is_empty() {
                v2_path = Some(Path::new("/sys/fs/cgroup").join(relative));
            } else if controllers.split(',').any(|controller| controller == "memory") {
                v1_memory_path = Some(Path::new("/sys/fs/cgroup/memory").join(relative));
            }
        }

        v2_path
            .and_then(|leaf| {
                read_cgroup_hierarchy_limit(
                    &leaf,
                    Path::new("/sys/fs/cgroup"),
                    "memory.max",
                    None,
                )
            })
            .or_else(|| {
                v1_memory_path.and_then(|leaf| {
                    read_cgroup_hierarchy_limit(
                        &leaf,
                        Path::new("/sys/fs/cgroup/memory"),
                        "memory.limit_in_bytes",
                        Some(1u64 << 60),
                    )
                })
            })
    }

    fn cpu_limit_seconds() -> io::Result<u64> {
        let raw = std::env::var("CRAI_ASSET_CPU_LIMIT_SECONDS").unwrap_or_else(|_| "900".into());
        let seconds = raw.parse::<u64>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_ASSET_CPU_LIMIT_SECONDS must be a positive integer",
            )
        })?;
        if seconds == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Linux Asset Agent requires a finite CPU-time limit",
            ));
        }
        Ok(seconds)
    }

    pub(super) fn parse_sandbox_mode(value: Option<&str>) -> io::Result<bool> {
        match value.unwrap_or("resource").trim().to_ascii_lowercase().as_str() {
            "resource" | "quotas" => Ok(false),
            "required" | "strict" => Ok(true),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_ASSET_SANDBOX_MODE must be resource or required",
            )),
        }
    }

    fn strict_sandbox_requested() -> io::Result<bool> {
        parse_sandbox_mode(std::env::var("CRAI_ASSET_SANDBOX_MODE").ok().as_deref())
    }

    pub(super) fn landlock_v5_supported() -> bool {
        Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_all(ABI::V5))
            .and_then(|ruleset| ruleset.handle_access(AccessNet::from_all(ABI::V4)))
            .and_then(|ruleset| ruleset.create())
            .is_ok()
    }

    fn canonical_directory(path: &Path, label: &str) -> io::Result<PathBuf> {
        let canonical = std::fs::canonicalize(path).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{label} {} cannot be resolved: {error}", path.display()),
            )
        })?;
        if !canonical.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{label} {} is not a directory", canonical.display()),
            ));
        }
        if canonical == Path::new("/") {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{label} cannot grant access to the filesystem root"),
            ));
        }
        Ok(canonical)
    }

    pub(super) fn contains_sensitive_directory(path: &Path) -> bool {
        let components = path
            .components()
            .filter_map(|component| match component {
                std::path::Component::Normal(name) => {
                    Some(name.to_string_lossy().to_ascii_lowercase())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        let sensitive = [
            ".ssh",
            ".aws",
            ".azure",
            ".gnupg",
            ".kube",
            ".docker",
            ".pki",
            ".password-store",
        ];
        components
            .iter()
            .any(|component| sensitive.contains(&component.as_str()))
            || components
                .windows(2)
                .any(|pair| pair[0] == ".config" && pair[1] == "gcloud")
            || components.windows(3).any(|triple| {
                triple[0] == ".local" && triple[1] == "share" && triple[2] == "keyrings"
            })
    }

    pub(super) fn readable_directory(path: &Path, label: &str) -> io::Result<PathBuf> {
        let canonical = canonical_directory(path, label)?;
        if contains_sensitive_directory(&canonical) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{label} cannot grant credential-store directories: {}", canonical.display()),
            ));
        }
        let forbidden_subtrees = ["/etc", "/proc", "/dev", "/sys", "/run", "/root", "/boot"];
        if forbidden_subtrees
            .iter()
            .any(|root| canonical.starts_with(Path::new(root)))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{label} cannot grant broad system or process-control paths: {}", canonical.display()),
            ));
        }
        let forbidden_roots = [
            "/",
            "/usr",
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/home",
            "/tmp",
            "/var",
            "/opt",
            "/mnt",
        ];
        if forbidden_roots
            .iter()
            .any(|root| canonical == Path::new(root))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{label} cannot grant an entire filesystem/runtime root: {}", canonical.display()),
            ));
        }
        if ["/", "/home", "/tmp", "/var", "/opt", "/mnt"]
            .iter()
            .any(|root| canonical == Path::new(root))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Refusing writable filesystem/runtime root for {label}: {}", canonical.display()),
            ));
        }
        if let Some(home) = std::env::var_os("HOME")
            .map(PathBuf::from)
            .and_then(|home| std::fs::canonicalize(home).ok())
        {
            if canonical == home {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{label} cannot grant the entire user home directory: {}", canonical.display()),
                ));
            }
        }
        Ok(canonical)
    }

    fn add_optional_read_directory(
        paths: &mut BTreeSet<PathBuf>,
        path: impl AsRef<Path>,
        label: &str,
    ) -> io::Result<()> {
        if let Ok(canonical) = std::fs::canonicalize(path.as_ref()) {
            if canonical.is_dir() {
                paths.insert(readable_directory(&canonical, label)?);
            }
        }
        Ok(())
    }

    pub(super) fn writable_directory(path: &Path, label: &str) -> io::Result<PathBuf> {
        let canonical = canonical_directory(path, label)?;
        if contains_sensitive_directory(&canonical) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{label} cannot grant credential-store directories: {}", canonical.display()),
            ));
        }
        let protected = [
            "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/dev", "/proc", "/sys",
            "/boot", "/run", "/root",
        ];
        if protected
            .iter()
            .any(|root| canonical.starts_with(Path::new(root)))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "Refusing writable system path for {label}: {}",
                    canonical.display()
                ),
            ));
        }
        if let Some(home) = std::env::var_os("HOME")
            .map(PathBuf::from)
            .and_then(|home| std::fs::canonicalize(home).ok())
        {
            if canonical == home {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("Refusing to grant the entire user home as writable for {label}"),
                ));
            }
        }
        Ok(canonical)
    }

    fn add_optional_directory(paths: &mut BTreeSet<PathBuf>, path: impl AsRef<Path>) {
        if let Ok(canonical) = std::fs::canonicalize(path.as_ref()) {
            if canonical.is_dir() && canonical != Path::new("/") {
                paths.insert(canonical);
            }
        }
    }

    fn add_optional_file(paths: &mut BTreeSet<PathBuf>, path: impl AsRef<Path>) {
        if let Ok(canonical) = std::fs::canonicalize(path.as_ref()) {
            if canonical.is_file() {
                paths.insert(canonical);
            }
        }
    }

    fn add_optional_char_device(paths: &mut BTreeSet<PathBuf>, path: impl AsRef<Path>) {
        use std::os::unix::fs::FileTypeExt;
        if let Ok(canonical) = std::fs::canonicalize(path.as_ref()) {
            if std::fs::metadata(&canonical)
                .is_ok_and(|metadata| metadata.file_type().is_char_device())
            {
                paths.insert(canonical);
            }
        }
    }

    fn command_env_value(command: &StdCommand, name: &str) -> Option<OsString> {
        match command
            .get_envs()
            .filter(|(key, _)| *key == OsStr::new(name))
            .last()
        {
            Some((_, Some(value))) => Some(value.to_os_string()),
            Some((_, None)) => None,
            None => std::env::var_os(name),
        }
    }

    pub(super) fn split_path_environment(command: &StdCommand, name: &str) -> Vec<PathBuf> {
        command_env_value(command, name)
            .map(|value| std::env::split_paths(&value).collect())
            .unwrap_or_default()
    }

    fn resolve_from_worker_directory(path: PathBuf, cwd: &Path) -> PathBuf {
        if path.is_absolute() {
            path
        } else {
            cwd.join(path)
        }
    }

    fn resolved_path_environment(
        command: &StdCommand,
        name: &str,
        cwd: &Path,
    ) -> Vec<PathBuf> {
        split_path_environment(command, name)
            .into_iter()
            .map(|path| resolve_from_worker_directory(path, cwd))
            .collect()
    }

    pub(super) fn validate_worker_uid(uid: u32) -> io::Result<()> {
        if uid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "strict Asset Agent sandbox refuses to launch as root; run the Asset Agent as an unprivileged user",
            ));
        }
        Ok(())
    }

    pub(super) fn validate_strict_command(command: &StdCommand) -> io::Result<()> {
        let program_name = Path::new(command.get_program())
            .file_name()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if program_name.contains("blender")
            && !command
                .get_args()
                .any(|argument| argument == OsStr::new("--background"))
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "strict Asset Agent mode is headless-only; interactive Blender review requires resource mode because GUI socket access is denied",
            ));
        }
        Ok(())
    }

    pub(super) fn reject_credential_bearing_config(path: &Path, label: &str) -> io::Result<()> {
        if !path.is_file() {
            return Ok(());
        }
        let content = std::fs::read_to_string(path).map_err(|error| {
            io::Error::other(format!("Read {label} {}: {error}", path.display()))
        })?;
        let normalized = content.to_ascii_lowercase();
        let sensitive_markers = [
            "token",
            "password",
            "passwd",
            "_pass",
            "secret",
            "credential",
            "_auth",
            "api_key",
            "api-key",
            "apikey",
            "private_key",
            "access_key",
            "client_secret",
            "clientsecret",
            "refresh_token",
            "authtoken",
            "identitytoken",
            "credsstore",
            "credhelper",
            "\"auth\"",
            "database_url",
        ];
        let embedded_url_credentials = content.lines().any(|line| {
            line.split_once("://")
                .and_then(|(_, rest)| rest.split_once('@'))
                .is_some_and(|(userinfo, _)| userinfo.contains(':'))
        });
        if embedded_url_credentials
            || sensitive_markers
                .iter()
                .any(|marker| normalized.contains(marker))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "Strict sandbox refuses credential-bearing {label}: {}",
                    path.display()
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn reject_workspace_secrets(root: &Path) -> io::Result<()> {
        for relative in [
            ".ssh",
            ".aws",
            ".azure",
            ".gnupg",
            ".kube",
            ".docker",
            ".pki",
            ".password-store",
            ".config/gcloud",
            ".local/share/keyrings",
        ] {
            if root.join(relative).exists() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "Strict sandbox refuses workspace containing credential-store path: {}",
                        root.join(relative).display()
                    ),
                ));
            }
        }
        for (relative, label) in [
            (".env", "workspace environment file"),
            (".env.local", "workspace environment file"),
            (".env.production", "workspace environment file"),
            (".env.development", "workspace environment file"),
            (".env.test", "workspace environment file"),
            (".env.staging", "workspace environment file"),
            (".env.production.local", "workspace environment file"),
            (".env.development.local", "workspace environment file"),
            (".npmrc", "workspace npm configuration"),
            (".yarnrc.yml", "workspace Yarn configuration"),
            (".netrc", "workspace network credentials"),
            (".git-credentials", "workspace Git credentials"),
            (".pypirc", "workspace Python package credentials"),
            (".cargo/config", "workspace Cargo configuration"),
            (".cargo/config.toml", "workspace Cargo configuration"),
            (".cargo/credentials", "workspace Cargo credentials"),
            (".cargo/credentials.toml", "workspace Cargo credentials"),
            (".git/config", "workspace Git configuration"),
            (".docker/config.json", "workspace Docker credentials"),
            (".aws/credentials", "workspace cloud credentials"),
            (".azure/credentials", "workspace cloud credentials"),
            (".config/gcloud/application_default_credentials.json", "workspace cloud credentials"),
        ] {
            reject_credential_bearing_config(&root.join(relative), label)?;
        }
        Ok(())
    }

    pub(super) fn sanitize_strict_environment(command: &mut StdCommand, cwd: &Path) {
        const ALLOWED_ENV: &[&str] = &[
            "PATH",
            "USER",
            "LOGNAME",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "TZ",
            "TERM",
            "COLORTERM",
            "LD_LIBRARY_PATH",
            "PYTHONPATH",
            "PYTHONHOME",
            "VIRTUAL_ENV",
            "CONDA_PREFIX",
            "CARGO_HOME",
            "RUSTUP_HOME",
            "RUSTUP_TOOLCHAIN",
            "CARGO_TARGET_DIR",
            "CARGO_BUILD_TARGET",
            "RUSTFLAGS",
            "CARGO_ENCODED_RUSTFLAGS",
            "CARGO_TERM_COLOR",
            "BLENDER_USER_SCRIPTS",
            "BLENDER_SYSTEM_SCRIPTS",
            "BLENDER_SYSTEM_DATAFILES",
            "BLENDER_SYSTEM_RESOURCES",
            "BLENDER_USER_CONFIG",
            "BLENDER_USER_DATAFILES",
            "BLENDER_EXE",
            "OMP_NUM_THREADS",
            "CUDA_VISIBLE_DEVICES",
            "NVIDIA_VISIBLE_DEVICES",
            "VK_ICD_FILENAMES",
            "VK_LAYER_PATH",
            "CI",
            "PYTHONDONTWRITEBYTECODE",
            "CRAI_ASSET_MANIFEST",
            "CRAI_ASSET_SANDBOX_MODE",
            "CRAI_ASSET_SANDBOX_READ_PATHS",
            "CRAI_ASSET_SANDBOX_WRITE_PATHS",
            "CRAI_ASSET_SANDBOX_DEVICE_PATHS",
            "RUST_LOG",
            "RUST_BACKTRACE",
            "NODE_ENV",
        ];
        let inherited_home = command_env_value(command, "HOME")
            .map(PathBuf::from)
            .map(|path| resolve_from_worker_directory(path, cwd));
        let cargo_home = command_env_value(command, "CARGO_HOME")
            .map(PathBuf::from)
            .map(|path| resolve_from_worker_directory(path, cwd))
            .or_else(|| inherited_home.as_ref().map(|home| home.join(".cargo")));
        let rustup_home = command_env_value(command, "RUSTUP_HOME")
            .map(PathBuf::from)
            .map(|path| resolve_from_worker_directory(path, cwd))
            .or_else(|| inherited_home.as_ref().map(|home| home.join(".rustup")));

        let mut safe_environment = BTreeMap::new();
        for name in ALLOWED_ENV {
            if let Some(value) = command_env_value(command, name) {
                safe_environment.insert(OsString::from(*name), value);
            }
        }
        if let Some(path) = cargo_home {
            safe_environment.insert(OsString::from("CARGO_HOME"), path.into_os_string());
        }
        if let Some(path) = rustup_home {
            safe_environment.insert(OsString::from("RUSTUP_HOME"), path.into_os_string());
        }

        // Do not leak ambient cloud credentials, registry tokens, SSH agents,
        // dynamic-loader injection variables, or arbitrary host secrets.
        // HOME and XDG directories are moved into the writable job workspace.
        command.env_clear();
        for (name, value) in safe_environment {
            command.env(name, value);
        }
        command
            .env("HOME", cwd)
            .env("CARGO_NET_OFFLINE", "true")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .env("npm_config_cache", cwd.join(".npm-cache"))
            .env("XDG_CONFIG_HOME", cwd.join(".config"))
            .env("XDG_DATA_HOME", cwd.join(".local/share"))
            .env("XDG_CACHE_HOME", cwd.join(".cache"))
            .env("TMPDIR", cwd)
            .env("TMP", cwd)
            .env("TEMP", cwd);
    }

    pub(super) fn validate_gpu_device_path(path: &Path) -> io::Result<PathBuf> {
        use std::os::unix::fs::FileTypeExt;

        let canonical = std::fs::canonicalize(path).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("GPU device grant {} cannot be resolved: {error}", path.display()),
            )
        })?;
        let file_type = std::fs::metadata(&canonical)?.file_type();
        let name = canonical
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or_default();
        let in_device_tree = canonical.starts_with(Path::new("/dev"));
        let allowed_location = in_device_tree
            && (canonical.starts_with(Path::new("/dev/dri"))
                || name.starts_with("nvidia")
                || canonical == Path::new("/dev/kfd"));
        if !allowed_location || !file_type.is_char_device() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "GPU device grant must be an existing DRM render/card, NVIDIA, or /dev/kfd character device: {}",
                    canonical.display()
                ),
            ));
        }
        Ok(canonical)
    }

    pub(super) fn sandbox_write_access() -> BitFlags<AccessFs> {
        AccessFs::WriteFile
            | AccessFs::RemoveDir
            | AccessFs::RemoveFile
            | AccessFs::MakeDir
            | AccessFs::MakeReg
            | AccessFs::MakeSym
            | AccessFs::Refer
            | AccessFs::Truncate
    }

    fn merge_landlock_grant(
        grants: &mut BTreeMap<PathBuf, BitFlags<AccessFs>>,
        path: PathBuf,
        access: BitFlags<AccessFs>,
    ) {
        let entry = grants.entry(path).or_insert(BitFlags::EMPTY);
        *entry = *entry | access;
    }

    pub(super) fn build_landlock_ruleset(command: &StdCommand) -> io::Result<landlock::RulesetCreated> {
        validate_strict_command(command)?;
        let cwd = command.get_current_dir().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "strict Asset Agent sandbox requires an explicit worker working directory",
            )
        })?;
        validate_worker_uid(libc::geteuid())?;
        let cwd = writable_directory(cwd, "worker working directory")?;
        reject_workspace_secrets(&cwd)?;

        // ABI v5 includes IoctlDev as well as the filesystem rights through REFER/TRUNCATE.
        // HardRequirement makes an unsupported kernel a launch failure.
        let mut ruleset = Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_all(ABI::V5))
            .map_err(|error| io::Error::other(format!("Landlock filesystem policy: {error}")))?
            .handle_access(AccessNet::from_all(ABI::V4))
            .map_err(|error| io::Error::other(format!("Landlock network policy: {error}")))?
            .create()
            .map_err(|error| io::Error::other(format!("Create Landlock ruleset: {error}")))?;

        let mut read_paths = BTreeSet::new();
        let mut execution_paths = BTreeSet::new();
        let mut execution_files = BTreeSet::new();
        let mut device_paths = BTreeSet::new();
        let mut special_device_paths = BTreeSet::new();
        for system_path in [
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/usr/lib",
            "/usr/lib64",
            "/usr/share",
            "/usr/libexec",
            "/usr/local/lib",
        ] {
            add_optional_directory(&mut read_paths, system_path);
        }
        // Do not expose broad /etc, /proc, or /dev trees to same-UID workers.
        // Grant only common non-secret runtime configuration and harmless device nodes.
        for config_directory in [
            "/etc/fonts",
            "/etc/ld.so.conf.d",
            "/etc/ssl/certs",
            "/etc/vulkan",
        ] {
            add_optional_directory(&mut read_paths, config_directory);
        }
        for config_file in [
            "/etc/ld.so.cache",
            "/etc/ld.so.conf",
            "/etc/localtime",
            "/etc/locale.conf",
            "/etc/locale.alias",
            "/etc/nsswitch.conf",
            "/etc/passwd",
            "/etc/group",
            "/etc/hosts",
            "/etc/os-release",
        ] {
            add_optional_file(&mut read_paths, config_file);
        }
        for device in ["/dev/null", "/dev/zero", "/dev/random", "/dev/urandom"] {
            add_optional_char_device(&mut special_device_paths, device);
        }
        add_optional_directory(&mut execution_paths, "/dev");
        add_optional_directory(&mut execution_paths, "/dev/dri");
        // ELF interpreters commonly live in /lib or /lib64. These are
        // trusted system-owned runtime directories, separate from data roots.
        for runtime_path in ["/lib", "/lib64"] {
            add_optional_directory(&mut read_paths, runtime_path);
            add_optional_directory(&mut execution_paths, runtime_path);
        }

        // Resolve the executable and PATH roots before entering the child.
        // This grants executable/runtime files, not arbitrary writable access.
        let path_directories = resolved_path_environment(command, "PATH", &cwd);
        for path in &path_directories {
            add_optional_read_directory(&mut read_paths, path, "PATH directory")?;
            add_optional_read_directory(&mut execution_paths, path, "PATH execution directory")?;
        }
        let program = PathBuf::from(command.get_program());
        let resolved_program = if program.is_absolute() {
            std::fs::canonicalize(&program).ok()
        } else if program.components().count() > 1 {
            std::fs::canonicalize(cwd.join(&program)).ok()
        } else {
            path_directories
                .iter()
                .map(|directory| directory.join(&program))
                .find_map(|candidate| std::fs::canonicalize(candidate).ok())
        };
        if let Some(executable) = resolved_program {
            if let Some(parent) = executable.parent() {
                add_optional_read_directory(&mut read_paths, parent, "program runtime directory")?;
            }
            execution_files.insert(executable);
        }

        // Runtime libraries and language toolchains are explicit read-only
        // grants. Do not grant the entire home directory or Cargo credentials.
        for name in [
            "LD_LIBRARY_PATH",
            "PYTHONPATH",
            "PYTHONHOME",
            "BLENDER_USER_SCRIPTS",
            "BLENDER_SYSTEM_SCRIPTS",
            "BLENDER_SYSTEM_DATAFILES",
            "BLENDER_SYSTEM_RESOURCES",
            "BLENDER_USER_CONFIG",
            "BLENDER_USER_DATAFILES",
            "VIRTUAL_ENV",
            "CONDA_PREFIX",
        ] {
            for path in resolved_path_environment(command, name, &cwd) {
                add_optional_read_directory(&mut read_paths, path, name)?;
            }
        }
        let cargo_home = command_env_value(command, "CARGO_HOME")
            .map(PathBuf::from)
            .map(|path| resolve_from_worker_directory(path, &cwd))
            .or_else(|| {
                command_env_value(command, "HOME").map(|home| {
                    resolve_from_worker_directory(std::path::PathBuf::from(home), &cwd).join(".cargo")
                })
            });
        if let Some(cargo_home) = cargo_home {
            if cargo_home.is_dir() {
                let _ = readable_directory(&cargo_home, "Cargo home")?;
            }
            add_optional_read_directory(&mut read_paths, cargo_home.join("registry"), "Cargo registry")?;
            let cargo_bin = cargo_home.join("bin");
            add_optional_read_directory(&mut read_paths, &cargo_bin, "Cargo binary directory")?;
            add_optional_read_directory(&mut execution_paths, cargo_bin, "Cargo executable directory")?;
            for config in ["config", "config.toml"] {
                let path = cargo_home.join(config);
                reject_credential_bearing_config(&path, "Cargo configuration")?;
                if path.is_file() {
                    let canonical_file = std::fs::canonicalize(path)?;
                    read_paths.insert(canonical_file);
                }
            }
        }
        let rustup_home = command_env_value(command, "RUSTUP_HOME")
            .map(PathBuf::from)
            .map(|path| resolve_from_worker_directory(path, &cwd))
            .or_else(|| {
                command_env_value(command, "HOME").map(|home| {
                    resolve_from_worker_directory(std::path::PathBuf::from(home), &cwd).join(".rustup")
                })
            });
        if let Some(rustup_home) = rustup_home {
            if rustup_home.is_dir() {
                let _ = readable_directory(&rustup_home, "Rustup home")?;
            }
            let toolchains = rustup_home.join("toolchains");
            add_optional_read_directory(&mut read_paths, &toolchains, "Rust toolchain directory")?;
            add_optional_read_directory(&mut execution_paths, toolchains, "Rust toolchain executable directory")?;
        }

        // Explicit additional grants are path-separated and canonicalized.
        for path in resolved_path_environment(command, "CRAI_ASSET_SANDBOX_READ_PATHS", &cwd) {
            let canonical = readable_directory(&path, "sandbox read grant")?;
            reject_workspace_secrets(&canonical)?;
            read_paths.insert(canonical);
        }
        let mut write_paths = BTreeSet::new();
        write_paths.insert(cwd.clone());
        execution_paths.insert(cwd.clone());
        for path in resolved_path_environment(command, "CRAI_ASSET_SANDBOX_WRITE_PATHS", &cwd) {
            let canonical = writable_directory(&path, "sandbox write grant")?;
            reject_workspace_secrets(&canonical)?;
            write_paths.insert(canonical);
        }
        for path in resolved_path_environment(command, "CRAI_ASSET_SANDBOX_DEVICE_PATHS", &cwd) {
            let device = validate_gpu_device_path(&path)?;
            if let Some(parent) = device.parent() {
                add_optional_directory(&mut execution_paths, parent);
            }
            device_paths.insert(device);
        }
        if let Some(target_dir) = command_env_value(command, "CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .map(|path| resolve_from_worker_directory(path, &cwd))
        {
            let target_dir = writable_directory(&target_dir, "Cargo target directory")?;
            write_paths.insert(target_dir.clone());
            execution_paths.insert(target_dir);
        }

        // Re-check canonical grants after resolving symlinks from PATH,
        // toolchains, and explicit environment paths. Never expose credential stores.
        for path in read_paths
            .iter()
            .chain(write_paths.iter())
            .chain(execution_paths.iter())
            .chain(execution_files.iter())
            .chain(device_paths.iter())
            .chain(special_device_paths.iter())
        {
            if contains_sensitive_directory(path) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("Strict sandbox resolved a grant into a credential store: {}", path.display()),
                ));
            }
        }

        // Merge all rights by canonical path. Landlock's read-only directory
        // profile includes Execute for directory traversal; write rights remain
        // separate and do not implicitly grant execution.
        let mut grants: BTreeMap<PathBuf, BitFlags<AccessFs>> = BTreeMap::new();
        for path in read_paths {
            let access = if path.is_dir() {
                AccessFs::from_read(ABI::V5)
            } else {
                AccessFs::ReadFile.into()
            };
            merge_landlock_grant(&mut grants, path, access);
        }
        for path in execution_paths {
            merge_landlock_grant(&mut grants, path, AccessFs::Execute.into());
        }
        for path in execution_files {
            merge_landlock_grant(
                &mut grants,
                path,
                (AccessFs::ReadFile | AccessFs::Execute).into(),
            );
        }
        for path in write_paths {
            merge_landlock_grant(
                &mut grants,
                path,
                (AccessFs::from_read(ABI::V5) & !AccessFs::Execute) | sandbox_write_access(),
            );
        }
        for path in special_device_paths {
            let access = if path.file_name() == Some(OsStr::new("null")) {
                AccessFs::ReadFile | AccessFs::WriteFile
            } else {
                AccessFs::ReadFile.into()
            };
            merge_landlock_grant(&mut grants, path, access);
        }
        for path in device_paths {
            merge_landlock_grant(
                &mut grants,
                path,
                AccessFs::ReadFile | AccessFs::WriteFile | AccessFs::IoctlDev,
            );
        }

        for (path, access) in grants {
            let fd = PathFd::new(&path).map_err(|error| {
                io::Error::other(format!("Open sandbox grant {}: {error}", path.display()))
            })?;
            ruleset = ruleset
                .add_rule(PathBeneath::new(fd, access))
                .map_err(|error| {
                    io::Error::other(format!("Add sandbox grant {}: {error}", path.display()))
                })?;
        }
        Ok(ruleset)
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    pub(super) fn network_deny_filter() -> io::Result<Vec<SockFilter>> {
        // Deny socket creation and all common socket I/O/control syscalls.
        // The parent Asset Agent retains its own backend connection; only the
        // spawned worker and its descendants inherit this filter.
        let denied = [
            libc::SYS_socket,
            libc::SYS_socketpair,
            libc::SYS_connect,
            libc::SYS_bind,
            libc::SYS_listen,
            libc::SYS_accept,
            libc::SYS_accept4,
            libc::SYS_sendto,
            libc::SYS_recvfrom,
            libc::SYS_sendmsg,
            libc::SYS_recvmsg,
            libc::SYS_shutdown,
            libc::SYS_sendmmsg,
            libc::SYS_recvmmsg,
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
            libc::SYS_pidfd_open,
            libc::SYS_pidfd_getfd,
            libc::SYS_pidfd_send_signal,
            libc::SYS_kill,
            libc::SYS_tkill,
            libc::SYS_tgkill,
            libc::SYS_rt_sigqueueinfo,
            libc::SYS_rt_tgsigqueueinfo,
            libc::SYS_ptrace,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_mount,
            libc::SYS_umount2,
            libc::SYS_pivot_root,
            libc::SYS_fsopen,
            libc::SYS_fsconfig,
            libc::SYS_fsmount,
            libc::SYS_fspick,
            libc::SYS_move_mount,
            libc::SYS_open_tree,
            libc::SYS_mount_setattr,
            libc::SYS_setns,
            libc::SYS_unshare,
            libc::SYS_bpf,
            libc::SYS_perf_event_open,
            libc::SYS_kexec_load,
            libc::SYS_init_module,
            libc::SYS_finit_module,
            libc::SYS_delete_module,
            libc::SYS_reboot,
            libc::SYS_swapon,
            libc::SYS_swapoff,
            libc::SYS_userfaultfd,
            libc::SYS_keyctl,
            libc::SYS_add_key,
            libc::SYS_request_key,
            libc::SYS_open_by_handle_at,
            libc::SYS_name_to_handle_at,
            libc::SYS_capset,
            libc::SYS_setuid,
            libc::SYS_setgid,
            libc::SYS_setreuid,
            libc::SYS_setregid,
            libc::SYS_setresuid,
            libc::SYS_setresgid,
            libc::SYS_setgroups,
            libc::SYS_setfsuid,
            libc::SYS_setfsgid,
            libc::SYS_chroot,
        ];
        let mut filter = Vec::with_capacity(6 + denied.len() * 2);
        #[cfg(target_arch = "x86_64")]
        let expected_audit_arch = 0xc000_003e_u32; // AUDIT_ARCH_X86_64
        #[cfg(target_arch = "aarch64")]
        let expected_audit_arch = 0xc000_00b7_u32; // AUDIT_ARCH_AARCH64
        filter.push(SockFilter {
            code: BPF_LD_W_ABS,
            jt: 0,
            jf: 0,
            k: 4, // seccomp_data.arch
        });
        filter.push(SockFilter {
            code: BPF_JMP_JEQ_K,
            jt: 1,
            jf: 0,
            k: expected_audit_arch,
        });
        filter.push(SockFilter {
            code: BPF_RET_K,
            jt: 0,
            jf: 0,
            k: SECCOMP_RET_ERRNO | libc::EPERM as u32,
        });
        filter.push(SockFilter {
            code: BPF_LD_W_ABS,
            jt: 0,
            jf: 0,
            k: 0, // seccomp_data.nr
        });
        #[cfg(target_arch = "x86_64")]
        {
            // Reject the x32 syscall ABI as well as the native ABI. The
            // architecture check above also rejects compat-ABI syscalls.
            filter.push(SockFilter {
                code: BPF_JMP_JGE_K,
                jt: 0,
                jf: 1,
                k: 0x4000_0000,
            });
            filter.push(SockFilter {
                code: BPF_RET_K,
                jt: 0,
                jf: 0,
                k: SECCOMP_RET_ERRNO | libc::EPERM as u32,
            });
        }
        for syscall in denied {
            filter.push(SockFilter {
                code: BPF_JMP_JEQ_K,
                jt: 0,
                jf: 1,
                k: syscall as u32,
            });
            filter.push(SockFilter {
                code: BPF_RET_K,
                jt: 0,
                jf: 0,
                k: SECCOMP_RET_ERRNO | libc::EPERM as u32,
            });
        }
        filter.push(SockFilter {
            code: BPF_RET_K,
            jt: 0,
            jf: 0,
            k: SECCOMP_RET_ALLOW,
        });
        Ok(filter)
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    fn network_deny_filter() -> io::Result<Vec<SockFilter>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "strict Asset Agent sandbox currently supports Linux x86_64 and aarch64 only",
        ))
    }

    fn configure(command: &mut StdCommand) -> io::Result<()> {
        configure_with_mode(command, strict_sandbox_requested()?)
    }

    pub(super) fn configure_with_mode(command: &mut StdCommand, strict: bool) -> io::Result<()> {
        let memory = memory_limit_bytes()?;
        let cpu = cpu_limit_seconds()?;
        let landlock = if strict {
            Some(build_landlock_ruleset(command)?)
        } else {
            None
        };
        let network_filter = if strict { Some(network_deny_filter()?) } else { None };
        if strict {
            let cwd = command
                .get_current_dir()
                .map(Path::to_path_buf)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "strict Asset Agent sandbox requires an explicit worker working directory",
                    )
                })?;
            let cwd = writable_directory(&cwd, "worker working directory")?;
            command.current_dir(&cwd);
            sanitize_strict_environment(command, &cwd);
        }
        command.process_group(0);
        unsafe {
            command.pre_exec(move || {
                let memory_limit = RLimit {
                    current: memory,
                    maximum: memory,
                };
                let cpu_limit = RLimit {
                    current: cpu,
                    maximum: cpu,
                };
                let no_core = RLimit {
                    current: 0,
                    maximum: 0,
                };
                let nofile = RLimit {
                    current: 512,
                    maximum: 512,
                };
                for (resource, limit) in [
                    (RLIMIT_AS, &memory_limit),
                    (RLIMIT_CPU, &cpu_limit),
                    (RLIMIT_CORE, &no_core),
                    (RLIMIT_NOFILE, &nofile),
                ] {
                    if setrlimit(resource, limit) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                if prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if let Some(filter) = network_filter.as_ref() {
                    let program = SockFprog {
                        len: filter.len() as u16,
                        filter: filter.as_ptr(),
                    };
                    if prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program as *const SockFprog)
                        != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                }
                if let Some(ruleset) = landlock.take() {
                    ruleset
                        .restrict_self()
                        .map_err(|_| io::Error::from_raw_os_error(libc::EPERM))?;
                }
                Ok(())
            });
        }
        Ok(())
    }

    pub fn quota_requested() -> bool {
        true
    }

    pub fn prepare_async(command: &mut Command) -> Result<(), String> {
        configure(command.as_std_mut()).map_err(|error| error.to_string())
    }

    pub fn prepare_std(command: &mut StdCommand) -> Result<(), String> {
        configure(command).map_err(|error| error.to_string())
    }

    pub struct JobGuard {
        process_group: i32,
        preserve_on_drop: bool,
    }

    impl JobGuard {
        pub fn terminate(&self) {
            unsafe {
                let _ = kill(-self.process_group, SIGKILL);
            }
        }
    }

    pub fn attach(process_id: u32) -> Result<Option<JobGuard>, String> {
        if process_id == 0 || process_id > i32::MAX as u32 {
            return Err("Invalid Linux Asset Agent process ID".into());
        }
        Ok(Some(JobGuard {
            process_group: process_id as i32,
            preserve_on_drop: false,
        }))
    }

    pub fn terminate(guard: Option<&JobGuard>) {
        if let Some(guard) = guard {
            guard.terminate();
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            if !self.preserve_on_drop {
                unsafe {
                    let _ = kill(-self.process_group, SIGKILL);
                }
            }
        }
    }

    pub fn preserve(guard: Option<JobGuard>) -> Result<(), String> {
        if let Some(mut guard) = guard {
            guard.preserve_on_drop = true;
        }
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    use std::process::Command as StdCommand;
    use tokio::process::Command;

    pub struct JobGuard;

    pub fn quota_requested() -> bool {
        false
    }
    pub fn prepare_async(_: &mut Command) -> Result<(), String> {
        Ok(())
    }
    pub fn prepare_std(_: &mut StdCommand) -> Result<(), String> {
        Ok(())
    }
    pub fn attach(_: u32) -> Result<Option<JobGuard>, String> {
        Ok(None)
    }
    pub fn terminate(_: Option<&JobGuard>) {}
}

#[cfg(windows)]
pub use platform::{attach, prepare_async, prepare_std, quota_requested, terminate, JobGuard};
#[cfg(target_os = "linux")]
pub use platform::{attach, prepare_async, prepare_std, quota_requested, terminate, JobGuard};
#[cfg(not(any(windows, target_os = "linux")))]
pub use platform::{attach, prepare_async, prepare_std, quota_requested, terminate, JobGuard};

#[cfg(windows)]
pub fn preserve_process(guard: Option<JobGuard>) -> Result<(), String> {
    match guard {
        Some(guard) => guard.preserve_process().map_err(|error| error.to_string()),
        None => Ok(()),
    }
}

#[cfg(target_os = "linux")]
pub fn preserve_process(guard: Option<JobGuard>) -> Result<(), String> {
    platform::preserve(guard)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn preserve_process(_guard: Option<JobGuard>) -> Result<(), String> {
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod linux_quota_execution_tests {
    use std::process::Command;

    #[test]
    fn command_level_sandbox_path_grants_are_used_by_policy_builder() {
        use super::platform::split_path_environment;
        let grant = std::env::temp_dir().join(format!("crai-command-grant-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&grant).unwrap();
        let mut command = Command::new("sh");
        command.env("CRAI_ASSET_SANDBOX_READ_PATHS", &grant);
        assert_eq!(
            split_path_environment(&command, "CRAI_ASSET_SANDBOX_READ_PATHS"),
            vec![grant.clone()]
        );
        std::fs::remove_dir_all(grant).unwrap();
    }

    #[test]
    fn strict_sandbox_refuses_root_execution_context() {
        use super::platform::validate_worker_uid;
        assert!(validate_worker_uid(0).is_err());
        assert!(validate_worker_uid(1000).is_ok());
    }

    #[test]
    fn strict_sandbox_requires_an_explicit_worker_working_directory() {
        use super::platform::build_landlock_ruleset;
        let command = Command::new("sh");
        let error = match build_landlock_ruleset(&command) {
            Err(error) => error,
            Ok(_) => panic!("strict sandbox unexpectedly accepted an implicit working directory"),
        };
        assert!(error.to_string().contains("explicit worker working directory"));
    }

    #[test]
    fn strict_sandbox_rejects_interactive_blender_and_allows_background_mode() {
        use super::platform::validate_strict_command;
        let interactive = Command::new("blender");
        assert!(validate_strict_command(&interactive).is_err());

        let mut background = Command::new("blender");
        background.arg("--background");
        assert!(validate_strict_command(&background).is_ok());
    }

    #[test]
    fn strict_sandbox_environment_drops_unapproved_host_secrets() {
        use super::platform::sanitize_strict_environment;
        use std::collections::BTreeSet;

        let work = std::env::temp_dir().join(format!("crai-env-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&work).unwrap();
        let mut command = Command::new("sh");
        command
            .env("AWS_SECRET_ACCESS_KEY", "do-not-forward")
            .env("LD_PRELOAD", "/tmp/evil.so")
            .env("CRAI_TEST_SECRET", "do-not-forward")
            .env("CARGO_TERM_COLOR", "never")
            .env("CRAI_ASSET_MANIFEST", "manifest.json");
        sanitize_strict_environment(&mut command, &work);

        let names = command
            .get_envs()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect::<BTreeSet<_>>();
        assert!(!names.contains("AWS_SECRET_ACCESS_KEY"));
        assert!(!names.contains("LD_PRELOAD"));
        assert!(!names.contains("CRAI_TEST_SECRET"));
        assert!(names.contains("CARGO_TERM_COLOR"));
        assert!(names.contains("CRAI_ASSET_MANIFEST"));
        assert!(names.contains("CARGO_NET_OFFLINE"));
        assert!(names.contains("npm_config_cache"));
        assert!(names.contains("TMPDIR"));
        let home = command
            .get_envs()
            .filter(|(name, _)| *name == std::ffi::OsStr::new("HOME"))
            .last()
            .and_then(|(_, value)| value)
            .expect("strict worker HOME must be explicit");
        assert_eq!(std::path::PathBuf::from(home), work);
        let xdg_config = command
            .get_envs()
            .filter(|(name, _)| *name == std::ffi::OsStr::new("XDG_CONFIG_HOME"))
            .last()
            .and_then(|(_, value)| value)
            .expect("strict worker XDG_CONFIG_HOME must be explicit");
        assert_eq!(std::path::PathBuf::from(xdg_config), work.join(".config"));
        std::fs::remove_dir_all(work).unwrap();
    }

    #[test]
    fn strict_sandbox_rejects_workspace_credential_store_directories() {
        use super::platform::reject_workspace_secrets;
        let root = std::env::temp_dir().join(format!("crai-credential-dir-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".ssh")).unwrap();
        assert!(reject_workspace_secrets(&root).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn strict_sandbox_rejects_credential_bearing_config_files() {
        use super::platform::reject_credential_bearing_config;
        let path = std::env::temp_dir().join(format!("crai-config-test-{}.toml", uuid::Uuid::new_v4()));
        std::fs::write(&path, "[registries.private]\ntoken = \"secret\"\n").unwrap();
        assert!(reject_credential_bearing_config(&path, "test Cargo config").is_err());
        std::fs::write(&path, "[net]\noffline = true\n").unwrap();
        assert!(reject_credential_bearing_config(&path, "test Cargo config").is_ok());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn strict_sandbox_mode_is_opt_in_and_invalid_values_fail_closed() {
        use super::platform::parse_sandbox_mode;
        assert_eq!(parse_sandbox_mode(None).unwrap(), false);
        assert_eq!(parse_sandbox_mode(Some("resource")).unwrap(), false);
        assert_eq!(parse_sandbox_mode(Some("quotas")).unwrap(), false);
        assert_eq!(parse_sandbox_mode(Some("required")).unwrap(), true);
        assert_eq!(parse_sandbox_mode(Some("strict")).unwrap(), true);
        assert!(parse_sandbox_mode(Some("best-effort")).is_err());
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn strict_sandbox_seccomp_filter_denies_network_and_privileged_syscalls() {
        use super::platform::{network_deny_filter, BPF_JMP_JEQ_K};
        let filter = network_deny_filter().expect("build strict network filter");
        for syscall in [
            libc::SYS_socket,
            libc::SYS_socketpair,
            libc::SYS_connect,
            libc::SYS_bind,
            libc::SYS_listen,
            libc::SYS_accept,
            libc::SYS_accept4,
            libc::SYS_sendto,
            libc::SYS_recvfrom,
            libc::SYS_sendmsg,
            libc::SYS_recvmsg,
            libc::SYS_shutdown,
            libc::SYS_sendmmsg,
            libc::SYS_recvmmsg,
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
            libc::SYS_pidfd_open,
            libc::SYS_pidfd_getfd,
            libc::SYS_pidfd_send_signal,
            libc::SYS_kill,
            libc::SYS_tkill,
            libc::SYS_tgkill,
            libc::SYS_rt_sigqueueinfo,
            libc::SYS_rt_tgsigqueueinfo,
            libc::SYS_ptrace,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_mount,
            libc::SYS_umount2,
            libc::SYS_pivot_root,
            libc::SYS_fsopen,
            libc::SYS_fsconfig,
            libc::SYS_fsmount,
            libc::SYS_fspick,
            libc::SYS_move_mount,
            libc::SYS_open_tree,
            libc::SYS_mount_setattr,
            libc::SYS_setns,
            libc::SYS_unshare,
            libc::SYS_bpf,
            libc::SYS_perf_event_open,
            libc::SYS_kexec_load,
            libc::SYS_init_module,
            libc::SYS_finit_module,
            libc::SYS_delete_module,
            libc::SYS_reboot,
            libc::SYS_swapon,
            libc::SYS_swapoff,
            libc::SYS_userfaultfd,
            libc::SYS_keyctl,
            libc::SYS_add_key,
            libc::SYS_request_key,
            libc::SYS_open_by_handle_at,
            libc::SYS_name_to_handle_at,
            libc::SYS_capset,
            libc::SYS_setuid,
            libc::SYS_setgid,
            libc::SYS_setreuid,
            libc::SYS_setregid,
            libc::SYS_setresuid,
            libc::SYS_setresgid,
            libc::SYS_setgroups,
            libc::SYS_setfsuid,
            libc::SYS_setfsgid,
            libc::SYS_chroot,
        ] {
            assert!(
                filter.iter().any(|instruction| {
                    instruction.code == BPF_JMP_JEQ_K && instruction.k == syscall as u32
                }),
                "missing seccomp denial for syscall {syscall}"
            );
        }
        assert_eq!(filter.last().unwrap().k, super::platform::SECCOMP_RET_ALLOW);
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn strict_sandbox_denies_socket_and_signal_syscalls_at_runtime() {
        use super::platform::{configure_with_mode, landlock_v5_supported};
        use std::fs;

        if libc::geteuid() == 0 {
            eprintln!("skipping seccomp execution test: strict mode intentionally refuses root");
            return;
        }
        if !landlock_v5_supported() {
            eprintln!("skipping seccomp execution test: required Landlock ABI is unavailable");
            return;
        }

        let root = std::env::temp_dir().join(format!("crai-seccomp-test-{}", uuid::Uuid::new_v4()));
        let work = root.join("work");
        let home = root.join("home");
        let cargo_home = root.join("cargo-home");
        let rustup_home = root.join("rustup-home");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cargo_home).unwrap();
        fs::create_dir_all(&rustup_home).unwrap();

        let mut command = Command::new("python3");
        command
            .arg("-c")
            .arg(
                "import errno, os, signal, socket;\ntry:\n socket.socket(socket.AF_INET, socket.SOCK_STREAM)\nexcept OSError as error:\n if error.errno != errno.EPERM: raise SystemExit(2)\nelse:\n raise SystemExit(3)\ntry:\n os.kill(os.getpid(), signal.SIGTERM)\nexcept OSError as error:\n raise SystemExit(0 if error.errno == errno.EPERM else 4)\nraise SystemExit(5)",
            )
            .current_dir(&work)
            .env("HOME", &home)
            .env("CARGO_HOME", &cargo_home)
            .env("RUSTUP_HOME", &rustup_home);
        configure_with_mode(&mut command, true).expect("configure strict network policy");
        let output = match command.output() {
            Ok(output) => output,
            Err(error) if error.raw_os_error() == Some(libc::EPERM) => {
                eprintln!("skipping seccomp execution test: host policy blocks seccomp filter installation");
                fs::remove_dir_all(root).unwrap();
                return;
            }
            Err(error) => panic!("spawn strict network test child: {error}"),
        };
        assert!(
            output.status.success(),
            "socket and signal syscalls were not denied with EPERM: stdout={}, stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    #[test]
    fn strict_sandbox_denies_reads_outside_the_granted_workspace() {
        use super::platform::{configure_with_mode, landlock_v5_supported};
        use std::fs;

        if libc::geteuid() == 0 {
            eprintln!("skipping filesystem confinement test: strict mode intentionally refuses root");
            return;
        }
        if !landlock_v5_supported() {
            eprintln!("skipping Landlock ABI v5 execution test: kernel does not support required ABI");
            return;
        }

        let root = std::env::temp_dir().join(format!("crai-landlock-test-{}", uuid::Uuid::new_v4()));
        let work = root.join("work");
        let home = root.join("home");
        let cargo_home = root.join("cargo-home");
        let rustup_home = root.join("rustup-home");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cargo_home).unwrap();
        fs::create_dir_all(&rustup_home).unwrap();
        fs::write(root.join("secret.txt"), "outside-secret").unwrap();

        let mut command = Command::new("/bin/sh");
        command
            .arg("-c")
            .arg("command -v cat >/dev/null || exit 18; printf readable > readable.txt; cat readable.txt >/dev/null || exit 19; if cat ../secret.txt >/dev/null 2>&1; then exit 17; fi; if cat /proc/self/environ >/dev/null 2>&1; then exit 16; fi; printf allowed > allowed.txt")
            .current_dir(&work)
            .env("HOME", &home)
            .env("CARGO_HOME", &cargo_home)
            .env("RUSTUP_HOME", &rustup_home);
        configure_with_mode(&mut command, true).expect("configure strict Landlock/seccomp policy");
        let output = match command.output() {
            Ok(output) => output,
            Err(error) if error.raw_os_error() == Some(libc::EPERM) => {
                eprintln!("skipping filesystem confinement test: host policy blocks strict sandbox installation");
                fs::remove_dir_all(root).unwrap();
                return;
            }
            Err(error) => panic!("spawn strict sandbox child: {error}"),
        };
        assert!(
            output.status.success(),
            "strict worker did not complete as expected: stdout={}, stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_to_string(work.join("allowed.txt")).unwrap(), "allowed");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn strict_sandbox_rejects_sensitive_credential_store_paths() {
        use super::platform::contains_sensitive_directory;
        for path in [
            "/home/user/.ssh",
            "/home/user/.aws/credentials",
            "/workspace/.docker",
            "/workspace/.config/gcloud",
            "/workspace/.local/share/keyrings",
        ] {
            assert!(
                contains_sensitive_directory(std::path::Path::new(path)),
                "credential store path {path} must not be granted"
            );
        }
    }

    #[test]
    fn strict_sandbox_refuses_broad_read_roots() {
        use super::platform::readable_directory;
        for path in ["/", "/etc", "/proc", "/dev", "/sys", "/run", "/usr", "/home", "/tmp", "/var"] {
            assert!(
                readable_directory(std::path::Path::new(path), "test read grant").is_err(),
                "broad system path {path} must not become readable"
            );
        }
    }

    #[test]
    fn strict_sandbox_refuses_filesystem_root_and_system_write_grants() {
        use super::platform::writable_directory;
        for path in ["/", "/etc", "/usr", "/bin", "/lib", "/dev", "/proc", "/sys", "/run", "/root", "/home", "/tmp", "/var", "/opt", "/mnt"] {
            assert!(
                writable_directory(std::path::Path::new(path), "test grant").is_err(),
                "system path {path} must not become writable"
            );
        }
    }

    #[test]
    fn strict_sandbox_device_grants_are_limited_to_gpu_device_nodes() {
        use super::platform::validate_gpu_device_path;
        assert!(validate_gpu_device_path(std::path::Path::new("/etc/passwd")).is_err());
        assert!(validate_gpu_device_path(std::path::Path::new("/dev/null")).is_err());
    }

    #[test]
    fn strict_sandbox_write_rights_exclude_device_and_socket_creation() {
        use super::platform::sandbox_write_access;
        use landlock::AccessFs;
        for forbidden in [
            AccessFs::MakeChar,
            AccessFs::MakeBlock,
            AccessFs::MakeSock,
            AccessFs::MakeFifo,
            AccessFs::IoctlDev,
        ] {
            assert!(
                (sandbox_write_access() & forbidden).is_empty(),
                "writable job paths must not grant {forbidden:?}"
            );
        }
    }

    #[test]
    fn effective_cgroup_memory_limit_includes_restrictive_ancestors() {
        use super::platform::read_cgroup_hierarchy_limit;
        use std::{fs, path::PathBuf};

        let root = std::env::temp_dir().join(format!("crai-cgroup-test-{}", uuid::Uuid::new_v4()));
        let leaf = root.join("parent").join("leaf");
        fs::create_dir_all(&leaf).unwrap();
        fs::write(root.join("memory.max"), "max").unwrap();
        fs::write(root.join("parent").join("memory.max"), "536870912").unwrap();
        fs::write(leaf.join("memory.max"), "max").unwrap();

        let effective = read_cgroup_hierarchy_limit(
            &leaf,
            &root,
            "memory.max",
            None,
        );
        assert_eq!(effective, Some(536_870_912));

        let escaped = PathBuf::from(&root).join("parent").join("..").join("outside");
        assert_eq!(
            read_cgroup_hierarchy_limit(&escaped, &root, "memory.max", None),
            None,
            "cgroup membership must not escape its hierarchy root"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cgroup_v1_unlimited_sentinel_is_ignored() {
        use super::platform::read_cgroup_hierarchy_limit;
        use std::fs;

        let root = std::env::temp_dir().join(format!("crai-cgroup-v1-test-{}", uuid::Uuid::new_v4()));
        let leaf = root.join("nested");
        fs::create_dir_all(&leaf).unwrap();
        fs::write(root.join("memory.limit_in_bytes"), (1u64 << 62).to_string()).unwrap();
        fs::write(leaf.join("memory.limit_in_bytes"), (1u64 << 62).to_string()).unwrap();
        assert_eq!(
            read_cgroup_hierarchy_limit(&leaf, &root, "memory.limit_in_bytes", Some(1u64 << 60)),
            None
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn process_group_guard_terminates_worker_and_descendants() {
        use super::{attach, platform::configure_with_mode};
        use std::{
            io::BufRead,
            process::{Command, Stdio},
            thread,
            time::Duration,
        };

        let mut command = Command::new("sh");
        command
            .args(["-c", "sleep 60 & child=$!; echo $child; wait"])
            .stdout(Stdio::piped());
        configure_with_mode(&mut command, false).expect("configure Linux worker quotas");
        let mut child = command.spawn().expect("spawn worker process group");
        let mut child_stdout = child.stdout.take().expect("capture worker stdout");
        let mut descendant_line = String::new();
        child_stdout
            .read_line(&mut descendant_line)
            .expect("read descendant PID");
        let descendant_pid = descendant_line.trim().parse::<i32>().unwrap();
        assert_eq!(unsafe { libc::kill(descendant_pid, 0) }, 0, "descendant must exist before termination");
        let process_state = |pid: i32| {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| stat.rsplit_once(')').map(|(_, fields)| fields.trim().to_string()))
                .and_then(|fields| fields.split_whitespace().next().map(str::to_owned))
        };
        assert!(
            !matches!(process_state(descendant_pid).as_deref(), Some("Z" | "X")),
            "descendant must be running before termination"
        );

        let guard = attach(child.id().expect("worker PID")).unwrap().unwrap();
        guard.terminate();
        let status = child.wait().expect("wait for terminated worker");
        assert!(!status.success(), "worker should be terminated by SIGKILL");

        let mut descendant_terminated = false;
        for _ in 0..100 {
            let state = process_state(descendant_pid);
            if state.is_none() || matches!(state.as_deref(), Some("Z" | "X")) {
                descendant_terminated = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            descendant_terminated,
            "worker descendant {descendant_pid} survived process-group termination"
        );
    }

    #[test]
    fn spawned_child_receives_kernel_resource_limits_and_process_group_isolation() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            r#"printf 'AS_LIMIT_KIB='; ulimit -v; printf 'CPU_LIMIT_SECONDS='; ulimit -t; printf 'NO_NEW_PRIVS='; awk '/^NoNewPrivs:/ {print $2}' /proc/self/status; read -r pid comm state ppid pgid rest < /proc/self/stat; printf 'PID=%s\nPGID=%s\n' "$pid" "$pgid""#,
        ]);
        super::platform::configure_with_mode(&mut command, false)
            .expect("configure Linux child resource limits");
        let output = command.output().expect("spawn quota-limited child");
        assert!(
            output.status.success(),
            "quota-limited child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("child output must be UTF-8");
        let value = |key: &str| -> u64 {
            stdout
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .and_then(|raw| raw.trim().parse().ok())
                .unwrap_or_else(|| panic!("missing or invalid {key} in child output: {stdout}"))
        };
        assert!(value("AS_LIMIT_KIB=") > 0, "RLIMIT_AS must be finite");
        assert!(value("CPU_LIMIT_SECONDS=") > 0, "RLIMIT_CPU must be finite");
        assert_eq!(
            value("NO_NEW_PRIVS="),
            1,
            "PR_SET_NO_NEW_PRIVS must be active"
        );
        assert_eq!(
            value("PID="),
            value("PGID="),
            "the child must be isolated in its own process group"
        );
    }
}
