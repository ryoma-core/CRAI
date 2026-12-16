//! CRAI-owned, engine-neutral Game E2E adapter contract.
//!
//! This crate validates evidence emitted by an engine adapter. It does not
//! claim that evidence is truthful: the adapter must bind observations to the
//! current run and project revision, and the host runner must independently
//! verify file artifacts and process outcomes.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path};

pub const EVIDENCE_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConformanceError {
    InvalidRunId,
    InvalidGitHead,
    SchemaVersion { expected: u32, actual: u32 },
    MissingCategory(&'static str),
    FailedAssertions(&'static str),
    InvalidReplayHash,
    ReplayMismatch,
    InvalidArtifactPath(String),
    InvalidTimeout,
}

impl std::fmt::Display for ConformanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRunId => write!(f, "run_id must be a non-empty bounded identifier"),
            Self::InvalidGitHead => write!(
                f,
                "git_head must be a 40- or 64-character hexadecimal commit"
            ),
            Self::SchemaVersion { expected, actual } => write!(
                f,
                "unsupported evidence schema {actual}; expected {expected}"
            ),
            Self::MissingCategory(category) => {
                write!(f, "required conformance category is missing: {category}")
            }
            Self::FailedAssertions(category) => {
                write!(f, "conformance assertions failed: {category}")
            }
            Self::InvalidReplayHash => {
                write!(f, "replay state hashes must be 64-character SHA-256 hex")
            }
            Self::ReplayMismatch => write!(f, "initial and replayed state hashes differ"),
            Self::InvalidArtifactPath(path) => {
                write!(f, "artifact path must be a safe relative path: {path}")
            }
            Self::InvalidTimeout => write!(f, "timeout must be greater than zero"),
        }
    }
}

impl std::error::Error for ConformanceError {}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunIdentity {
    pub run_id: String,
    pub git_head: String,
}

