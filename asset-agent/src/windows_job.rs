#[cfg(windows)]
mod platform {
    use std::{ffi::c_void, io, os::windows::process::CommandExt, process::Command as StdCommand};
    use tokio::process::Command;

    type Handle = *mut c_void;
    #[cfg(test)]
    const JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION: u32 = 1;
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
    #[cfg(test)]
    #[repr(C)]
    struct BasicAccountingInformation {
        total_user_time: i64,
        total_kernel_time: i64,
        this_period_total_user_time: i64,
        this_period_total_kernel_time: i64,
        total_page_fault_count: u32,
        total_processes: u32,
        active_processes: u32,
        total_terminated_processes: u32,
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
        #[cfg(test)]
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
                "CRAI_ASSET_SANDBOX_MODE=required forbids the generic worker launcher; use the native AppContainer supervisor".into()
            ),
            _ => Err("CRAI_ASSET_SANDBOX_MODE must be resource or required".into()),
        }
    }

    fn reject_unsupported_strict_mode() -> Result<(), String> {
        validate_windows_sandbox_mode(std::env::var("CRAI_ASSET_SANDBOX_MODE").ok().as_deref())
    }

    pub fn prepare_async(command: &mut Command) -> Result<(), String> {
        reject_unsupported_strict_mode()?;
        const CREATE_SUSPENDED: u32 = 0x00000004;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command
            .as_std_mut()
            .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
        Ok(())
    }

    fn validate_supervisor_mode(value: Option<&str>) -> Result<(), String> {
        match value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "required" | "strict" => Ok(()),
            _ => Err(
                "The AppContainer supervisor is reserved for required/strict sandbox mode".into(),
            ),
        }
    }

    // Reserved for the trusted AppContainer supervisor. The supervisor is
    // suspended and attached to a kill-on-close Job before it can launch work.
    pub fn prepare_supervisor_async(command: &mut Command) -> Result<(), String> {
        validate_supervisor_mode(std::env::var("CRAI_ASSET_SANDBOX_MODE").ok().as_deref())?;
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
        kill_on_drop: bool,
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
            Self::attach_handle_with_active_process_limit(process, None)
        }

        fn attach_handle_with_active_process_limit(
            process: Handle,
            active_process_limit_override: Option<u32>,
        ) -> io::Result<Self> {
            Self::attach_handle_with_limits(process, active_process_limit_override, None, None)
        }

        fn attach_handle_with_limits(
            process: Handle,
            active_process_limit_override: Option<u32>,
            memory_limit_override: Option<usize>,
            cpu_rate_override: Option<u32>,
        ) -> io::Result<Self> {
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
                kill_on_drop: true,
            };
            let configured = (|| {
                let memory_limit = match memory_limit_override {
                    Some(limit) if limit > 0 => Some(limit),
                    Some(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "Memory limit override must be positive",
                        ))
                    }
                    None => memory_limit_bytes()?,
                };
                let cpu_rate = match cpu_rate_override {
                    Some(rate) if (1..=10_000).contains(&rate) => Some(rate),
                    Some(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "CPU rate override must be between 1 and 10000",
                        ))
                    }
                    None => cpu_rate()?,
                };
                let active_process_limit = match active_process_limit_override {
                    Some(limit) => limit,
                    None => active_process_limit()?,
                };
                if !(1..=1024).contains(&active_process_limit) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Active process limit override must be between 1 and 1024",
                    ));
                }
                let mut flags =
                    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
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
        pub fn preserve_process(&mut self) -> io::Result<()> {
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
            // All quotas are now preserved and KILL_ON_JOB_CLOSE has been
            // removed. Dropping this guard must no longer terminate Blender.
            self.kill_on_drop = false;
            Ok(())
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    // Explicitly terminate owned workers before releasing the
                    // handle. KILL_ON_JOB_CLOSE remains a kernel-level fallback.
                    if self.assigned && self.kill_on_drop {
                        let _ = TerminateJobObject(self.handle, 1);
                    }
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
        fn supervisor_launcher_is_only_available_in_required_mode() {
            assert!(validate_supervisor_mode(Some("required")).is_ok());
            assert!(validate_supervisor_mode(Some("strict")).is_ok());
            assert!(validate_supervisor_mode(Some("resource")).is_err());
            assert!(validate_supervisor_mode(None).is_err());
        }

        #[test]
        fn closing_job_guard_terminates_the_contained_worker_process() {
            let system_root =
                std::env::var_os("SystemRoot").expect("SystemRoot must be set on Windows");
            let ping = std::path::PathBuf::from(system_root)
                .join("System32")
                .join("ping.exe");
            let mut command = StdCommand::new(ping);
            command.args(["-n", "60", "127.0.0.1"]);
            prepare_std(&mut command).expect("prepare suspended Windows worker");
            let mut child = command.spawn().expect("spawn suspended Windows worker");
            let guard = JobGuard::attach(child.id())
                .expect("assign worker to a configured Job Object before resume");
            assert!(
                child.try_wait().expect("check resumed worker").is_none(),
                "worker exited before JobGuard was dropped"
            );

            // KILL_ON_JOB_CLOSE is the cancellation fallback when the Agent
            // drops the worker guard. The child must not survive that boundary.
            drop(guard);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match child.try_wait().expect("query worker exit status") {
                    Some(status) => {
                        assert!(!status.success(), "worker unexpectedly completed normally");
                        break;
                    }
                    None if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                    None => {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("worker survived Job Object handle closure");
                    }
                }
            }
        }

        #[test]
        fn job_object_rejects_a_child_when_active_process_limit_is_exceeded() {
            let system_root =
                std::env::var_os("SystemRoot").expect("SystemRoot must be set on Windows");
            let powershell = std::path::PathBuf::from(&system_root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            let mut command = StdCommand::new(powershell);
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "try { [void][Diagnostics.Process]::Start('ping.exe','-n 30 127.0.0.1') } catch { }; Start-Sleep -Seconds 5",
            ]);
            prepare_std(&mut command).expect("prepare suspended process-limit probe");
            let mut child = command
                .spawn()
                .expect("spawn suspended process-limit probe");
            let process = unsafe {
                OpenProcess(
                    PROCESS_TERMINATE
                        | PROCESS_SET_QUOTA
                        | PROCESS_QUERY_INFORMATION
                        | PROCESS_SUSPEND_RESUME,
                    0,
                    child.id(),
                )
            };
            assert!(
                !process.is_null(),
                "OpenProcess failed for process-limit probe"
            );
            let guard = JobGuard::attach_handle_with_active_process_limit(process, Some(1));
            unsafe {
                CloseHandle(process);
            }
            let guard = guard.expect("attach process-limit probe to one-process Job Object");

            std::thread::sleep(std::time::Duration::from_millis(250));
            let mut accounting = BasicAccountingInformation {
                total_user_time: 0,
                total_kernel_time: 0,
                this_period_total_user_time: 0,
                this_period_total_kernel_time: 0,
                total_page_fault_count: 0,
                total_processes: 0,
                active_processes: 0,
                total_terminated_processes: 0,
            };
            let mut returned = 0u32;
            let queried = unsafe {
                QueryInformationJobObject(
                    guard.handle,
                    JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
                    &mut accounting as *mut _ as *mut c_void,
                    std::mem::size_of::<BasicAccountingInformation>() as u32,
                    &mut returned,
                )
            };
            assert_ne!(queried, 0, "QueryInformationJobObject(accounting) failed");
            assert_eq!(
                accounting.active_processes, 1,
                "Job Object active-process ceiling did not reject the attempted child process"
            );

            guard.terminate();
            let _ = child.wait();
        }

        #[test]
        fn job_object_cpu_hard_cap_throttles_a_parallel_worker() {
            let system_root =
                std::env::var_os("SystemRoot").expect("SystemRoot must be set on Windows");
            let powershell = std::path::PathBuf::from(system_root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            let mut command = StdCommand::new(powershell);
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Add-Type -TypeDefinition 'using System; using System.Threading.Tasks; public static class CraiCpuQuotaProbe { public static void Run(int seconds) { var until = DateTime.UtcNow.AddSeconds(seconds); Parallel.For(0, Environment.ProcessorCount * 2, i => { double value = i + 123.456; while (DateTime.UtcNow < until) value = Math.Sqrt(value + 1.0); GC.KeepAlive(value); }); } }'; [CraiCpuQuotaProbe]::Run(8)",
            ]);
            prepare_std(&mut command).expect("prepare suspended CPU quota probe");
            let mut child = command.spawn().expect("spawn suspended CPU quota probe");
            let process = unsafe {
                OpenProcess(
                    PROCESS_TERMINATE
                        | PROCESS_SET_QUOTA
                        | PROCESS_QUERY_INFORMATION
                        | PROCESS_SUSPEND_RESUME,
                    0,
                    child.id(),
                )
            };
            assert!(!process.is_null(), "OpenProcess failed for CPU quota probe");
            let guard = JobGuard::attach_handle_with_limits(
                process,
                Some(4),
                Some(512usize * 1024 * 1024),
                Some(1000),
            );
            unsafe {
                CloseHandle(process);
            }
            let guard = guard.expect("attach CPU quota probe to 10-percent Job Object");
            assert_eq!(guard.cpu_rate, Some(1000));

            let started = std::time::Instant::now();
            let status = child.wait().expect("wait for CPU quota worker");
            let elapsed = started.elapsed().as_secs_f64();
            assert!(status.success(), "CPU quota probe failed: {status}");

            let mut accounting = BasicAccountingInformation {
                total_user_time: 0,
                total_kernel_time: 0,
                this_period_total_user_time: 0,
                this_period_total_kernel_time: 0,
                total_page_fault_count: 0,
                total_processes: 0,
                active_processes: 0,
                total_terminated_processes: 0,
            };
            let mut returned = 0u32;
            let queried = unsafe {
                QueryInformationJobObject(
                    guard.handle,
                    JOB_OBJECT_BASIC_ACCOUNTING_INFORMATION,
                    &mut accounting as *mut _ as *mut c_void,
                    std::mem::size_of::<BasicAccountingInformation>() as u32,
                    &mut returned,
                )
            };
            assert_ne!(
                queried, 0,
                "QueryInformationJobObject(CPU accounting) failed"
            );
            let cpu_seconds =
                (accounting.total_user_time + accounting.total_kernel_time) as f64 / 10_000_000.0;
            let processor_count = std::thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(1) as f64;
            let allowed_cpu_seconds = processor_count * 0.10 * elapsed * 1.5 + 1.0;
            assert!(
                cpu_seconds > 0.1,
                "CPU quota probe did not perform measurable CPU work"
            );
            assert!(
                cpu_seconds <= allowed_cpu_seconds,
                "Job Object CPU hard cap was exceeded: {cpu_seconds:.3}s CPU over {elapsed:.3}s wall time; allowed {allowed_cpu_seconds:.3}s"
            );
        }

        #[test]
        fn job_object_enforces_a_finite_memory_limit_against_worker_allocation() {
            let system_root =
                std::env::var_os("SystemRoot").expect("SystemRoot must be set on Windows");
            let powershell = std::path::PathBuf::from(system_root)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe");
            let mut command = StdCommand::new(powershell);
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$ErrorActionPreference='Stop'; try { $buffers = [System.Collections.Generic.List[byte[]]]::new(); for ($i = 0; $i -lt 64; $i++) { $buffer = [byte[]]::new(16777216); for ($offset = 0; $offset -lt $buffer.Length; $offset += 4096) { $buffer[$offset] = 1 }; $buffers.Add($buffer) }; [GC]::KeepAlive($buffers); Start-Sleep -Seconds 30 } catch { exit 42 }",
            ]);
            prepare_std(&mut command).expect("prepare suspended memory-limit probe");
            let mut child = command.spawn().expect("spawn suspended memory-limit probe");
            let process = unsafe {
                OpenProcess(
                    PROCESS_TERMINATE
                        | PROCESS_SET_QUOTA
                        | PROCESS_QUERY_INFORMATION
                        | PROCESS_SUSPEND_RESUME,
                    0,
                    child.id(),
                )
            };
            assert!(
                !process.is_null(),
                "OpenProcess failed for memory-limit probe"
            );
            let limit = 256usize * 1024 * 1024;
            let guard =
                JobGuard::attach_handle_with_limits(process, Some(4), Some(limit), Some(8500));
            unsafe {
                CloseHandle(process);
            }
            let guard = guard.expect("attach memory-limit probe to bounded Job Object");
            assert_eq!(guard.memory_limit, Some(limit));

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            let status = loop {
                match child.try_wait().expect("query memory-limit worker status") {
                    Some(status) => break status,
                    None if std::time::Instant::now() < deadline => {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    None => {
                        guard.terminate();
                        let _ = child.wait();
                        panic!("worker continued after exceeding the configured Job Object memory limit");
                    }
                }
            };
            assert!(
                !status.success(),
                "memory-limit probe unexpectedly completed normally"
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
            assert_ne!(
                queried, 0,
                "QueryInformationJobObject(memory accounting) failed"
            );
            assert!(
                limits.peak_job_memory_used >= 192usize * 1024 * 1024,
                "memory probe exited before approaching its configured cap: peak={} bytes",
                limits.peak_job_memory_used
            );
            guard.terminate();
        }

        #[test]
        fn suspended_child_receives_configured_windows_job_object_limits() {
            let system_root =
                std::env::var_os("SystemRoot").expect("SystemRoot must be set on Windows");
            let ping = std::path::PathBuf::from(system_root)
                .join("System32")
                .join("ping.exe");
            let mut command = StdCommand::new(ping);
            command.args(["-n", "20", "127.0.0.1"]);
            prepare_std(&mut command).expect("prepare suspended Windows worker");
            let mut child = command.spawn().expect("spawn suspended Windows worker");
            let mut guard =
                JobGuard::attach(child.id()).expect("assign worker to a configured Job Object");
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
                limits.basic_limit_information.active_process_limit, guard.active_process_limit,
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
            assert_ne!(
                preserved.basic_limit_information.limit_flags & JOB_OBJECT_LIMIT_JOB_MEMORY,
                0,
                "interactive process preservation must retain the Job Object memory ceiling"
            );
            let configured_memory_limit = guard.memory_limit.expect("configured memory ceiling");
            // Windows reports Job Object memory limits at its native accounting
            // granularity. Preservation must never raise the cap or lose more
            // than one page while retaining the configured finite ceiling.
            let reported_memory_limit = preserved.job_memory_limit;
            assert!(
                reported_memory_limit <= configured_memory_limit
                    && configured_memory_limit - reported_memory_limit <= 4096,
                "interactive process preservation materially changed the configured memory ceiling: configured={configured_memory_limit}, reported={reported_memory_limit}"
            );

            let mut preserved_cpu = CpuRateControlInformation {
                control_flags: 0,
                cpu_rate: 0,
            };
            let queried = unsafe {
                QueryInformationJobObject(
                    guard.handle,
                    JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION,
                    &mut preserved_cpu as *mut _ as *mut c_void,
                    std::mem::size_of::<CpuRateControlInformation>() as u32,
                    &mut returned,
                )
            };
            assert_ne!(
                queried, 0,
                "QueryInformationJobObject(preserved CPU) failed"
            );
            assert_ne!(
                preserved_cpu.control_flags & JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
                0,
                "interactive process preservation must retain CPU rate control"
            );
            assert_ne!(
                preserved_cpu.control_flags & JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                0,
                "interactive process preservation must retain the CPU hard cap"
            );
            assert_eq!(
                preserved_cpu.cpu_rate,
                guard.cpu_rate.expect("configured CPU ceiling"),
                "interactive process preservation changed the configured CPU ceiling"
            );

            drop(guard);
            assert!(
                child
                    .try_wait()
                    .expect("check preserved Blender child")
                    .is_none(),
                "interactive process was terminated when the Agent released its Job Object handle"
            );
            child.kill().expect("clean up preserved Windows worker");
            let _ = child.wait();
        }
    }
}

