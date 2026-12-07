use crai_game_e2e_sdk::{run_host_process, HostTermination};
use std::{process::Command, time::Duration};

fn fixture(mode: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_crai-game-e2e-fixture"));
    command.arg(mode);
    command
}

#[test]
fn host_runner_reports_normal_exit_and_exit_code() {
    let report = run_host_process(&mut fixture("success"), Duration::from_secs(2), || false)
        .unwrap();
    assert_eq!(report.termination, HostTermination::Exited);
    assert_eq!(report.exit_code, Some(0));
}

#[test]
fn host_runner_kills_and_reaps_timed_out_child() {
    let report = run_host_process(&mut fixture("sleep"), Duration::from_millis(60), || false)
        .unwrap();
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
    assert!(matches!(result, Err(crai_game_e2e_sdk::HostRunnerError::InvalidTimeout)));
}