impl RunIdentity {
    pub fn validate(&self) -> Result<(), ConformanceError> {
        if self.run_id.trim().is_empty() || self.run_id.len() > 128 {
            return Err(ConformanceError::InvalidRunId);
        }
        if !is_commit_id(&self.git_head) {
            return Err(ConformanceError::InvalidGitHead);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ScreenshotEvidence {
    pub actual_path: String,
    pub baseline_path: String,
    pub max_pixel_difference_ratio: f64,
}

impl ScreenshotEvidence {
    pub fn validate_paths(&self) -> Result<(), ConformanceError> {
        validate_relative_artifact_path(&self.actual_path)?;
        validate_relative_artifact_path(&self.baseline_path)?;
        if !self.max_pixel_difference_ratio.is_finite()
            || !(0.0..=1.0).contains(&self.max_pixel_difference_ratio)
        {
            return Err(ConformanceError::MissingCategory("visual_qa.threshold"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct GameE2eEvidence {
    pub schema_version: u32,
    pub identity: RunIdentity,
    pub startup_ready: bool,
    pub spawned_entities: u64,
    pub gameplay_assertions_passed: u64,
    pub gameplay_assertions_failed: u64,
    pub multiplayer_peer_count: u64,
    pub replication_converged: bool,
    pub disconnect_reconnect_success: bool,
    pub replay_input_event_count: u64,
    pub replay_initial_state_sha256: String,
    pub replayed_state_sha256: String,
    pub physics_assertions_passed: u64,
    pub physics_assertions_failed: u64,
    pub screenshots: Vec<ScreenshotEvidence>,
}

impl GameE2eEvidence {
    pub fn validate(&self, expected: &RunIdentity) -> Result<(), ConformanceError> {
        if self.schema_version != EVIDENCE_SCHEMA_VERSION {
            return Err(ConformanceError::SchemaVersion {
                expected: EVIDENCE_SCHEMA_VERSION,
                actual: self.schema_version,
            });
        }
        self.identity.validate()?;
        expected.validate()?;
        if &self.identity != expected {
            return Err(ConformanceError::MissingCategory("run_provenance"));
        }
        if !self.startup_ready {
            return Err(ConformanceError::MissingCategory("startup"));
        }
        if self.spawned_entities == 0 {
            return Err(ConformanceError::MissingCategory("scene"));
        }
        if self.gameplay_assertions_passed == 0 || self.gameplay_assertions_failed != 0 {
            return Err(ConformanceError::FailedAssertions("gameplay"));
        }
        if self.multiplayer_peer_count < 2
            || !self.replication_converged
            || !self.disconnect_reconnect_success
        {
            return Err(ConformanceError::MissingCategory("multiplayer"));
        }
        if self.replay_input_event_count == 0 {
            return Err(ConformanceError::MissingCategory("replay.inputs"));
        }
        if !is_sha256(&self.replay_initial_state_sha256) || !is_sha256(&self.replayed_state_sha256)
        {
            return Err(ConformanceError::InvalidReplayHash);
        }
        if !self
            .replay_initial_state_sha256
            .eq_ignore_ascii_case(&self.replayed_state_sha256)
        {
            return Err(ConformanceError::ReplayMismatch);
        }
        if self.physics_assertions_passed == 0 || self.physics_assertions_failed != 0 {
            return Err(ConformanceError::FailedAssertions("physics"));
        }
        if self.screenshots.is_empty() {
            return Err(ConformanceError::MissingCategory("visual_qa"));
        }
        for screenshot in &self.screenshots {
            screenshot.validate_paths()?;
        }
        Ok(())
    }
}

/// Engine adapters expose observations; they must not manufacture PASS from
/// missing engine state. The host runner owns timeout, cancellation and process
/// tree cleanup, while adapters report only completed observations.
pub trait GameE2eAdapter {
    type Error: std::fmt::Display;

    fn engine_name(&self) -> &'static str;
    fn engine_version(&self) -> Result<String, Self::Error>;
    fn collect_evidence(&mut self, identity: &RunIdentity) -> Result<GameE2eEvidence, Self::Error>;
}

pub fn validate_timeout_seconds(seconds: u64) -> Result<(), ConformanceError> {
    if seconds == 0 {
        Err(ConformanceError::InvalidTimeout)
    } else {
        Ok(())
    }
}

pub fn validate_relative_artifact_path(value: &str) -> Result<(), ConformanceError> {
    let path = Path::new(value);
    let safe = !value.trim().is_empty()
        && !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
        && !value.contains(':');
    if safe {
        Ok(())
    } else {
        Err(ConformanceError::InvalidArtifactPath(value.to_owned()))
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Host-side process outcome. A cancelled or timed-out process is killed and
/// reaped before this function returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostTermination {
    Exited,
    TimedOut,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostProcessReport {
    pub termination: HostTermination,
    pub exit_code: Option<i32>,
    pub elapsed_millis: u128,
}

#[derive(Debug)]
pub enum HostRunnerError {
    InvalidTimeout,
    Spawn(std::io::Error),
    Wait(std::io::Error),
    Kill(std::io::Error),
}

impl std::fmt::Display for HostRunnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidTimeout => write!(f, "host process timeout must be greater than zero"),
            Self::Spawn(error) => write!(f, "host process spawn failed: {error}"),
            Self::Wait(error) => write!(f, "host process wait failed: {error}"),
            Self::Kill(error) => write!(f, "host process termination failed: {error}"),
        }
    }
}

impl std::error::Error for HostRunnerError {}

/// Runs one conformance host process with bounded wait and cancellation.
/// On Windows the process is created suspended, assigned to a kill-on-close
/// Job Object, and only then resumed. Closing the job terminates surviving
/// descendants, including when the direct host exits before its children.
pub fn run_host_process<F>(
    command: &mut std::process::Command,
    timeout: std::time::Duration,
    mut cancelled: F,
) -> Result<HostProcessReport, HostRunnerError>
where
    F: FnMut() -> bool,
{
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    if timeout.is_zero() {
        return Err(HostRunnerError::InvalidTimeout);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let started = Instant::now();

    #[cfg(windows)]
    let (mut child, _job) = {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000004); // CREATE_SUSPENDED
        let child = command.spawn().map_err(HostRunnerError::Spawn)?;
        let job = match windows_host_job::assign_suspended_child(child.id()) {
            Ok(job) => job,
            Err(error) => {
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                return Err(HostRunnerError::Kill(error));
            }
        };
        (child, job)
    };

    #[cfg(not(windows))]
    let mut child = command.spawn().map_err(HostRunnerError::Spawn)?;

    loop {
        if let Some(status) = child.try_wait().map_err(HostRunnerError::Wait)? {
            return Ok(HostProcessReport {
                termination: HostTermination::Exited,
                exit_code: status.code(),
                elapsed_millis: started.elapsed().as_millis(),
            });
        }

        let termination = if cancelled() {
            Some(HostTermination::Cancelled)
        } else if started.elapsed() >= timeout {
            Some(HostTermination::TimedOut)
        } else {
            None
        };

        if let Some(termination) = termination {
            if let Err(error) = child.kill() {
                if child.try_wait().map_err(HostRunnerError::Wait)?.is_none() {
                    return Err(HostRunnerError::Kill(error));
                }
            }
            let status = child.wait().map_err(HostRunnerError::Wait)?;
            return Ok(HostProcessReport {
                termination,
                exit_code: status.code(),
                elapsed_millis: started.elapsed().as_millis(),
            });
        }

        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(windows)]
mod windows_host_job {
    use std::{ffi::c_void, io};

    type Handle = *mut c_void;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_SET_QUOTA: u32 = 0x0100;
    const PROCESS_QUERY_INFORMATION: u32 = 0x0400;
    const PROCESS_SUSPEND_RESUME: u32 = 0x0800;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x00002000;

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
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtResumeProcess(process: Handle) -> i32;
    }

    pub struct JobGuard(Handle);

    impl Drop for JobGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // KILL_ON_JOB_CLOSE is the final process-tree cleanup boundary.
                unsafe { CloseHandle(self.0) };
                self.0 = std::ptr::null_mut();
            }
        }
    }

    pub fn assign_suspended_child(process_id: u32) -> io::Result<JobGuard> {
        let job = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let guard = JobGuard(job);
        let mut limits: ExtendedLimitInformation = unsafe { std::mem::zeroed() };
        limits.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                job,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                (&limits as *const ExtendedLimitInformation).cast(),
                std::mem::size_of::<ExtendedLimitInformation>() as u32,
            )
        };
        if configured == 0 {
            return Err(io::Error::last_os_error());
        }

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
            return Err(io::Error::last_os_error());
        }

        let assigned = unsafe { AssignProcessToJobObject(job, process) };
        if assigned == 0 {
            let error = io::Error::last_os_error();
            unsafe { CloseHandle(process) };
            return Err(error);
        }

        let resumed = unsafe { NtResumeProcess(process) };
        unsafe { CloseHandle(process) };
        if resumed < 0 {
            unsafe { TerminateJobObject(job, 1) };
            return Err(io::Error::from_raw_os_error(resumed));
        }
        Ok(guard)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> RunIdentity {
        RunIdentity {
            run_id: "conformance-run-001".into(),
            git_head: "a".repeat(40),
        }
    }

    fn valid_evidence() -> GameE2eEvidence {
        GameE2eEvidence {
            schema_version: EVIDENCE_SCHEMA_VERSION,
            identity: identity(),
            startup_ready: true,
            spawned_entities: 2,
            gameplay_assertions_passed: 3,
            gameplay_assertions_failed: 0,
            multiplayer_peer_count: 2,
            replication_converged: true,
            disconnect_reconnect_success: true,
            replay_input_event_count: 4,
            replay_initial_state_sha256: "b".repeat(64),
            replayed_state_sha256: "b".repeat(64),
            physics_assertions_passed: 2,
            physics_assertions_failed: 0,
            screenshots: vec![ScreenshotEvidence {
                actual_path: "target/e2e/actual.png".into(),
                baseline_path: "tests/baselines/scene.png".into(),
                max_pixel_difference_ratio: 0.01,
            }],
        }
    }

    #[test]
    fn accepts_complete_current_run_evidence() {
        assert_eq!(valid_evidence().validate(&identity()), Ok(()));
    }

    #[test]
    fn rejects_stale_run_or_revision_evidence() {
        let mut evidence = valid_evidence();
        evidence.identity.run_id = "previous-run".into();
        assert_eq!(
            evidence.validate(&identity()),
            Err(ConformanceError::MissingCategory("run_provenance"))
        );
    }

    #[test]
    fn rejects_failed_assertions_and_missing_categories() {
        let mut evidence = valid_evidence();
        evidence.gameplay_assertions_failed = 1;
        assert_eq!(
            evidence.validate(&identity()),
            Err(ConformanceError::FailedAssertions("gameplay"))
        );
        let mut evidence = valid_evidence();
        evidence.multiplayer_peer_count = 1;
        assert_eq!(
            evidence.validate(&identity()),
            Err(ConformanceError::MissingCategory("multiplayer"))
        );
    }

    #[test]
    fn rejects_non_deterministic_replay_and_malformed_hashes() {
        let mut evidence = valid_evidence();
        evidence.replayed_state_sha256 = "c".repeat(64);
        assert_eq!(
            evidence.validate(&identity()),
            Err(ConformanceError::ReplayMismatch)
        );
        let mut evidence = valid_evidence();
        evidence.replay_initial_state_sha256 = "not-a-hash".into();
        assert_eq!(
            evidence.validate(&identity()),
            Err(ConformanceError::InvalidReplayHash)
        );
    }

    #[test]
    fn rejects_path_traversal_absolute_paths_and_drive_paths() {
        for path in [
            "../outside.png",
            "C:\\outside.png",
            "/tmp/outside.png",
            "target/../outside.png",
        ] {
            assert!(
                validate_relative_artifact_path(path).is_err(),
                "accepted unsafe path {path}"
            );
        }
        assert!(validate_relative_artifact_path("target/e2e/actual.png").is_ok());
    }

    #[test]
    fn timeout_must_be_positive() {
        assert_eq!(
            validate_timeout_seconds(0),
            Err(ConformanceError::InvalidTimeout)
        );
        assert_eq!(validate_timeout_seconds(30), Ok(()));
    }

    #[test]
    fn sha256_helper_matches_known_empty_digest() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    fn exit_command(code: i32) -> std::process::Command {
        #[cfg(windows)]
        {
            let mut command = std::process::Command::new("cmd.exe");
            command.args(["/d", "/c", &format!("exit {code}")]);
            command
        }
        #[cfg(not(windows))]
        {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", &format!("exit {code}")]);
            command
        }
    }

    fn sleep_command(seconds: u64) -> std::process::Command {
        #[cfg(windows)]
        {
            let mut command = std::process::Command::new("powershell.exe");
            command.args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("Start-Sleep -Seconds {seconds}"),
            ]);
            command
        }
        #[cfg(not(windows))]
        {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", &format!("sleep {seconds}")]);
            command
        }
    }

