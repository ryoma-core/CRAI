[CmdletBinding()]
param(
    [string]$RouterUrl = "http://127.0.0.1:8081",
    [string]$BackendUrl = "http://127.0.0.1:8080",
    [string]$ImagePath,
    [switch]$RunSwitchTest
)

$ErrorActionPreference = "Stop"

function Get-UserSetting([string]$Name) {
    $value = [Environment]::GetEnvironmentVariable($Name, "Process")
    if ([string]::IsNullOrWhiteSpace($value)) {
        $value = [Environment]::GetEnvironmentVariable($Name, "User")
    }
    return $value
}

function Invoke-ProfileSwitch([string]$Profile) {
    $body = @{ profile = $Profile } | ConvertTo-Json -Compress
    return Invoke-RestMethod -Method Post -Uri "$BackendUrl/api/runtime/profile" -ContentType "application/json" -Body $body -TimeoutSec 240
}

$RouterUrl = $RouterUrl.TrimEnd("/")
$BackendUrl = $BackendUrl.TrimEnd("/")
$textModelId = Get-UserSetting "CRAI_TEXT_MODEL_ID"
$visionModelId = Get-UserSetting "CRAI_VISION_MODEL_ID"

if ([string]::IsNullOrWhiteSpace($textModelId)) {
    throw "CRAI_TEXT_MODEL_ID is not set. Run Start-CraiModelRouter.ps1 first."
}
if ([string]::IsNullOrWhiteSpace($visionModelId)) {
    throw "CRAI_VISION_MODEL_ID is not set. Run Start-CraiModelRouter.ps1 first."
}

Write-Host "Checking llama.cpp router..."
$health = Invoke-RestMethod -Method Get -Uri "$RouterUrl/health" -TimeoutSec 10
if ($health.status -ne "ok") {
    throw "llama.cpp router health check did not return status=ok."
}

$modelsResponse = Invoke-RestMethod -Method Get -Uri "$RouterUrl/models" -TimeoutSec 20
$models = @($modelsResponse.data)
$textEntry = @($models | Where-Object { $_.id -eq $textModelId })
$visionEntry = @($models | Where-Object { $_.id -eq $visionModelId })

if ($textEntry.Count -ne 1) {
    throw "Configured Text model ID was not found exactly once in GET /models: $textModelId"
}
if ($visionEntry.Count -ne 1) {
    throw "Configured Vision model ID was not found exactly once in GET /models: $visionModelId"
}

$modalities = @($visionEntry[0].architecture.input_modalities)
if ($modalities -notcontains "image") {
    throw "The configured Vision model does not advertise image input. Check the matching mmproj file and router discovery."
}

Write-Host "Router: $RouterUrl"
Write-Host "Text model: $textModelId"
Write-Host "Text status: $($textEntry[0].status.value)"
Write-Host "Vision model: $visionModelId"
Write-Host "Vision status: $($visionEntry[0].status.value)"
Write-Host "Vision modalities: $($modalities -join ', ')"

$profile = Invoke-RestMethod -Method Get -Uri "$BackendUrl/api/runtime/profile" -TimeoutSec 15
$previousProfile = [string]$profile.active_profile
if ($previousProfile -notin @("general", "asset")) {
    throw "Backend returned an unknown active profile: '$previousProfile'."
}

$shouldSwitch = $RunSwitchTest.IsPresent -or -not [string]::IsNullOrWhiteSpace($ImagePath)
if (-not $shouldSwitch) {
    Write-Host "Preflight passed. No model was loaded, unloaded, or switched."
    Write-Host "Use -RunSwitchTest to verify profile switching, or -ImagePath to run a real Vision inference."
    return
}

try {
    Write-Host "Switching Backend Runtime Manager to Asset profile..."
    $switchResult = Invoke-ProfileSwitch "asset"
    if ($switchResult.active_profile -ne "asset" -or $switchResult.status -ne "ready") {
        throw "Asset profile did not become ready. Response: $($switchResult | ConvertTo-Json -Depth 8 -Compress)"
    }

    if (-not [string]::IsNullOrWhiteSpace($ImagePath)) {
        $resolvedImage = (Resolve-Path -LiteralPath $ImagePath -ErrorAction Stop).Path
        $image = Get-Item -LiteralPath $resolvedImage
        if ($image.Length -le 0 -or $image.Length -gt 8MB) {
            throw "Image must be between 1 byte and 8 MiB."
        }

        $mimeType = switch ($image.Extension.ToLowerInvariant()) {
            ".png"  { "image/png" }
            ".jpg"  { "image/jpeg" }
            ".jpeg" { "image/jpeg" }
            ".webp" { "image/webp" }
            default { throw "Only PNG, JPEG, and WebP images are supported." }
        }

        $base64 = [Convert]::ToBase64String([IO.File]::ReadAllBytes($resolvedImage))
        $requestBody = @{
            image_base64 = $base64
            mime_type = $mimeType
            asset_name = $image.Name
            prompt = "Inspect the render for silhouette, proportions, visible geometry defects, material appearance, texture artifacts, and presentation. Return the requested structured JSON."
        } | ConvertTo-Json -Depth 5 -Compress

        Write-Host "Sending $($image.Name) to the local CRAI Vision API..."
        $analysis = Invoke-RestMethod -Method Post -Uri "$BackendUrl/api/asset/vision/analyze" -ContentType "application/json" -Body $requestBody -TimeoutSec 240
        if ($analysis.status -ne "completed" -or [string]::IsNullOrWhiteSpace([string]$analysis.model_id)) {
            throw "Vision API returned an incomplete response: $($analysis | ConvertTo-Json -Depth 8 -Compress)"
        }

        Write-Host "Vision inference completed."
        Write-Host "Model: $($analysis.model_id)"
        Write-Host "Analysis:"
        if ($analysis.analysis -is [string]) {
            Write-Output $analysis.analysis
        } else {
            $analysis.analysis | ConvertTo-Json -Depth 12
        }
    } else {
        Write-Host "Asset profile load and readiness check passed."
    }
}
finally {
    Write-Host "Restoring previous runtime profile: $previousProfile"
    try {
        $restoreResult = Invoke-ProfileSwitch $previousProfile
        if ($restoreResult.active_profile -ne $previousProfile -or $restoreResult.status -ne "ready") {
            Write-Warning "Runtime profile restoration was not confirmed. Inspect GET $BackendUrl/api/runtime/profile."
        } else {
            Write-Host "Previous runtime profile restored: $previousProfile"
        }
    } catch {
        Write-Warning "Could not restore the previous runtime profile: $($_.Exception.Message)"
        Write-Warning "Inspect GET $BackendUrl/api/runtime/profile before continuing to use CRAI."
    }
}
