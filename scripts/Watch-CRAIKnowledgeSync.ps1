#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$BaseUrl = "http://127.0.0.1:8080",
    [ValidateRange(2, 300)]
    [int]$PollSeconds = 10
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "Continue"
$StatusUri = "$($BaseUrl.TrimEnd('/'))/api/knowledge/sync/status"

# The current backend persists stage/status only, not item-level completed/total counters.
# Percentages below are phase-boundary estimates, not exact document/chunk completion.
$StageProgress = @{
    "starting" = 0
    "inventory_and_extraction" = 20
    "embedding" = 55
    "retriever_preparation" = 78
    "generation_activation" = 90
    "navigation_catalog" = 96
    "completed" = 100
}

Write-Host "CRAI Knowledge Sync monitor" -ForegroundColor Cyan
Write-Host "Endpoint: $StatusUri"
Write-Host "Polling every $PollSeconds seconds. Press Ctrl+C to stop monitoring (Sync itself continues)."
Write-Host ""

while ($true) {
    try {
        $response = Invoke-RestMethod -Method Get -Uri $StatusUri -TimeoutSec 10 -ErrorAction Stop
    }
    catch {
        Write-Host ("[{0}] Backend status unavailable: {1}" -f (Get-Date -Format "HH:mm:ss"), $_.Exception.Message) -ForegroundColor Yellow
        Start-Sleep -Seconds $PollSeconds
        continue
    }

    $job = $response.job
    if (-not $job) {
        Write-Host "No persisted Knowledge Sync job was found." -ForegroundColor Yellow
        exit 2
    }

    $stage = [string]$job.stage
    $status = [string]$job.status
    $percent = if ($StageProgress.ContainsKey($stage)) { [int]$StageProgress[$stage] } else { 0 }
    $elapsed = ""
    if ($job.started_at_unix) {
        $seconds = [Math]::Max(0, [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - [long]$job.started_at_unix)
        $elapsed = [TimeSpan]::FromSeconds($seconds).ToString("d\.hh\:mm\:ss")
    }

    $activity = "Knowledge Sync: $status"
    $statusText = "Stage: $stage | Phase estimate: $percent% | Elapsed: $elapsed | Job: $($job.job_id)"
    if ($job.pause_requested) {
        $statusText += " | PAUSE REQUESTED"
    }
    Write-Progress -Activity $activity -Status $statusText -PercentComplete $percent

    $color = switch ($status) {
        "completed" { "Green" }
        "failed" { "Red" }
        "paused" { "Yellow" }
        "interrupted" { "Yellow" }
        default { "Cyan" }
    }
    Write-Host ("[{0}] {1,-11} {2,-25} {3,3}%  elapsed={4}" -f (Get-Date -Format "HH:mm:ss"), $status, $stage, $percent, $elapsed) -ForegroundColor $color

    if ($status -in @("completed", "failed", "paused", "interrupted")) {
        if ($status -eq "failed" -and $job.last_error) {
            Write-Host "Last error: $($job.last_error)" -ForegroundColor Red
        }
        if ($job.pause_reason) {
            Write-Host "Pause reason: $($job.pause_reason)"
        }
        Write-Progress -Activity $activity -Completed
        break
    }

    Start-Sleep -Seconds $PollSeconds
}

Write-Host ""
Write-Host "Monitor finished. Stopping this monitor does not stop or modify the Sync job." -ForegroundColor Green
