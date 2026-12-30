#requires -Version 5.1
[CmdletBinding()]
param(
    [string]$OutputPath = '',
    [string[]]$RuntimeEndpoints = @(
        'http://127.0.0.1:8081',
        'http://127.0.0.1:8082',
        'http://127.0.0.1:8083',
        'http://127.0.0.1:8084'
    ),
    [string]$ElasticsearchUrl = 'http://127.0.0.1:9200'
)

$ErrorActionPreference = 'Stop'

function Protect-CommandLine {
    param([AllowNull()][string]$Value)
    if ([string]::IsNullOrWhiteSpace($Value)) { return $Value }
    $safe = $Value
    $safe = [regex]::Replace($safe, '(?i)(--(?:api-key|password|token|secret)(?:=|\s+))("[^"]*"|\S+)', '$1<redacted>')
    $safe = [regex]::Replace($safe, '(?i)((?:CRAI_[A-Z0-9_]*(?:KEY|PASSWORD|TOKEN|SECRET))=)(("[^"]*")|\S+)', '$1<redacted>')
    return $safe
}

function Get-HttpProbe {
    param([string]$Uri)
    $result = [ordered]@{ uri = $Uri; reachable = $false; status_code = $null; response = $null; error = $null }
    try {
        $response = Invoke-WebRequest -UseBasicParsing -Uri $Uri -TimeoutSec 3 -ErrorAction Stop
        $result.reachable = $true
        $result.status_code = [int]$response.StatusCode
        if ($response.Content) {
            try { $result.response = $response.Content | ConvertFrom-Json } catch { $result.response = $response.Content.Substring(0, [Math]::Min(500, $response.Content.Length)) }
        }
    } catch {
        if ($_.Exception.Response) {
            try { $result.status_code = [int]$_.Exception.Response.StatusCode } catch { }
        }
        $result.error = $_.Exception.Message
    }
    return [pscustomobject]$result
}

if ([string]::IsNullOrWhiteSpace($OutputPath)) {
    $OutputPath = Join-Path $env:TEMP ("crai-runtime-diagnostics-{0}.json" -f (Get-Date -Format 'yyyyMMdd-HHmmss'))
}
$OutputPath = [IO.Path]::GetFullPath($OutputPath)
$outputDirectory = Split-Path -Parent $OutputPath
if (-not (Test-Path -LiteralPath $outputDirectory -PathType Container)) {
    New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null
}

$safeEnvironmentNames = @(
    'CRAI_HOME', 'CRAI_RUNTIME_URL', 'CRAI_RUNTIME_FAILOVER_URL',
    'CRAI_REASONING_RUNTIME_URL', 'CRAI_REASONING_MODEL',
    'CRAI_AGENT_ARCHITECT_URL', 'CRAI_AGENT_ARCHITECT_MODEL',
    'CRAI_AGENT_DEVELOPER_URL', 'CRAI_AGENT_DEVELOPER_MODEL',
    'CRAI_AGENT_REVIEWER_URL', 'CRAI_AGENT_REVIEWER_MODEL',
    'CRAI_AGENT_TESTER_URL', 'CRAI_AGENT_TESTER_MODEL',
    'CRAI_AGENT_CITATION_REVIEWER_URL', 'CRAI_AGENT_CITATION_REVIEWER_MODEL',
    'CRAI_PRIMARY_MODEL_SHA256', 'CRAI_MODEL_SHA256',
    'CRAI_AGENT_REVIEWER_MODEL_SHA256', 'CRAI_AGENT_TESTER_MODEL_SHA256',
    'CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256',
    'CRAI_ELASTICSEARCH_URL', 'CRAI_ELASTICSEARCH_REQUIRED',
    'CRAI_ELASTICSEARCH_INDEX_PREFIX',
    'CRAI_KNOWLEDGE_DIR', 'CRAI_KNOWLEDGE_SOURCE_DIR',
    'CRAI_KNOWLEDGE_CATALOG_DIR', 'CRAI_DATA_DIR', 'CRAI_CONFIG_DIR',
    'CRAI_CHAT_HYBRID_RETRIEVAL_ENABLED',
    'CRAI_HYBRID_RETRIEVAL_ENABLED', 'CRAI_KNOWLEDGE_ANN_ENABLED',
    'CRAI_KOREAN_QUERY_TRANSLATION', 'CRAI_TEXT_MODEL_ID'
)
$environment = [ordered]@{}
foreach ($name in $safeEnvironmentNames) {
    $value = [Environment]::GetEnvironmentVariable($name, 'Process')
    $environment[$name] = if ($null -eq $value -or $value -eq '') { '<unset>' } else { $value }
}

$storageEnvironmentScopes = [ordered]@{}
foreach ($name in @(
    'CRAI_HOME', 'CRAI_KNOWLEDGE_DIR', 'CRAI_KNOWLEDGE_SOURCE_DIR',
    'CRAI_KNOWLEDGE_CATALOG_DIR', 'CRAI_DATA_DIR', 'CRAI_CONFIG_DIR'
)) {
    $storageEnvironmentScopes[$name] = [ordered]@{
        process = [Environment]::GetEnvironmentVariable($name, 'Process')
        user = [Environment]::GetEnvironmentVariable($name, 'User')
        machine = [Environment]::GetEnvironmentVariable($name, 'Machine')
    }
}

