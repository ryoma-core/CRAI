[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = "High")]
param(
    [ValidateRange(1024, 65535)]
    [int]$Port = 8081,
    [ValidateRange(1, 120)]
    [int]$WaitSeconds = 15
)

$ErrorActionPreference = "Stop"

$runtimeRoot = Join-Path $env:LOCALAPPDATA "CRAI\runtime-router"
$pidPath = Join-Path $runtimeRoot "router.pid"
$metadataPath = Join-Path $runtimeRoot "router.json"

if (-not (Test-Path -LiteralPath $pidPath -PathType Leaf)) {
    Write-Host "CRAI Model Router PID file was not found. No process was changed."
    return
}

$pidText = (Get-Content -LiteralPath $pidPath -Raw).Trim()
$routerPid = 0
if (-not [int]::TryParse($pidText, [ref]$routerPid) -or $routerPid -le 0) {
    throw "Router PID file is invalid. No process was changed: $pidPath"
}

if (-not (Test-Path -LiteralPath $metadataPath -PathType Leaf)) {
    throw "Router metadata is missing. This process cannot be safely identified; no process was changed."
}

try { $metadata = Get-Content -LiteralPath $metadataPath -Raw | ConvertFrom-Json -ErrorAction Stop }
catch { throw "Router metadata is invalid. No process was changed: $($_.Exception.Message)" }

if ([int]$metadata.process_id -ne $routerPid -or [int]$metadata.port -ne $Port) {
    throw "PID file and router metadata do not agree with the requested port. No process was changed."
}

$process = Get-CimInstance Win32_Process -Filter "ProcessId = $routerPid" -ErrorAction SilentlyContinue
if (-not $process) {
    Write-Warning "The recorded Router process is no longer running. Removing only its stale PID/metadata files."
    Remove-Item -LiteralPath $pidPath, $metadataPath -Force
    return
}

$expectedExecutable = [IO.Path]::GetFullPath([string]$metadata.executable_path)
$actualExecutable = [IO.Path]::GetFullPath([string]$process.ExecutablePath)
if (-not [string]::Equals($expectedExecutable, $actualExecutable, [StringComparison]::OrdinalIgnoreCase)) {
    throw "PID $routerPid now belongs to a different executable. No process was changed."
}

$commandLine = [string]$process.CommandLine
$presetPath = [string]$metadata.preset_path
$modelsDirectory = [string]$metadata.models_directory
$portPattern = "(?i)--port\s+$Port(?:\s|$)"
if ([string]::IsNullOrWhiteSpace($commandLine) -or
    $commandLine.IndexOf($presetPath, [StringComparison]::OrdinalIgnoreCase) -lt 0 -or
    $commandLine.IndexOf($modelsDirectory, [StringComparison]::OrdinalIgnoreCase) -lt 0 -or
    $commandLine -notmatch $portPattern) {
    throw "PID $routerPid does not match the recorded Router command line. No process was changed."
}

try {
    $recordedStart = [DateTime]::Parse([string]$metadata.started_at_utc).ToUniversalTime()
    $actualStart = [Management.ManagementDateTimeConverter]::ToDateTime([string]$process.CreationDate).ToUniversalTime()
    if ([Math]::Abs(($actualStart - $recordedStart).TotalSeconds) -gt 3) { throw "PID $routerPid has a different process start time." }
}
catch { throw "Router process identity could not be verified. No process was changed: $($_.Exception.Message)" }

$listener = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Where-Object { [int]$_.OwningProcess -eq $routerPid }
if (-not $listener) { throw "The recorded Router PID does not own the listening socket on port $Port. No process was changed." }

if ($PSCmdlet.ShouldProcess("llama-server.exe PID $routerPid on 127.0.0.1:$Port", "Stop verified CRAI Model Router")) {
    Stop-Process -Id $routerPid -ErrorAction Stop
    $deadline = [DateTime]::UtcNow.AddSeconds($WaitSeconds)
    do {
        Start-Sleep -Milliseconds 250
        $stillRunning = Get-CimInstance Win32_Process -Filter "ProcessId = $routerPid" -ErrorAction SilentlyContinue
        if (-not $stillRunning) { break }
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($stillRunning) {
        $recheck = Get-CimInstance Win32_Process -Filter "ProcessId = $routerPid" -ErrorAction SilentlyContinue
        if ($recheck -and [string]::Equals([IO.Path]::GetFullPath([string]$recheck.ExecutablePath), $expectedExecutable, [StringComparison]::OrdinalIgnoreCase) -and ([string]$recheck.CommandLine).IndexOf($presetPath, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
            Stop-Process -Id $routerPid -Force -ErrorAction Stop
        }
    }
    $final = Get-CimInstance Win32_Process -Filter "ProcessId = $routerPid" -ErrorAction SilentlyContinue
    if ($final) { throw "Router PID $routerPid is still running. PID and metadata files were preserved for manual recovery." }
    Remove-Item -LiteralPath $pidPath, $metadataPath -Force
    Write-Host "CRAI Model Router stopped. Model files, logs, and configuration were preserved."
}