    #[test]
    fn host_runner_preserves_normal_exit_code() {
        let report = run_host_process(
            &mut exit_command(7),
            std::time::Duration::from_secs(10),
            || false,
        )
        .expect("host process should exit normally");
        assert_eq!(report.termination, HostTermination::Exited);
        assert_eq!(report.exit_code, Some(7));
    }

    #[test]
    fn host_runner_terminates_and_reaps_timed_out_process() {
        let report = run_host_process(
            &mut sleep_command(10),
            std::time::Duration::from_millis(100),
            || false,
        )
        .expect("timed-out host should be terminated and reaped");
        assert_eq!(report.termination, HostTermination::TimedOut);
        // Unix represents signal termination with code=None; Windows reports
        // the process termination status as an integer.
        #[cfg(windows)]
        assert!(report.exit_code.is_some());
        #[cfg(unix)]
        assert_eq!(report.exit_code, None);
    }

    #[test]
    fn host_runner_terminates_and_reaps_cancelled_process() {
        let mut cancellation_checks = 0usize;
        let report = run_host_process(
            &mut sleep_command(10),
            std::time::Duration::from_secs(10),
            || {
                cancellation_checks += 1;
                cancellation_checks >= 1
            },
        )
        .expect("cancelled host should be terminated and reaped");
        assert_eq!(report.termination, HostTermination::Cancelled);
        // Unix reports signal termination through ExitStatus::signal(), so
        // ExitStatus::code() is None. Windows exposes a numeric termination code.
        #[cfg(windows)]
        assert!(report.exit_code.is_some());
        #[cfg(unix)]
        assert_eq!(report.exit_code, None);
    }

