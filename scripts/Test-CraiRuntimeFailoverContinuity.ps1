[CmdletBinding()]
param(
    [string]$BackendBaseUrl='http://127.0.0.1:1869',
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$QueriesFile,
    [ValidateRange(1,8)][int]$Concurrency=2,
    [ValidateRange(60,3600)][int]$DurationSeconds=300,
    [ValidateRange(1,10)][int]$PollIntervalSeconds=2,
    [string]$Model,
    [ValidateRange(1,256)][int]$MaxTokens=48,
    [string]$ControlToken = $env:CRAI_CONTROL_TOKEN,
    [string]$OutputPath='.\artifacts\runtime-failover-continuity.json'
)
$ErrorActionPreference='Stop'
if($PSVersionTable.PSVersion -lt [Version]'5.1'){throw 'PowerShell 5.1 or later is required.'}
if(-not(Test-Path -LiteralPath $QueriesFile -PathType Leaf)){throw "Queries file not found: $QueriesFile"}
$queries=@(Get-Content -LiteralPath $QueriesFile|ForEach-Object {$_.Trim()}|Where-Object {$_ -and -not $_.StartsWith('#')})
if($queries.Count -eq 0){throw 'Queries file must contain at least one non-empty prompt.'}
$base=$BackendBaseUrl.TrimEnd('/')
$headers=@{Accept='application/json';'Content-Type'='application/json'}
if($ControlToken){$headers['x-crai-control-token']=$ControlToken}
function Get-RuntimeState {
    $status=Invoke-RestMethod -Method Get -Uri ($base+'/api/runtime/status') -Headers $headers -TimeoutSec 10
    $profile=$status.runtime_profile
    if($null -eq $profile){throw 'Runtime status does not contain runtime_profile.'}
    [pscustomobject]@{
        sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        failover_configured=[bool]$profile.failover_configured
        failover_active=[bool]$profile.failover_active
        active_runtime_url=[string]$status.runtime_url
        primary_runtime_url=[string]$status.primary_runtime_url
        active_model_id=[string]$status.model.name
    }
}
function Get-Percentile([long[]]$Values,[double]$Percentile) {
    if($Values.Count -eq 0){return $null}
    $sorted=@($Values|Sort-Object)
    $index=[Math]::Ceiling($Percentile*$sorted.Count)-1
    return [long]$sorted[[Math]::Max(0,[Math]::Min($sorted.Count-1,$index))]
}
$initial=Get-RuntimeState
if(-not $initial.failover_configured){throw 'Failover is not configured. Set fallback runtime URL and model before this test.'}
if($initial.failover_active){throw 'Runtime already starts in failover. Restore primary before running this test.'}
$stopAt=[DateTime]::UtcNow.AddSeconds($DurationSeconds)
$worker={
    param($BaseUrl,$PromptList,$ModelName,$TokenLimit,$StopAtUtc,$WorkerId,$Headers)
    $index=0
    while([DateTime]::UtcNow -lt [DateTime]::Parse($StopAtUtc).ToUniversalTime()){
        $question=$PromptList[$index % $PromptList.Count]
        $index++
        $sha=[Security.Cryptography.SHA256]::Create()
        try{$queryHash=([BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($question)))).Replace('-','').ToLowerInvariant()}finally{$sha.Dispose()}
        $payload=@{messages=@(@{role='user';content=$question});stream=$false;temperature=0;seed=42;max_tokens=$TokenLimit}
        if($ModelName){$payload.model=$ModelName}
        $watch=[Diagnostics.Stopwatch]::StartNew()
        try{
            $response=Invoke-RestMethod -Method Post -Uri ($BaseUrl.TrimEnd('/')+'/api/chat') -Headers $Headers -Body ($payload|ConvertTo-Json -Depth 12) -TimeoutSec 150
            $watch.Stop()
            $answer=[string]$response.choices[0].message.content
            [pscustomobject]@{worker_id=$WorkerId;sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o');success=(-not [string]::IsNullOrWhiteSpace($answer));http_status=200;latency_ms=$watch.ElapsedMilliseconds;model=[string]$response.model;query_sha256=$queryHash;error=$null}
        }catch{
            $watch.Stop()
            $code=$null
            try{$code=[int]$_.Exception.Response.StatusCode}catch{}
            [pscustomobject]@{worker_id=$WorkerId;sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o');success=$false;http_status=$code;latency_ms=$watch.ElapsedMilliseconds;model=$null;query_sha256=$queryHash;error=$_.Exception.Message}
        }
    }
}
$jobs=@()
for($workerId=1;$workerId -le $Concurrency;$workerId++){
    $jobs+=Start-Job -ScriptBlock $worker -ArgumentList $base,(,$queries),$Model,$MaxTokens,$stopAt.ToString('o'),$workerId,$headers
}
Write-Host "Concurrent /api/chat requests started: concurrency=$Concurrency duration=$DurationSeconds seconds."
Write-Host 'FAILOVER WINDOW: stop or isolate the PRIMARY llama.cpp runtime only. Do not stop CRAI Backend.'
Write-Host 'After failover_active becomes true, restore the PRIMARY runtime and wait for recovery.'
$samples=[Collections.Generic.List[object]]::new()
$transitions=[Collections.Generic.List[object]]::new()
$last=$initial
$watch=[Diagnostics.Stopwatch]::StartNew()
while($watch.Elapsed.TotalSeconds -lt $DurationSeconds){
    try{
        $state=Get-RuntimeState
        $samples.Add($state)
        if($state.failover_active -ne $last.failover_active){
            $transitions.Add([pscustomobject]@{at_utc=$state.sampled_at_utc;from=$last.failover_active;to=$state.failover_active;active_runtime_url=$state.active_runtime_url;active_model_id=$state.active_model_id})
            Write-Host ("RUNTIME TRANSITION: failover_active {0} -> {1}; model={2}" -f $last.failover_active,$state.failover_active,$state.active_model_id)
        }
        $last=$state
    }catch{$samples.Add([pscustomobject]@{sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o');error=$_.Exception.Message})}
    Start-Sleep -Seconds $PollIntervalSeconds
}
$watch.Stop()
$jobs|Wait-Job -Timeout 240|Out-Null
foreach($job in $jobs){if($job.State -eq 'Running'){Stop-Job $job}}
$requests=@()
foreach($job in $jobs){$requests+=@(Receive-Job -Job $job -ErrorAction SilentlyContinue);Remove-Job -Job $job -Force}
$successes=@($requests|Where-Object success)
$failures=@($requests|Where-Object {-not $_.success})
$latencies=[long[]]@($successes|ForEach-Object {[long]$_.latency_ms})
$failoverObserved=@($samples|Where-Object {$_.failover_active -eq $true}).Count -gt 0
$activationTransitions=@($transitions|Where-Object {$_.from -eq $false -and $_.to -eq $true})
$recoveryTransitions=@($transitions|Where-Object {$_.from -eq $true -and $_.to -eq $false})
$expectedPrimaryUrl=if($initial.primary_runtime_url){$initial.primary_runtime_url}else{$initial.active_runtime_url}
$normalizeUrl={param($value) ([string]$value).Trim().TrimEnd('/').ToLowerInvariant()}
$primaryRecoveryTransition=$null
foreach($transition in $recoveryTransitions){
    if((& $normalizeUrl $transition.active_runtime_url) -eq (& $normalizeUrl $expectedPrimaryUrl)){
        $primaryRecoveryTransition=$transition
        break
    }
}
$activationObserved=$activationTransitions.Count -gt 0
$recoveryObserved=$null -ne $primaryRecoveryTransition
$successRate=if($requests.Count){[Math]::Round(100*$successes.Count/$requests.Count,2)}else{0}
$result=if($requests.Count -eq 0){'FAIL_NO_REQUESTS'}elseif(-not $failoverObserved -or -not $activationObserved -or -not $recoveryObserved){'FAIL_PRIMARY_TRANSITION_NOT_CONFIRMED'}elseif($successRate -lt 95){'FAIL_REQUEST_CONTINUITY'}else{'PASS'}
$report=[ordered]@{
    schema_version=1
    test='crai_runtime_failover_request_continuity'
    result=$result
    started_at_utc=$initial.sampled_at_utc
    finished_at_utc=(Get-Date).ToUniversalTime().ToString('o')
    backend_base_url=$base
    configured_concurrency=$Concurrency
    duration_seconds=$DurationSeconds
    requested_model=$Model
    initial_runtime_state=$initial
    failover_activation_observed=$failoverObserved
    activation_transition_observed=$activationObserved
    primary_recovery_observed=$recoveryObserved
    expected_primary_runtime_url=$expectedPrimaryUrl
    confirmed_primary_recovery_transition=$primaryRecoveryTransition
    transitions=$transitions.ToArray()
    runtime_state_samples=$samples.ToArray()
    request_count=$requests.Count
    successful_requests=$successes.Count
    failed_requests=$failures.Count
    success_rate_percent=$successRate
    latency_ms=@{p50=(Get-Percentile $latencies 0.50);p95=(Get-Percentile $latencies 0.95);p99=(Get-Percentile $latencies 0.99)}
    failed_request_samples=@($failures|Select-Object -First 100)
    limitations=@(
        'This test requires an operator to stop/restore the PRIMARY runtime; it never kills or reconfigures processes.',
        'Requests are sent through CRAI Backend /api/chat, not directly to llama.cpp, so RuntimeManager routing and failover are exercised.',
        'PASS requires an observed false-to-true failover transition, a later true-to-false transition back to the configured primary runtime URL, and at least 95 percent successful non-empty responses.',
        'An initial non-failover sample is not counted as primary recovery; the recovery transition itself must identify the configured primary URL.',
        'A 95 percent success threshold does not mean zero interruption; inspect failed request samples and latency distribution.'
    )
}
$full=[IO.Path]::GetFullPath($OutputPath);$parent=Split-Path -Parent $full;if($parent){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
$report|ConvertTo-Json -Depth 16|Set-Content -LiteralPath $full -Encoding UTF8
$report|ConvertTo-Json -Depth 16
if($result -ne 'PASS'){throw "Runtime failover continuity failed: $result. Report: $full"}
Write-Host "PASS: failover activation, primary recovery and request continuity verified. Report: $full"
