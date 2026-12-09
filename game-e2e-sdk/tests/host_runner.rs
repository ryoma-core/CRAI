use crai_game_e2e_sdk::{run_host_process, HostTermination};
use std::{process::Command, time::Duration};

fn fixture(mode: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_conformance_fixture"));
    command.arg(mode);
    command
}

#[test]
fn host_runner_reports_normal_exit_and_exit_code() {
    let report =
        run_host_process(&mut fixture("success"), Duration::from_secs(2), || false).unwrap();
    assert_eq!(report.termination, HostTermination::Exited);
    assert_eq!(report.exit_code, Some(0));
}

#[test]
fn host_runner_preserves_nonzero_exit_code() {
    let report = run_host_process(&mut fixture("fail"), Duration::from_secs(2), || false).unwrap();
    assert_eq!(report.termination, HostTermination::Exited);
    assert_eq!(report.exit_code, Some(23));
}

#[test]
fn host_runner_kills_and_reaps_timed_out_child() {
    let report =
        run_host_process(&mut fixture("sleep"), Duration::from_millis(60), || false).unwrap();
    assert_eq!(report.termination, HostTermination::TimedOut);
    assert!(report.elapsed_millis < 2_000);
}

#[test]
fn host_runner_kills_and_reaps_cancelled_child() {
    let mut checks = 0;
    let report = run_host_process(&mut fixture("sleep"), Duration::from_secs(5), || {
        checks += 1;
        checks >= 3
    })
    .unwrap();
    assert_eq!(report.termination, HostTermination::Cancelled);
    assert!(report.elapsed_millis < 2_000);
}

#[test]
fn host_runner_rejects_zero_timeout_without_spawning() {
    let result = run_host_process(&mut fixture("success"), Duration::ZERO, || false);
    assert!(matches!(
        result,
        Err(crai_game_e2e_sdk::HostRunnerError::InvalidTimeout)
    ));
}

#[cfg(windows)]
#[test]
fn host_runner_kills_descendants_after_parent_exit() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let marker = std::env::temp_dir().join(format!(
        "crai-host-runner-{}-{nonce}.marker",
        std::process::id()
    ));

    let mut command = fixture("spawn-descendant-and-exit");
    command.arg(&marker);
    let report = run_host_process(&mut command, Duration::from_secs(3), || false).unwrap();

    assert_eq!(report.termination, HostTermination::Exited);
    assert_eq!(report.exit_code, Some(0));

    // The child would create this marker after one second if it escaped
    // the host's kill-on-close Job Object.
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(
        !marker.exists(),
        "descendant survived host Job Object cleanup"
    );
    let _ = std::fs::remove_file(marker);
}