    #[cfg(windows)]
    #[test]
    fn host_runner_kills_descendants_when_timed_out_parent_is_reaped() {
        use std::{ffi::c_void, fs, io};

        type Handle = *mut c_void;
        const SYNCHRONIZE: u32 = 0x0010_0000;
        const WAIT_OBJECT_0: u32 = 0;
        const WAIT_TIMEOUT: u32 = 0x0000_0102;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> Handle;
            fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
            fn CloseHandle(handle: Handle) -> i32;
        }

        fn wait_until_exited(process_id: u32) -> io::Result<bool> {
            let process = unsafe { OpenProcess(SYNCHRONIZE, 0, process_id) };
            if process.is_null() {
                let error = io::Error::last_os_error();
                // ERROR_INVALID_PARAMETER means the recorded PID has already exited.
                if error.raw_os_error() == Some(87) {
                    return Ok(true);
                }
                return Err(error);
            }
            let result = unsafe { WaitForSingleObject(process, 5_000) };
            unsafe { CloseHandle(process) };
            match result {
                WAIT_OBJECT_0 => Ok(true),
                WAIT_TIMEOUT => Ok(false),
                _ => Err(io::Error::last_os_error()),
            }
        }

        let unique = format!(
            "crai-game-e2e-child-{}-{}.pid",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let pid_file = std::env::temp_dir().join(unique);
        let mut command = std::process::Command::new("powershell.exe");
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$psi = [System.Diagnostics.ProcessStartInfo]::new($env:ComSpec, '/d /c ping -n 90 127.0.0.1 > nul'); $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $child = [System.Diagnostics.Process]::Start($psi); [IO.File]::WriteAllText($env:CRAI_HOST_CHILD_PID_FILE, $child.Id.ToString()); Start-Sleep -Seconds 90",
            ])
            .env("CRAI_HOST_CHILD_PID_FILE", &pid_file);

        let report = run_host_process(&mut command, std::time::Duration::from_secs(15), || false)
            .expect("timed-out parent should be terminated");

        assert_eq!(report.termination, HostTermination::TimedOut);
        let pid_text = fs::read_to_string(&pid_file)
            .expect("parent must publish descendant PID before timeout");
        let child_pid = pid_text.trim().parse::<u32>().expect("valid child PID");
        assert!(
            wait_until_exited(child_pid).expect("descendant process must be queryable"),
            "Job Object must terminate descendants after parent timeout"
        );
        let _ = fs::remove_file(pid_file);
    }

    #[test]
    fn host_runner_rejects_zero_timeout_before_process_creation() {
        let mut command = std::process::Command::new("this-executable-must-not-be-launched");
        let result = run_host_process(&mut command, std::time::Duration::ZERO, || false);
        assert!(matches!(result, Err(HostRunnerError::InvalidTimeout)));
    }

    #[test]
    fn rejects_malformed_or_incomplete_evidence_json() {
        let valid = serde_json::to_value(valid_evidence()).unwrap();

        let mut wrong_type = valid.clone();
        wrong_type["gameplay_assertions_passed"] = serde_json::json!("three");
        assert!(serde_json::from_value::<GameE2eEvidence>(wrong_type).is_err());

        let mut missing_identity = valid;
        missing_identity.as_object_mut().unwrap().remove("identity");
        assert!(serde_json::from_value::<GameE2eEvidence>(missing_identity).is_err());
    }
}
