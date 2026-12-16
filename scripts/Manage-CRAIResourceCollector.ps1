[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)]
    [ValidateSet('Start','Stop','Status','InstallLogonTask','UninstallLogonTask')]
    [string]$Action,
    [string]$ProjectId,
    [string]$ApiBaseUrl = 'http://127.0.0.1:8080',
    [ValidateRange(5,3600)][int]$IntervalSeconds = 15,
    [string[]]$ProcessNames = @('CRAI-Backend','llama-server','llama','blender')
)

$ErrorActionPreference = 'Stop'
$taskName = 'CRAI Resource Telemetry Collector'
$stateRoot = Join-Path $env:LOCALAPPDATA 'CRAI\state'
$logRoot = Join-Path $env:LOCALAPPDATA 'CRAI\logs'
$statePath = Join-Path $stateRoot 'resource-collector.json'
$collectorPath = Join-Path $PSScriptRoot 'Collect-CRAIResourceTelemetry.ps1'
New-Item -ItemType Directory -Path $stateRoot,$logRoot -Force | Out-Null

function Get-CollectorProcess {
    # The state file is a convenience, not the source of process identity. A
    # crash between Start-Process and writing the file must not launch a second
    # collector on the next Start/Logon invocation.
    $state = $null
    if (Test-Path -LiteralPath $statePath) {
        $state = Get-Content -LiteralPath $statePath -Raw | ConvertFrom-Json
        $process = Get-Process -Id ([int]$state.process_id) -ErrorAction SilentlyContinue
        if ($null -ne $process) {
            $command = Get-CimInstance Win32_Process -Filter ('ProcessId={0}' -f [int]$state.process_id) -ErrorAction SilentlyContinue
            if ($null -eq $command -or $command.CommandLine -notlike ('*' + [IO.Path]::GetFileName($collectorPath) + '*')) {
                throw 'Stored PID is active but does not identify the CRAI telemetry collector; refusing to manage it.'
            }
            return [pscustomobject]@{ Process=$process; State=$state }
        }
        # Stale PID state is removed only after checking for an orphaned
        # collector below. PIDs can be reused by unrelated Windows processes.
    }

    $escapedPath = [Regex]::Escape([IO.Path]::GetFullPath($collectorPath))
    $candidates = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
        Where-Object {
            $_.Name -in @('pwsh.exe','powershell.exe') -and
            $_.CommandLine -match ('(?i)-File\s+["'']?' + $escapedPath + '(["'']?\s|$)')
        })
    if ($candidates.Count -gt 1) {
        throw ('Found {0} CRAI collector processes without an unambiguous owner state; refusing to start or stop any of them.' -f $candidates.Count)
    }
    if ($candidates.Count -eq 1) {
        $candidate = $candidates[0]
        $process = Get-Process -Id ([int]$candidate.ProcessId) -ErrorAction SilentlyContinue
        if ($null -eq $process) { return $null }
        $projectMatch = [Regex]::Match($candidate.CommandLine,'(?i)-ProjectId\s+["'']?([^\s"'']+)')
        $projectId = if ($projectMatch.Success) { $projectMatch.Groups[1].Value } else { $null }
        $recoveredState = [pscustomobject]@{
            process_id = [int]$candidate.ProcessId
            project_id = $projectId
            started_at = $null
            recovered_from_process_table = $true
        }
        return [pscustomobject]@{ Process=$process; State=$recoveredState }
    }
    Remove-Item -LiteralPath $statePath -Force -ErrorAction SilentlyContinue
    return $null
}

