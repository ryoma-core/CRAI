[CmdletBinding()]
param(
    [string]$ManifestPath = (Join-Path $env:LOCALAPPDATA 'CRAI\agent-runtimes\runtimes.json'),
    [ValidateRange(5,120)][int]$RequestTimeoutSeconds = 45,
    [string]$OutputPath = '.\artifacts\independent-agent-runtimes.json'
)

$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }
$manifestFullPath = [IO.Path]::GetFullPath($ManifestPath)
if (-not (Test-Path -LiteralPath $manifestFullPath -PathType Leaf)) {
    throw "Independent runtime manifest not found: $manifestFullPath. Start the runtimes with Start-CraiIndependentAgentRuntimes.ps1 first."
}
$manifest = Get-Content -LiteralPath $manifestFullPath -Raw | ConvertFrom-Json -ErrorAction Stop
$reviewer = @($manifest.Runtimes) | Where-Object Role -eq 'Reviewer' | Select-Object -First 1
$tester = @($manifest.Runtimes) | Where-Object Role -eq 'Tester' | Select-Object -First 1
if (-not $reviewer -or -not $tester) { throw 'Runtime manifest must contain Reviewer and Tester entries.' }
if ($reviewer.Port -eq $tester.Port -or $reviewer.ProcessId -eq $tester.ProcessId -or $reviewer.Model -eq $tester.Model) {
    throw 'Reviewer and Tester must use distinct ports, processes, and model aliases.'
}
if (-not $env:CRAI_MODEL_SHA256 -or -not $env:CRAI_AGENT_REVIEWER_MODEL_SHA256 -or -not $env:CRAI_AGENT_TESTER_MODEL_SHA256) {
    throw 'Primary, Reviewer, and Tester SHA-256 environment variables must be present.'
}
if ($env:CRAI_AGENT_REVIEWER_MODEL_SHA256 -eq $env:CRAI_AGENT_TESTER_MODEL_SHA256 -or
    $env:CRAI_AGENT_REVIEWER_MODEL_SHA256 -eq $env:CRAI_MODEL_SHA256 -or
    $env:CRAI_AGENT_TESTER_MODEL_SHA256 -eq $env:CRAI_MODEL_SHA256) {
    throw 'Reviewer and Tester model hashes must both differ from each other and from the primary model.'
}
if ($env:CRAI_AGENT_REVIEWER_URL -ne $reviewer.Url -or $env:CRAI_AGENT_REVIEWER_MODEL -ne $reviewer.Model -or
    $env:CRAI_AGENT_TESTER_URL -ne $tester.Url -or $env:CRAI_AGENT_TESTER_MODEL -ne $tester.Model) {
    throw 'Current process environment does not match the independent runtime manifest. Restart CRAI Backend from the launcher session.'
}
if ($env:CRAI_AGENT_CITATION_REVIEWER_URL -ne $reviewer.Url -or $env:CRAI_AGENT_CITATION_REVIEWER_MODEL -ne $reviewer.Model -or
    $env:CRAI_AGENT_CITATION_REVIEWER_MODEL_SHA256 -ne $env:CRAI_AGENT_REVIEWER_MODEL_SHA256) {
    throw 'Citation Reviewer must resolve to the same verified independent Reviewer endpoint, alias, and weight fingerprint.'
}
if (-not $manifest.ModelSha256 -or
    $manifest.ModelSha256.Primary -ne $env:CRAI_MODEL_SHA256 -or
    $manifest.ModelSha256.Reviewer -ne $env:CRAI_AGENT_REVIEWER_MODEL_SHA256 -or
    $manifest.ModelSha256.Tester -ne $env:CRAI_AGENT_TESTER_MODEL_SHA256) {
    throw 'Runtime manifest fingerprints do not match the active process environment.'
}
foreach ($entry in @(
    [pscustomobject]@{ Role='Primary'; Path=[string]$manifest.PrimaryModel; Expected=[string]$manifest.ModelSha256.Primary },
    [pscustomobject]@{ Role='Reviewer'; Path=[string]$reviewer.ModelPath; Expected=[string]$manifest.ModelSha256.Reviewer },
    [pscustomobject]@{ Role='Tester'; Path=[string]$tester.ModelPath; Expected=[string]$manifest.ModelSha256.Tester }
)) {
    if (-not (Test-Path -LiteralPath $entry.Path -PathType Leaf)) { throw "$($entry.Role) model file is missing: $($entry.Path)" }
    $actual = (Get-FileHash -LiteralPath $entry.Path -Algorithm SHA256).Hash
    if (-not [string]::Equals($actual, $entry.Expected, [StringComparison]::OrdinalIgnoreCase)) {
        throw "$($entry.Role) model file SHA-256 no longer matches the runtime manifest. Restart the runtimes after reviewing the model files."
    }
}

