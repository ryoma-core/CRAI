//! Windows physical-disk pressure sampling for background maintenance admission.
use serde::Serialize;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::RwLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskIoLevel {
    Normal,
    Elevated,
    Saturated,
    Unavailable,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct DiskIoSnapshot {
    pub average_latency_ms: f64,
    pub queue_depth: f64,
    pub level: DiskIoLevel,
    pub sampled_at_unix_ms: i64,
}

impl Default for DiskIoSnapshot {
    fn default() -> Self {
        Self {
            average_latency_ms: 0.0,
            queue_depth: 0.0,
            level: DiskIoLevel::Unavailable,
            sampled_at_unix_ms: 0,
        }
    }
}

#[derive(Clone, Default)]
pub struct DiskIoPressure {
    snapshot: Arc<RwLock<DiskIoSnapshot>>,
}

impl DiskIoPressure {
    pub fn start() -> Self {
        let pressure = Self::default();
        let worker = pressure.clone();
        tokio::spawn(async move {
            let mut previous = DiskIoLevel::Unavailable;
            loop {
                match sample_windows_disk().await {
                    Ok((latency, queue)) => {
                        let level = if latency >= 100.0 || queue >= 8.0 {
                            DiskIoLevel::Saturated
                        } else if latency >= 50.0 || queue >= 2.0 {
                            DiskIoLevel::Elevated
                        } else {
                            DiskIoLevel::Normal
                        };
                        *worker.snapshot.write().await = DiskIoSnapshot {
                            average_latency_ms: latency,
                            queue_depth: queue,
                            level,
                            sampled_at_unix_ms: unix_time_ms(),
                        };
                        if level != previous {
                            eprintln!(
                                "Disk I/O pressure changed: level={level:?}, average_latency_ms={latency:.1}, queue_depth={queue:.1}"
                            );
                            previous = level;
                        }
                    }
                    Err(error) => {
                        *worker.snapshot.write().await = DiskIoSnapshot {
                            sampled_at_unix_ms: unix_time_ms(),
                            ..DiskIoSnapshot::default()
                        };
                        if previous != DiskIoLevel::Unavailable {
                            eprintln!("Disk I/O telemetry unavailable: {error}");
                            previous = DiskIoLevel::Unavailable;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });
        pressure
    }

    pub async fn snapshot(&self) -> DiskIoSnapshot {
        *self.snapshot.read().await
    }

    /// Background work waits while storage is saturated. Interactive retrieval
    /// never calls this gate and keeps its normal request priority.
    pub async fn background_backoff(&self) -> Duration {
        match self.snapshot.read().await.level {
            DiskIoLevel::Elevated => Duration::from_secs(5),
            DiskIoLevel::Saturated => Duration::from_secs(30),
            DiskIoLevel::Normal | DiskIoLevel::Unavailable => Duration::ZERO,
        }
    }
}

#[derive(serde::Deserialize)]
struct WindowsDiskCounters {
    #[serde(rename = "AvgDisksecPerTransfer")]
    average_seconds_per_transfer: f64,
    #[serde(rename = "CurrentDiskQueueLength")]
    current_queue_length: f64,
}

async fn sample_windows_disk() -> Result<(f64, f64), String> {
    tokio::task::spawn_blocking(|| {
        use std::process::Command;
        let script = "$c=Get-CimInstance -ClassName Win32_PerfFormattedData_PerfDisk_PhysicalDisk -Filter \"Name='_Total'\"; if ($null -eq $c) { exit 2 }; $c | Select-Object -First 1 AvgDisksecPerTransfer,CurrentDiskQueueLength | ConvertTo-Json -Compress";
        let output = Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script])
            .output()
            .map_err(|error| format!("PowerShell disk counter launch failed: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "Windows disk counter query exited with {}",
                output.status
            ));
        }
        if output.stdout.len() > 16 * 1024 {
            return Err("Windows disk counter response exceeded its size limit".into());
        }
        let counters: WindowsDiskCounters = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("Windows disk counter JSON was invalid: {error}"))?;
        Ok((
            (counters.average_seconds_per_transfer.max(0.0) * 1_000.0).min(60_000.0),
            counters.current_queue_length.max(0.0).min(100_000.0),
        ))
    })
    .await
    .map_err(|error| format!("Disk telemetry worker failed: {error}"))?
}

fn unix_time_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn background_backoff_tracks_pressure_without_blocking_interactive_callers() {
        let pressure = DiskIoPressure::default();
        assert_eq!(pressure.background_backoff().await, Duration::ZERO);
        *pressure.snapshot.write().await = DiskIoSnapshot {
            average_latency_ms: 75.0,
            queue_depth: 3.0,
            level: DiskIoLevel::Elevated,
            sampled_at_unix_ms: 1,
        };
        assert_eq!(pressure.background_backoff().await, Duration::from_secs(5));
        *pressure.snapshot.write().await = DiskIoSnapshot {
            average_latency_ms: 130.0,
            queue_depth: 9.0,
            level: DiskIoLevel::Saturated,
            sampled_at_unix_ms: 2,
        };
        assert_eq!(pressure.background_backoff().await, Duration::from_secs(30));
    }

    #[test]
    fn parses_windows_physical_disk_counter_names() {
        let counters: WindowsDiskCounters = serde_json::from_str(
            r#"{"AvgDisksecPerTransfer":0.075,"CurrentDiskQueueLength":3}"#,
        )
        .unwrap();
        assert_eq!(counters.average_seconds_per_transfer, 0.075);
        assert_eq!(counters.current_queue_length, 3.0);
    }
}
