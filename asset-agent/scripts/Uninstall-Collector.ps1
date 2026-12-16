[CmdletBinding()]
param(
    [string] $TaskName = "CRAI Asset Agent Collector",
    [switch] $RemoveRunner
)

$ErrorActionPreference = "Stop"
$task = Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
if ($task) {
    Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $TaskName -Confirm:$false
    Write-Output "Removed scheduled task '$TaskName'."
} else {
    Write-Output "Scheduled task '$TaskName' is not installed."
}

if ($RemoveRunner) {
    $runnerPath = Join-Path (Join-Path $env:LOCALAPPDATA "CRAI") "run-asset-agent-collector.ps1"
    if (Test-Path -LiteralPath $runnerPath -PathType Leaf) {
        Remove-Item -LiteralPath $runnerPath -Force
        Write-Output "Removed generated runner '$runnerPath'."
    }
}