$serviceNames = @('CRAI-Runtime', 'CRAI-Embedding', 'CRAI-Reviewer', 'CRAI-Tester', 'CRAI-Backend', 'CRAI-Web')
$services = foreach ($name in $serviceNames) {
    $service = Get-CimInstance Win32_Service -Filter ("Name='{0}'" -f $name.Replace("'", "''")) -ErrorAction SilentlyContinue
    if ($service) {
        $serviceEnvironment = $null
        $nssmEnvironmentExtra = $null
        $registryPath = "HKLM:\SYSTEM\CurrentControlSet\Services\$name"
        if (Test-Path -LiteralPath $registryPath) {
            try {
                $serviceEnvironment = (Get-ItemProperty -LiteralPath $registryPath -Name Environment -ErrorAction Stop).Environment
            } catch { }
        }
        $nssmParametersPath = Join-Path $registryPath 'Parameters'
        if (Test-Path -LiteralPath $nssmParametersPath) {
            try {
                $nssmEnvironmentExtra = @(
                    (Get-ItemProperty -LiteralPath $nssmParametersPath -Name AppEnvironmentExtra -ErrorAction Stop).AppEnvironmentExtra |
                        Where-Object { $_ -match '^(?i:CRAI_(HOME|KNOWLEDGE_DIR|KNOWLEDGE_SOURCE_DIR|KNOWLEDGE_CATALOG_DIR|DATA_DIR|CONFIG_DIR|ELASTICSEARCH_URL|KNOWLEDGE_ANN_ENABLED))=' }
                )
            } catch { }
        }
        [pscustomobject]@{
            name = $service.Name
            state = $service.State
            start_mode = $service.StartMode
            start_name = $service.StartName
            process_id = $service.ProcessId
            path_name = Protect-CommandLine $service.PathName
            service_environment = $serviceEnvironment
            nssm_app_environment_extra_storage_paths = @($nssmEnvironmentExtra)
        }
    } else {
        [pscustomobject]@{ name = $name; installed = $false }
    }
}

$processes = Get-CimInstance Win32_Process -Filter "Name='llama-server.exe' OR Name='crai-backend.exe'" -ErrorAction SilentlyContinue |
    ForEach-Object {
        $owner = $null
        try { $owner = Invoke-CimMethod -InputObject $_ -MethodName GetOwner -ErrorAction Stop } catch { }
        [pscustomobject]@{
            name = $_.Name
            process_id = $_.ProcessId
            parent_process_id = $_.ParentProcessId
            executable_path = $_.ExecutablePath
            command_line = Protect-CommandLine $_.CommandLine
            owner = if ($owner -and $owner.ReturnValue -eq 0) { "$($owner.Domain)\$($owner.User)" } else { $null }
            working_set_bytes = $_.WorkingSetSize
            virtual_bytes = $_.VirtualSize
        }
    }

$runtimeProbes = foreach ($endpoint in $RuntimeEndpoints) {
    [pscustomobject]@{
        endpoint = $endpoint
        health = Get-HttpProbe ($endpoint.TrimEnd('/') + '/health')
        models = Get-HttpProbe ($endpoint.TrimEnd('/') + '/v1/models')
    }
}
$elasticsearch = [pscustomobject]@{
    root = Get-HttpProbe ($ElasticsearchUrl.TrimEnd('/') + '/')
    cluster_health = Get-HttpProbe ($ElasticsearchUrl.TrimEnd('/') + '/_cluster/health')
}

$gpu = [ordered]@{ nvidia_smi_available = $false; query = $null; compute_processes = $null; error = $null }
$nvidiaSmi = Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue
if ($nvidiaSmi) {
    $gpu.nvidia_smi_available = $true
    try {
        $gpu.query = & $nvidiaSmi.Source --query-gpu=name,driver_version,memory.total,memory.used,memory.free,utilization.gpu,utilization.memory,temperature.gpu,power.draw --format=csv,noheader,nounits 2>&1
        $gpu.compute_processes = & $nvidiaSmi.Source --query-compute-apps=pid,process_name,used_memory --format=csv,noheader,nounits 2>&1
    } catch { $gpu.error = $_.Exception.Message }
} else {
    $gpu.error = 'nvidia-smi.exe was not found in PATH.'
}

$report = [ordered]@{
    generated_at = (Get-Date).ToString('o')
    read_only = $true
    machine = [ordered]@{
        computer_name = $env:COMPUTERNAME
        os = (Get-CimInstance Win32_OperatingSystem).Caption
        os_version = (Get-CimInstance Win32_OperatingSystem).Version
    }
    process_environment = $environment
    storage_environment_scopes = $storageEnvironmentScopes
    services = @($services)
    processes = @($processes)
    runtime_endpoints = @($runtimeProbes)
    elasticsearch = $elasticsearch
    gpu = $gpu
    notes = @(
        'This report does not change services, environment variables, model processes, or databases.',
        'Process environment blocks are not readable through Win32_Process; effective Backend configuration is confirmed by the Backend startup diagnostic log.',
        'Service registry Environment values are shown only when explicitly configured.'
    )
}
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $OutputPath -Encoding UTF8
Write-Host "CRAI runtime diagnostics written to: $OutputPath" -ForegroundColor Green
Write-Host "Runtime endpoints probed: $($RuntimeEndpoints.Count); services inspected: $($serviceNames.Count)." -ForegroundColor Cyan
Write-Host "No services or processes were modified." -ForegroundColor DarkGray
