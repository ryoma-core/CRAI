[CmdletBinding(SupportsShouldProcess = $true, ConfirmImpact = "High")]
param(
    [ValidateRange(1024, 65535)]
    [int]$Port = 8081,
    [ValidateRange(1, 120)]
    [int]$WaitSeconds = 15,
    [switch]$AllowLegacyPid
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
    if (-not $AllowLegacyPid) {
        throw "Router metadata is missing. For a Router started before metadata tracking was added, rerun with -AllowLegacyPid after confirming the PID file belongs to CRAI."
    }
    $legacyProcess = Get-CimInstance Win32_Process -Filter "ProcessId = $routerPid" -ErrorAction SilentlyContinue
    if (-not $legacyProcess) {
        Write-Warning "The legacy Router process is no longer running. Removing its stale PID file."
        Remove-Item -LiteralPath $pidPath -Force
        return
    }
    if ([IO.Path]::GetFileName([string]$legacyProcess.ExecutablePath) -ine "llama-server.exe") {
        throw "Legacy PID does not belong to llama-server.exe. No process was changed."
    }
    $legacyPresetPath = Join-Path $runtimeRoot "models.ini"
    $legacyCommandLine = [string]$legacyProcess.CommandLine
    $legacyPortPattern = "(?i)--port\\s+$Port(?:\\s|$)"
    if (-not (Test-Path -LiteralPath $legacyPresetPath -PathType Leaf) -or
        $legacyCommandLine.IndexOf($legacyPresetPath, [StringComparison]::OrdinalIgnoreCase) -lt 0 -or
        $legacyCommandLine -notmatch $legacyPortPattern) {
        throw "Legacy PID does not match the CRAI Router preset and port. No process was changed."
    }
    $legacyListener = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue | Where-Object { [int]$_.OwningProcess -eq $routerPid }
    if (-not $legacyListener) { throw "Legacy PID does not own the listening socket on port $Port. No process was changed." }
    if ($PSCmdlet.ShouldProcess("legacy llama-server.exe PID $routerPid on 127.0.0.1:$Port", "Stop verified legacy CRAI Model Router")) {
        Stop-Process -Id $routerPid -ErrorAction Stop
        $legacyDeadline = [DateTime]::UtcNow.AddSeconds($WaitSeconds)
        do {
            Start-Sleep -Milliseconds 250
            $legacyStillRunning = Get-CimInstance Win32_Process -Filter "ProcessId = $routerPid" -ErrorAction SilentlyContinue
            if (-not $legacyStillRunning) { break }
        } while ([DateTime]::UtcNow -lt $legacyDeadline)
        if ($legacyStillRunning) {
            $legacyRecheck = Get-CimInstance Win32_Process -Filter "ProcessId = $routerPid" -ErrorAction SilentlyContinue
            if ($legacyRecheck -and [IO.Path]::GetFileName([string]$legacyRecheck.ExecutablePath) -ieq "llama-server.exe" -and ([string]$legacyRecheck.CommandLine).IndexOf($legacyPresetPath, [StringComparison]::OrdinalIgnoreCase) -ge 0) {
                Stop-Process -Id $routerPid -Force -ErrorAction Stop
            }
        }
        $legacyFinal = Get-CimInstance Win32_Process -Filter "ProcessId = $routerPid" -ErrorAction SilentlyContinue
        if ($legacyFinal) { throw "Legacy Router PID $routerPid is still running. The PID file was preserved." }
        Remove-Item -LiteralPath $pidPath -Force
        Write-Host "Legacy CRAI Model Router stopped. Logs, models, and configuration were preserved."
    }
    return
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
        $recheckCommandLine = [string]$recheck.CommandLine
        $recheckPortMatches = $recheckCommandLine -match $portPattern
        $recheckStartMatches = $false
        try {
            $recheckStart = [Management.ManagementDateTimeConverter]::ToDateTime([string]$recheck.CreationDate).ToUniversalTime()
            $recheckStartMatches = [Math]::Abs(($recheckStart - $recordedStart).TotalSeconds) -le 3
        }
        catch {
            $recheckStartMatches = $false
        }
        $sameRouterProcess = $recheck -and
            [string]::Equals([IO.Path]::GetFullPath([string]$recheck.ExecutablePath), $expectedExecutable, [StringComparison]::OrdinalIgnoreCase) -and
            $recheckCommandLine.IndexOf($presetPath, [StringComparison]::OrdinalIgnoreCase) -ge 0 -and
            $recheckCommandLine.IndexOf($modelsDirectory, [StringComparison]::OrdinalIgnoreCase) -ge 0 -and
            $recheckPortMatches -and
            $recheckStartMatches
        if ($sameRouterProcess) {
            Stop-Process -Id $routerPid -Force -ErrorAction Stop
        }
        else {
            throw "PID $routerPid no longer identifies the original CRAI Router. Refusing forced termination."
        }
    }
    $final = Get-CimInstance Win32_Process -Filter "ProcessId = $routerPid" -ErrorAction SilentlyContinue
    if ($final) { throw "Router PID $routerPid is still running. PID and metadata files were preserved for manual recovery." }
    Remove-Item -LiteralPath $pidPath, $metadataPath -Force
    Write-Host "CRAI Model Router stopped. Model files, logs, and configuration were preserved."
}
