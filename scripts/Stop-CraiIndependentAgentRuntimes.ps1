[CmdletBinding()]
param(
    [string]$ManifestPath = (Join-Path $env:LOCALAPPDATA "CRAI\agent-runtimes\runtimes.json"),
    [switch]$ClearPersistedEnvironment,
    [switch]$ClearMachineEnvironment
)

$ErrorActionPreference = "Stop"
if ($ClearMachineEnvironment) {
    $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "ClearMachineEnvironment requires an elevated PowerShell session."
    }
}
if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
    Write-Host "No CRAI independent runtime manifest found at $ManifestPath"
    return
}

$manifest = Get-Content -LiteralPath $ManifestPath -Raw | ConvertFrom-Json
$stopped = @()
$notOwned = @()

foreach ($runtime in $manifest.Runtimes) {
    $processId = [int]$runtime.ProcessId
    $process = Get-CimInstance Win32_Process -Filter "ProcessId = $processId" -ErrorAction SilentlyContinue
    if (-not $process) {
        $stopped += $processId
        continue
    }

    $expectedExe = [IO.Path]::GetFullPath([string]$manifest.LlamaServer)
    $actualExe = if ($process.ExecutablePath) { [IO.Path]::GetFullPath([string]$process.ExecutablePath) } else { "" }
    $commandLine = [string]$process.CommandLine
    $expectedPort = "--port $($runtime.Url -replace '^.*:', '')"
    $ownsProcess = ($actualExe -eq $expectedExe) -and
        $commandLine.Contains([string]$runtime.Model) -and
        $commandLine.Contains($expectedPort)

    if (-not $ownsProcess) {
        $notOwned += [pscustomobject]@{ ProcessId = $processId; Role = $runtime.Role; Reason = "PID no longer matches the recorded llama-server command line" }
        continue
    }

    Stop-Process -Id $processId -Force
    $stopped += $processId
}

if ($ClearMachineEnvironment) {
    foreach ($name in @(
        "CRAI_AGENT_REVIEWER_URL","CRAI_AGENT_REVIEWER_MODEL",
        "CRAI_AGENT_TESTER_URL","CRAI_AGENT_TESTER_MODEL",
        "CRAI_AGENT_CITATION_REVIEWER_URL","CRAI_AGENT_CITATION_REVIEWER_MODEL",
        "CRAI_MODEL_SHA256","CRAI_AGENT_ARCHITECT_MODEL_SHA256",
        "CRAI_AGENT_REVIEWER_MODEL_SHA256","CRAI_AGENT_TESTER_MODEL_SHA256",
        "CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256"
    )) {
        [Environment]::SetEnvironmentVariable($name, $null, "Machine")
        Remove-Item "Env:$name" -ErrorAction SilentlyContinue
    }
}

if ($ClearPersistedEnvironment) {
    foreach ($name in @(
        "CRAI_AGENT_REVIEWER_URL","CRAI_AGENT_REVIEWER_MODEL",
        "CRAI_AGENT_TESTER_URL","CRAI_AGENT_TESTER_MODEL",
        "CRAI_AGENT_CITATION_REVIEWER_URL","CRAI_AGENT_CITATION_REVIEWER_MODEL",
        "CRAI_MODEL_SHA256","CRAI_AGENT_ARCHITECT_MODEL_SHA256","CRAI_AGENT_REVIEWER_MODEL_SHA256",
        "CRAI_AGENT_TESTER_MODEL_SHA256","CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256"
    )) {
        [Environment]::SetEnvironmentVariable($name, $null, "User")
        Remove-Item "Env:$name" -ErrorAction SilentlyContinue
    }
}

if ($notOwned.Count -eq 0) {
    Remove-Item -LiteralPath $ManifestPath -Force
}
else {
    Write-Warning "Some PIDs were not stopped because their executable/arguments did not match the manifest."
    $notOwned | Format-Table -AutoSize
}

Write-Host "Stopped or already exited PIDs: $($stopped -join ', ')"
if ($ClearPersistedEnvironment -or $ClearMachineEnvironment) {
    Write-Host "Persisted CRAI agent runtime environment variables were cleared for the selected scope."
}