switch ($Action) {
    'Start' {
        # Serialize concurrent logon/manual starts. Process-table recovery below
        # handles crashes; this mutex closes the check-then-launch race.
        $managerMutex = [Threading.Mutex]::new($false, 'Local\CRAI.ResourceCollector.Manager')
        $lockAcquired = $false
        try {
            $lockAcquired = $managerMutex.WaitOne(10000)
            if (-not $lockAcquired) { throw 'Timed out waiting for the CRAI collector manager lock.' }
        if ([string]::IsNullOrWhiteSpace($ProjectId)) { throw 'ProjectId is required for Start.' }
        $existing = Get-CollectorProcess
        if ($null -ne $existing) {
            if ($existing.State.project_id -ne $ProjectId) {
                throw 'A collector is already running for a different ProjectId. Stop it before changing projects.'
            }
            Write-Output ('RUNNING pid={0} project={1}' -f $existing.Process.Id,$ProjectId)
            break
        }
        if (-not (Test-Path -LiteralPath $collectorPath)) { throw "Collector script not found: $collectorPath" }
        $token = [Environment]::GetEnvironmentVariable('CRAI_CONTROL_TOKEN')
        if ([string]::IsNullOrWhiteSpace($token) -or $token.Length -lt 32 -or $token.Length -gt 256) {
            throw 'CRAI_CONTROL_TOKEN must be present in the current user environment and contain 32-256 characters.'
        }
        $engine = if (Get-Command pwsh.exe -ErrorAction SilentlyContinue) { 'pwsh.exe' } else { 'powershell.exe' }
        $stdout = Join-Path $logRoot 'resource-collector.stdout.log'
        $stderr = Join-Path $logRoot 'resource-collector.stderr.log'
        $processNameArguments = ($ProcessNames | ForEach-Object { '"{0}"' -f $_ }) -join ','
        $arguments = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{0}" -ProjectId "{1}" -ApiBaseUrl "{2}" -IntervalSeconds {3} -ProcessNames {4}' -f
            $collectorPath,$ProjectId,$ApiBaseUrl,$IntervalSeconds,$processNameArguments
        $child = Start-Process -FilePath $engine -ArgumentList $arguments -WindowStyle Hidden -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        Start-Sleep -Milliseconds 300
        $child.Refresh()
        if ($child.HasExited) { throw ('Collector exited during startup. Inspect {0}' -f $stderr) }
        [pscustomobject]@{
            process_id = $child.Id
            project_id = $ProjectId
            api_base_url = $ApiBaseUrl
            interval_seconds = $IntervalSeconds
            started_at = (Get-Date).ToUniversalTime().ToString('o')
        } | ConvertTo-Json | Set-Content -LiteralPath $statePath -Encoding UTF8
        Write-Output ('STARTED pid={0} project={1}' -f $child.Id,$ProjectId)
        } finally {
            if ($lockAcquired) { $managerMutex.ReleaseMutex() }
            $managerMutex.Dispose()
        }
    }
    'Stop' {
        $existing = Get-CollectorProcess
        if ($null -eq $existing) {
            Remove-Item -LiteralPath $statePath -Force -ErrorAction SilentlyContinue
            Write-Output 'STOPPED (not running)'
            break
        }
        Stop-Process -Id $existing.Process.Id -Force
        try { $existing.Process.WaitForExit(10000) | Out-Null } catch { }
        Remove-Item -LiteralPath $statePath -Force -ErrorAction SilentlyContinue
        Write-Output ('STOPPED pid={0}' -f $existing.Process.Id)
    }
    'Status' {
        $existing = Get-CollectorProcess
        if ($null -eq $existing) {
            Remove-Item -LiteralPath $statePath -Force -ErrorAction SilentlyContinue
            Write-Output 'STOPPED'
        } else {
            Write-Output ('RUNNING pid={0} project={1} started={2}' -f $existing.Process.Id,$existing.State.project_id,$existing.State.started_at)
        }
    }
    'InstallLogonTask' {
        if ([string]::IsNullOrWhiteSpace($ProjectId)) { throw 'ProjectId is required for InstallLogonTask.' }
        $engine = if (Get-Command pwsh.exe -ErrorAction SilentlyContinue) { (Get-Command pwsh.exe).Source } else { (Get-Command powershell.exe).Source }
        $taskArguments = '-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{0}" -Action Start -ProjectId "{1}" -ApiBaseUrl "{2}" -IntervalSeconds {3}' -f $PSCommandPath,$ProjectId,$ApiBaseUrl,$IntervalSeconds
        $taskAction = New-ScheduledTaskAction -Execute $engine -Argument $taskArguments
        $trigger = New-ScheduledTaskTrigger -AtLogOn -User ([Security.Principal.WindowsIdentity]::GetCurrent().Name)
        $principal = New-ScheduledTaskPrincipal -UserId ([Security.Principal.WindowsIdentity]::GetCurrent().Name) -LogonType Interactive -RunLevel Limited
        $settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero)
        Register-ScheduledTask -TaskName $taskName -Action $taskAction -Trigger $trigger -Principal $principal -Settings $settings -Description 'Starts the CRAI Windows resource telemetry collector at interactive logon.' -Force | Out-Null
        Write-Output ('INSTALLED logon task="{0}" project={1}' -f $taskName,$ProjectId)
    }
    'UninstallLogonTask' {
        & $PSCommandPath -Action Stop
        Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
        Write-Output ('UNINSTALLED logon task="{0}"' -f $taskName)
    }
}
