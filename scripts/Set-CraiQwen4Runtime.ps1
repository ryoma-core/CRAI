#requires -Version 5.1
[CmdletBinding(SupportsShouldProcess = $true)]
param(
    [string]$CraiHome = $(if ($env:CRAI_HOME) { $env:CRAI_HOME } else { 'D:\RYOMA-AI' }),
    [string]$RuntimeService = 'CRAI-Runtime',
    [string]$BackendService = 'CRAI-Backend',
    [string]$NssmPath = 'C:\Program Files\CRAI\nssm\nssm.exe',
    [switch]$RestartServices
)

$ErrorActionPreference = 'Stop'
$modelsRoot = if ($env:CRAI_MODELS_DIR) { [IO.Path]::GetFullPath($env:CRAI_MODELS_DIR) } else { Join-Path ([IO.Path]::GetFullPath($CraiHome)) 'Models' }
$modelDirectory = Join-Path $modelsRoot 'Qwen4-35B-A3B'
$modelName = 'Qwen4-35B-A3B'
$modelFile = 'Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf'
$modelPath = Join-Path $modelDirectory $modelFile
$shards = @(
    $modelFile,
    'Qwen4-35B-A3B-Q4_K_M-00002-of-00003.gguf',
    'Qwen4-35B-A3B-Q4_K_M-00003-of-00003.gguf'
)

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run PowerShell as Administrator.'
}
if (-not (Test-Path -LiteralPath $NssmPath -PathType Leaf)) {
    throw "NSSM executable not found: $NssmPath"
}

foreach ($shard in $shards) {
    $path = Join-Path $modelDirectory $shard
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
        throw "Qwen4 shard is missing. No service settings were changed: $path"
    }
    if ((Get-Item -LiteralPath $path).Length -le 1MB) {
        throw "Qwen4 shard is unexpectedly small. No service settings were changed: $path"
    }
}
$magic = [IO.File]::ReadAllBytes($modelPath)
if ([Text.Encoding]::ASCII.GetString($magic, 0, 4) -ne 'GGUF') {
    throw "Primary model shard is not a GGUF file. No service settings were changed: $modelPath"
}

$runtime = Get-CimInstance Win32_Service -Filter "Name='$RuntimeService'" -ErrorAction Stop
$backend = Get-CimInstance Win32_Service -Filter "Name='$BackendService'" -ErrorAction Stop
if (-not $runtime -or -not $backend) { throw 'Required CRAI NSSM services were not found.' }

# Keep generation and batch CPU thread pools explicitly aligned.
# threads-batch controls prompt/batch evaluation; it does not guarantee
# parallel execution of each single-token decode step.
$runtimeParameters = @(
    '--model', $modelPath,
    '--host', '127.0.0.1',
    '--port', '8081',
    '--ctx-size', '8192',
    '--n-gpu-layers', '99',
    '--threads', '20',
    '--threads-batch', '20',
    '--device', 'Vulkan1',
    '--cpu-moe',
    '--moe-cache-mib', '3072',
    '--reasoning-budget', '4096'
) -join ' '
$runtimeRegistry = "HKLM:\SYSTEM\CurrentControlSet\Services\$RuntimeService\Parameters"
$backendRegistry = "HKLM:\SYSTEM\CurrentControlSet\Services\$BackendService\Parameters"
if (-not (Test-Path -LiteralPath $runtimeRegistry) -or -not (Test-Path -LiteralPath $backendRegistry)) {
    throw 'NSSM Parameters registry keys are missing. No settings were changed.'
}

$currentEnvironment = (Get-ItemProperty -LiteralPath $backendRegistry -Name AppEnvironmentExtra -ErrorAction SilentlyContinue).AppEnvironmentExtra
$environmentEntries = @()
if ($null -ne $currentEnvironment) { $environmentEntries = @($currentEnvironment) }
$managedNames = @('CRAI_MODEL', 'CRAI_TEXT_MODEL_PATH', 'CRAI_TEXT_MODEL_ID')
$preserved = @($environmentEntries | Where-Object {
    $entry = [string]$_
    $name = ($entry -split '=', 2)[0]
    $managedNames -notcontains $name
})
$desiredEnvironment = @(
    $preserved
    "CRAI_MODEL=$modelPath"
    "CRAI_TEXT_MODEL_PATH=$modelPath"
    "CRAI_TEXT_MODEL_ID=$modelName"
)

Write-Host "Target model: $modelName" -ForegroundColor Cyan
Write-Host "Primary shard: $modelPath"
Write-Host "Runtime parameters: $runtimeParameters"
Write-Host 'Backend service environment: CRAI_MODEL, CRAI_TEXT_MODEL_PATH, CRAI_TEXT_MODEL_ID'
Write-Host 'Other Backend AppEnvironmentExtra entries will be preserved.'

if ($PSCmdlet.ShouldProcess($RuntimeService, 'Set NSSM AppParameters to Qwen4-35B-A3B')) {
    & $NssmPath set $RuntimeService AppParameters $runtimeParameters
    if ($LASTEXITCODE -ne 0) { throw 'Failed to update CRAI-Runtime AppParameters.' }
}
if ($PSCmdlet.ShouldProcess($BackendService, 'Set model identity environment to Qwen4-35B-A3B')) {
    New-ItemProperty -LiteralPath $backendRegistry -Name AppEnvironmentExtra -PropertyType MultiString -Value $desiredEnvironment -Force | Out-Null
}

[Environment]::SetEnvironmentVariable('CRAI_MODEL', $modelPath, 'Machine')
[Environment]::SetEnvironmentVariable('CRAI_TEXT_MODEL_PATH', $modelPath, 'Machine')
[Environment]::SetEnvironmentVariable('CRAI_TEXT_MODEL_ID', $modelName, 'Machine')

Write-Host ''
Write-Host 'Configured values (read-back):' -ForegroundColor Green
& $NssmPath get $RuntimeService AppParameters
(Get-ItemProperty -LiteralPath $backendRegistry -Name AppEnvironmentExtra).AppEnvironmentExtra |
    Where-Object { $_ -match '^(CRAI_MODEL|CRAI_TEXT_MODEL_PATH|CRAI_TEXT_MODEL_ID)=' }

if ($RestartServices) {
    if ($PSCmdlet.ShouldProcess('CRAI-Runtime and CRAI-Backend', 'Restart services to apply model settings')) {
        Restart-Service -Name $RuntimeService -Force
        Restart-Service -Name $BackendService -Force
        Write-Host 'Services restarted. Verify /v1/models and /api/runtime/status before using CRAI.'
    }
}
else {
    Write-Host 'Services were not restarted. Run crai restart runtime and crai restart backend after reviewing the read-back values.'
}
