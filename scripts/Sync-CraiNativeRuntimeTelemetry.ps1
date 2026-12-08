[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$BackendUrl,
    [Parameter(Mandatory = $true)]
    [ValidateNotNullOrEmpty()]
    [string]$ProjectId,
    [Parameter(Mandatory = $true)]
    [ValidateRange(1, 2147483647)]
    [int]$RuntimeProcessId,
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^sha256:[0-9a-fA-F]{64}$')]
    [string]$ModelFingerprint,
    [string]$RuntimeUrl = "http://127.0.0.1:8081",
    [ValidateRange(1, 3600)]
    [int]$IntervalSeconds = 5,
    [switch]$Once
)

$ErrorActionPreference = "Stop"
$ControlToken = [string]$env:CRAI_CONTROL_TOKEN
if ($ControlToken.Length -lt 32 -or $ControlToken.Length -gt 256) {
    throw "CRAI_CONTROL_TOKEN must be configured with 32-256 characters."
}

$RuntimeProcess = Get-CimInstance Win32_Process -Filter "ProcessId = $RuntimeProcessId" -ErrorAction Stop
if (-not $RuntimeProcess -or $RuntimeProcess.Name -ne "llama-server.exe") {
    throw "PID $RuntimeProcessId is not a running llama-server.exe process."
}
$CreationTime = ([datetime]$RuntimeProcess.CreationDate).ToUniversalTime().ToString("o")
$Identity = "$RuntimeProcessId|$CreationTime|$($RuntimeUrl.TrimEnd('/'))|$ModelFingerprint"
$Sha256 = [Security.Cryptography.SHA256]::Create()
try {
    $IdentityHash = [BitConverter]::ToString(
        $Sha256.ComputeHash([Text.Encoding]::UTF8.GetBytes($Identity))
    ).Replace("-", "").ToLowerInvariant()
}
finally {
    $Sha256.Dispose()
}
$RuntimeInstanceId = "llama-server:$IdentityHash"
$TelemetryUri = "{0}/api/projects/{1}/runtime/native-telemetry" -f $BackendUrl.TrimEnd('/'), [uri]::EscapeDataString($ProjectId)
$Headers = @{ "x-crai-control-token" = $ControlToken }

function Get-OptionalInt64($Object, [string]$Name) {
    if ($null -eq $Object -or $null -eq $Object.$Name) {
        return $null
    }
    return [long]$Object.$Name
}

function Send-NativeTelemetry {
    $PropsUri = "{0}/props" -f $RuntimeUrl.TrimEnd('/')
    $Props = Invoke-RestMethod -Method Get -Uri $PropsUri -TimeoutSec 15
    if ($null -eq $Props.crai_native_telemetry) {
        throw "Runtime /props does not expose crai_native_telemetry. Build and start the pinned CRAI-instrumented llama-server first."
    }

    $Native = $Props.crai_native_telemetry
    $Kv = $Native.kv
    $Moe = $Native.moe
    if ($null -eq $Kv -and $null -eq $Moe) {
        Write-Warning "The runtime has no supported KV or MoE telemetry in this snapshot; no sample was submitted."
        return
    }

    $Payload = [ordered]@{
        runtime_instance_id = $RuntimeInstanceId
        model_fingerprint = $ModelFingerprint.ToLowerInvariant()
        process_id = [long]$RuntimeProcessId
        observed_at_unix_ms = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        kv_capacity_bytes = (Get-OptionalInt64 $Kv "capacity_bytes")
        kv_used_bytes = (Get-OptionalInt64 $Kv "used_bytes")
        kv_occupied_cells = (Get-OptionalInt64 $Kv "occupied_cells")
        kv_total_cells = (Get-OptionalInt64 $Kv "total_cells")
        kv_type_k = $(if ($Kv) { [string]$Kv.type_k } else { $null })
        kv_type_v = $(if ($Kv) { [string]$Kv.type_v } else { $null })
        moe_cache_capacity_bytes = (Get-OptionalInt64 $Moe "cache_capacity_bytes")
        moe_cache_resident_bytes = $null
        moe_cache_hits = (Get-OptionalInt64 $Moe "cache_hits")
        moe_cache_misses = (Get-OptionalInt64 $Moe "cache_misses")
        moe_cache_evictions = (Get-OptionalInt64 $Moe "cache_evictions")
        moe_cpu_fallbacks = (Get-OptionalInt64 $Moe "cpu_fallbacks")
        moe_transfer_bytes = (Get-OptionalInt64 $Moe "transfer_bytes")
        moe_transfer_duration_us = $null
        moe_prefetch_hits = $null
        moe_prefetch_misses = $null
        layers = @()
    }
    $Body = $Payload | ConvertTo-Json -Depth 8
    $Response = Invoke-RestMethod -Method Post -Uri $TelemetryUri -Headers $Headers -ContentType "application/json" -Body $Body -TimeoutSec 15
    Write-Host ("Native telemetry submitted: runtime={0}, duplicate={1}, layers={2}" -f $RuntimeInstanceId, $Response.duplicate, $Response.layer_count)
}

do {
    try {
        Send-NativeTelemetry
    }
    catch {
        Write-Warning ("Native telemetry sample failed: {0}" -f $_.Exception.Message)
        if ($Once) {
            throw
        }
    }
    if (-not $Once) {
        Start-Sleep -Seconds $IntervalSeconds
    }
} while (-not $Once)