#[cfg(windows)]
pub use platform::{
    attach, prepare_async, prepare_std, prepare_supervisor_async, quota_requested, terminate,
    JobGuard,
};

#[cfg(not(windows))]
pub struct JobGuard;

#[cfg(not(windows))]
pub fn quota_requested() -> bool {
    false
}

#[cfg(not(windows))]
pub fn prepare_async(_command: &mut tokio::process::Command) -> Result<(), String> {
    Err("Asset Agent process quotas are available only on Windows".into())
}

#[cfg(not(windows))]
pub fn prepare_supervisor_async(_command: &mut tokio::process::Command) -> Result<(), String> {
    Err("The native AppContainer supervisor is available only on Windows".into())
}

#[cfg(not(windows))]
pub fn prepare_std(_command: &mut std::process::Command) -> Result<(), String> {
    Err("Asset Agent process quotas are available only on Windows".into())
}

#[cfg(not(windows))]
pub fn attach(_process_id: u32) -> Result<Option<JobGuard>, String> {
    Err("Windows Job Objects are unavailable on this operating system".into())
}

#[cfg(not(windows))]
pub fn terminate(_guard: Option<&JobGuard>) {}

#[cfg(not(windows))]
impl JobGuard {
    fn preserve_process(&self) -> Result<(), std::io::Error> {
        Err(std::io::Error::other(
            "Interactive process preservation requires Windows Job Objects",
        ))
    }
}

pub fn preserve_process(guard: Option<JobGuard>) -> Result<(), String> {
    match guard {
        Some(mut guard) => guard.preserve_process().map_err(|error| error.to_string()),
        None => Ok(()),
    }
}
