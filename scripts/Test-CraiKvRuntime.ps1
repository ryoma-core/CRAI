[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BaseUrl
)

$ErrorActionPreference = "Stop"
$BaseUrl = $BaseUrl.Trim().TrimEnd("/")
if (-not ($BaseUrl.StartsWith("http://") -or $BaseUrl.StartsWith("https://"))) {
    throw "BaseUrl must use http:// or https://."
}

$props = Invoke-RestMethod -Method Get -Uri "$BaseUrl/props" -TimeoutSec 15
$kv = $props.crai_native_telemetry.kv
if ($null -eq $kv) {
    throw "Native KV telemetry is unavailable. Build and run the CRAI-instrumented llama.cpp server."
}

foreach ($field in @("capacity_bytes", "occupied_bytes_estimate", "occupied_cells", "total_cells")) {
    if ($null -eq $kv.$field -or [int64]$kv.$field -lt 0) {
        throw "Native KV telemetry field is missing or invalid: $field"
    }
}
if ([int64]$kv.capacity_bytes -le 0) {
    throw "The live llama.cpp context reports no allocated KV capacity."
}
if ([int64]$kv.occupied_bytes_estimate -gt [int64]$kv.capacity_bytes) {
    throw "KV occupied-byte estimate exceeds physical allocation capacity."
}
if ([int64]$kv.occupied_cells -gt [int64]$kv.total_cells) {
    throw "KV occupied cells exceed total cell capacity."
}

try {
    $slots = @(Invoke-RestMethod -Method Get -Uri "$BaseUrl/slots" -TimeoutSec 15)
} catch {
    throw "The llama.cpp /slots endpoint is unavailable. Start the server with --slots. $($_.Exception.Message)"
}
$active = @($slots | Where-Object { $_.is_processing }).Count
$resident = @($slots | Where-Object { [int64]$_.n_prompt_tokens -gt 0 }).Count

$result = [ordered]@{
    verified = $true
    kv_capacity_bytes = [int64]$kv.capacity_bytes
    kv_occupied_bytes_estimate = [int64]$kv.occupied_bytes_estimate
    kv_occupied_cells = [int64]$kv.occupied_cells
    kv_total_cells = [int64]$kv.total_cells
    kv_type_k = [string]$kv.type_k
    kv_type_v = [string]$kv.type_v
    active_sequences = $active
    resident_sequences = $resident
    slots = $slots.Count
}
$result | ConvertTo-Json -Depth 4