$steps = [Collections.Generic.List[object]]::new()
$failure = $null
function Add-Step([string]$Name,[bool]$Passed,[string]$Detail) {
    $steps.Add([pscustomobject]@{ name=$Name; status=$(if($Passed){'PASS'}else{'FAIL'}); detail=$Detail })
    if (-not $Passed) { throw "$Name failed: $Detail" }
}
function Test-AgentEndpoint($Runtime,[string]$Role) {
    $uri = [Uri]::new([string]$Runtime.Url)
    if ($uri.Scheme -ne 'http' -or $uri.Host -notin @('127.0.0.1','localhost','::1','[::1]')) {
        Add-Step "$Role loopback binding" $false "Runtime URL must bind to loopback, got $($Runtime.Url)."
    }
    $process = Get-Process -Id ([int]$Runtime.ProcessId) -ErrorAction Stop
    $listeners = @(Get-NetTCPConnection -State Listen -LocalAddress $uri.Host -LocalPort ([int]$uri.Port) -ErrorAction SilentlyContinue)
    if (-not ($listeners | Where-Object { [int]$_.OwningProcess -eq [int]$Runtime.ProcessId })) {
        Add-Step "$Role process ownership" $false "Port $($uri.Port) is not owned by manifest PID $($Runtime.ProcessId)."
    }
    Add-Step "$Role process ownership" $true "Loopback port $($uri.Port) is owned by PID $($Runtime.ProcessId)."

    $health = Invoke-RestMethod -Method Get -Uri "$($Runtime.Url.TrimEnd('/'))/health" -TimeoutSec $RequestTimeoutSeconds
    if ($health.status -ne 'ok') { Add-Step "$Role health" $false 'Health endpoint did not return status=ok.' }
    $models = Invoke-RestMethod -Method Get -Uri "$($Runtime.Url.TrimEnd('/'))/v1/models" -TimeoutSec $RequestTimeoutSeconds
    $modelIds = @($models.data | ForEach-Object { [string]$_.id })
    if ($modelIds -notcontains [string]$Runtime.Model) {
        Add-Step "$Role model identity" $false "Expected alias '$($Runtime.Model)', received '$($modelIds -join ', ')'."
    }
    Add-Step "$Role model identity" $true "Endpoint reports independent alias '$($Runtime.Model)'."

    $payload = @{
        model = [string]$Runtime.Model
        messages = @(@{ role='user'; content='Reply with the single word READY.' })
        temperature = 0
        max_tokens = 16
        stream = $false
    } | ConvertTo-Json -Depth 8 -Compress
    $response = Invoke-RestMethod -Method Post -Uri "$($Runtime.Url.TrimEnd('/'))/v1/chat/completions" -ContentType 'application/json' -Body $payload -TimeoutSec $RequestTimeoutSeconds
    $content = [string]$response.choices[0].message.content
    if ([string]::IsNullOrWhiteSpace($content)) { Add-Step "$Role inference smoke" $false 'Chat completion returned an empty response.' }
    Add-Step "$Role inference smoke" $true "Independent endpoint generated a non-empty response ($($content.Length) characters)."
    return [pscustomobject]@{ role=$Role; alias=[string]$Runtime.Model; port=[int]$Runtime.Port; process_id=[int]$Runtime.ProcessId; response_characters=$content.Length }
}

try {
    $reviewerResult = Test-AgentEndpoint $reviewer 'Reviewer'
    $testerResult = Test-AgentEndpoint $tester 'Tester'
    Add-Step 'independent runtime separation' ($reviewerResult.process_id -ne $testerResult.process_id -and $reviewerResult.port -ne $testerResult.port -and $reviewerResult.alias -ne $testerResult.alias) 'Reviewer and Tester have distinct process, port, and model identities.'
} catch {
    $failure = $_.Exception.Message
}

$status = if ($failure) { 'FAIL' } else { 'PASS' }
$report = [ordered]@{
    schema_version = 1
    test = 'crai_independent_agent_runtime_identity'
    started_at_utc = $manifest.StartedAt
    finished_at_utc = [DateTime]::UtcNow.ToString('o')
    reviewer = if ($reviewerResult) { $reviewerResult } else { $null }
    tester = if ($testerResult) { $testerResult } else { $null }
    primary_model_sha256_prefix = $env:CRAI_MODEL_SHA256.Substring(0,12)
    reviewer_model_sha256_prefix = $env:CRAI_AGENT_REVIEWER_MODEL_SHA256.Substring(0,12)
    tester_model_sha256_prefix = $env:CRAI_AGENT_TESTER_MODEL_SHA256.Substring(0,12)
    status = $status
    steps = @($steps)
    failure = $failure
    note = 'This verifies independent Reviewer/Tester runtime processes, model aliases, configured model hashes, loopback-only endpoints, and live inference. It does not by itself certify multi-agent arbitration quality.'
}
$destination = if ([IO.Path]::IsPathRooted($OutputPath)) { [IO.Path]::GetFullPath($OutputPath) } else { [IO.Path]::GetFullPath((Join-Path (Get-Location) $OutputPath)) }
$directory = Split-Path -Parent $destination
if ($directory -and -not (Test-Path -LiteralPath $directory)) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
$report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $destination -Encoding UTF8
Write-Host "Independent Agent runtimes: $status"
Write-Host "Report: $destination"
if ($status -ne 'PASS') {
    if ($failure) { Write-Error $failure }
    exit 2
}
