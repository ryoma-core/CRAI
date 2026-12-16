[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $AgentExecutable,
    [string] $BlenderExecutable,
    [string] $TaskName = "CRAI Asset Agent Collector"
)

$ErrorActionPreference = "Stop"
$agentPath = (Resolve-Path -LiteralPath $AgentExecutable).Path
if (-not (Test-Path -LiteralPath $agentPath -PathType Leaf)) {
    throw "Asset Agent executable does not exist: $AgentExecutable"
}
if ($BlenderExecutable) {
    $blenderPath = (Resolve-Path -LiteralPath $BlenderExecutable).Path
    if (-not (Test-Path -LiteralPath $blenderPath -PathType Leaf)) {
        throw "Blender executable does not exist: $BlenderExecutable"
    }
} else {
    $blenderPath = $null
}

$appData = Join-Path $env:LOCALAPPDATA "CRAI"
New-Item -ItemType Directory -Path $appData -Force | Out-Null
$runnerPath = Join-Path $appData "run-asset-agent-collector.ps1"
$runnerLines = @('$ErrorActionPreference = ''Stop''')
if ($blenderPath) {
    $runnerLines += ('$env:BLENDER_EXE = ''' + $blenderPath.Replace("'", "''") + '''')
}
$runnerLines += ('& ''' + $agentPath.Replace("'", "''") + ''' run')
$runnerLines += 'exit $LASTEXITCODE'
Set-Content -LiteralPath $runnerPath -Value $runnerLines -Encoding UTF8

$currentUser = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
$action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Argument ('-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "{0}"' -f $runnerPath) -WorkingDirectory $appData
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $currentUser
$principal = New-ScheduledTaskPrincipal -UserId $currentUser -LogonType Interactive -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::Zero)
$task = New-ScheduledTask -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Description "Starts the paired CRAI Asset Agent Collector at user logon and restarts it after failures."

Register-ScheduledTask -TaskName $TaskName -InputObject $task -Force | Out-Null
Start-ScheduledTask -TaskName $TaskName
Write-Output "Installed and started scheduled task '$TaskName' for $currentUser."
Write-Output "Runner: $runnerPath"
