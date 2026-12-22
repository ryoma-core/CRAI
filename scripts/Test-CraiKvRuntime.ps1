[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$BaseUrl,
    [switch]$ExerciseSequence,
    [switch]$UnloadModel,
    [string]$Model,
    [string]$Prompt = "CRAI KV lifecycle verification prompt.",
    [ValidateRange(1, 256)]
    [int]$MaxTokens = 16
)

$ErrorActionPreference = "Stop"
$BaseUrl = $BaseUrl.Trim().TrimEnd("/")
if (-not ($BaseUrl.StartsWith("http://") -or $BaseUrl.StartsWith("https://"))) {
    throw "BaseUrl must use http:// or https://."
}

$props = Invoke-RestMethod -Method Get -Uri "$BaseUrl/props" -TimeoutSec 15

function Get-KvTelemetry {
    try {
        $currentProps = Invoke-RestMethod -Method Get -Uri "$BaseUrl/props" -TimeoutSec 15
        return $currentProps.crai_native_telemetry.kv
    } catch {
        $statusCode = $null
        if ($null -ne $_.Exception.Response -and $null -ne $_.Exception.Response.StatusCode) {
            $statusCode = [int]$_.Exception.Response.StatusCode
        }
        if ($statusCode -in @(404, 405, 501)) { return $null }
        throw
    }
}

if (($ExerciseSequence -or $UnloadModel) -and [string]::IsNullOrWhiteSpace($Model)) {
    throw "-Model is required when -ExerciseSequence or -UnloadModel is specified."
}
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

$sequenceResult = $null
if ($ExerciseSequence) {
    # This mutates the selected server's KV slot. Run against an isolated test
    # server with no concurrent inference so occupancy deltas are deterministic.
    $payload = @{
        model = $Model
        messages = @(@{ role = "user"; content = $Prompt })
        max_tokens = $MaxTokens
        stream = $false
        cache_prompt = $true
    } | ConvertTo-Json -Depth 8
    $completion = Invoke-RestMethod -Method Post -Uri "$BaseUrl/v1/chat/completions" -ContentType "application/json" -Body $payload -TimeoutSec 300
    if ($null -eq $completion.id_slot) {
        throw "Chat response omitted id_slot. Verify patch 0006 is applied to the running llama-server."
    }
    $slotId = [int64]$completion.id_slot
    $afterGeneration = Get-KvTelemetry
    if ($null -eq $afterGeneration -or [int64]$afterGeneration.capacity_bytes -le 0) {
        throw "Physical KV telemetry disappeared after generation."
    }
    if ([int64]$afterGeneration.occupied_cells -le 0) {
        throw "Generation did not produce observable KV cell occupancy."
    }

    $erase = Invoke-RestMethod -Method Post -Uri "$BaseUrl/slots?id_slot=$slotId&action=erase" -TimeoutSec 30
    $erased = [int64]$erase.n_erased
    if ($erased -le 0) {
        throw "llama.cpp did not confirm KV cell release for slot $slotId."
    }
    $afterEviction = Get-KvTelemetry
    if ($null -eq $afterEviction) {
        throw "Physical KV telemetry disappeared after slot eviction."
    }
    if ([int64]$afterEviction.occupied_cells -ge [int64]$afterGeneration.occupied_cells) {
        throw "KV occupied-cell count did not decrease after idle-slot eviction. Ensure the test server is isolated."
    }
    if ([int64]$afterEviction.capacity_bytes -ne [int64]$afterGeneration.capacity_bytes) {
        throw "KV backing capacity unexpectedly changed during slot eviction; expected the context allocation to remain resident."
    }
    $sequenceResult = [ordered]@{
        slot_id = $slotId
        erased_cells = $erased
        occupied_cells_after_generation = [int64]$afterGeneration.occupied_cells
        occupied_cells_after_eviction = [int64]$afterEviction.occupied_cells
        backing_capacity_bytes = [int64]$afterEviction.capacity_bytes
    }
}

$unloadResult = $null
if ($UnloadModel) {
    # Model/context unload is the operation that releases llama.cpp's CUDA KV
    # backing allocation. Slot eviction alone only releases occupied KV cells.
    $unloadBody = @{ model = $Model } | ConvertTo-Json -Compress
    Invoke-RestMethod -Method Post -Uri "$BaseUrl/models/unload" -ContentType "application/json" -Body $unloadBody -TimeoutSec 180 | Out-Null

    $deadline = (Get-Date).AddSeconds(180)
    $modelState = $null
    do {
        $modelList = Invoke-RestMethod -Method Get -Uri "$BaseUrl/models" -TimeoutSec 15
        $entry = @($modelList.data | Where-Object { $_.id -eq $Model }) | Select-Object -First 1
        if ($null -eq $entry) {
            throw "Model '$Model' disappeared from /models before unload state could be verified."
        }
        $modelState = [string]$entry.status.value
        if ($modelState -in @("unloaded", "sleeping")) { break }
        Start-Sleep -Seconds 2
    } while ((Get-Date) -lt $deadline)
    if ($modelState -notin @("unloaded", "sleeping")) {
        throw "Timed out waiting for model '$Model' to release its llama.cpp context."
    }
    $afterUnload = Get-KvTelemetry
    if ($null -ne $afterUnload -and [int64]$afterUnload.capacity_bytes -gt 0) {
        throw "KV CUDA backing capacity remains visible after model unload."
    }
    $unloadResult = [ordered]@{
        model = $Model
        model_state = $modelState
        kv_backing_released = $true
    }
}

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
    sequence_lifecycle = $sequenceResult
    model_unload = $unloadResult
}
$result | ConvertTo-Json -Depth 6
