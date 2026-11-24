param(
 [string[]]$BaseUrls=@("http://127.0.0.1:8080"),
 [Parameter(Mandatory=$true)][string]$QueriesFile,
 [ValidateRange(1,64)][int]$Workers=8,
 [ValidateRange(1,10000)][int]$RequestsPerWorker=100,
 [ValidateRange(1,20)][int]$TopK=5,
 [string]$OutputPath=".\knowledge-query-stress.json"
)
$ErrorActionPreference="Stop"
$queries=@(Get-Content -LiteralPath $QueriesFile|Where-Object{-not [string]::IsNullOrWhiteSpace($_)})
if($queries.Count -eq 0){throw "QueriesFile must contain at least one query per line."}
if($BaseUrls.Count -eq 0){throw "At least one backend BaseUrl is required."}
$BaseUrls=@($BaseUrls|ForEach-Object{$_.TrimEnd("/")})
$jobs=@()
for($worker=0;$worker -lt $Workers;$worker++){
 $url=$BaseUrls[$worker%$BaseUrls.Count]
 $jobs+=Start-Job -ArgumentList $worker,$url,(,$queries),$RequestsPerWorker,$TopK -ScriptBlock {
  param($WorkerId,$BaseUrl,$QueryList,$Count,$K)
  $latencies=[System.Collections.Generic.List[double]]::new()
  $errors=[System.Collections.Generic.List[string]]::new()
  $empty=0
  for($i=0;$i -lt $Count;$i++){
   $query=$QueryList[($WorkerId+$i)%$QueryList.Count]
   $body=@{query=$query;top_k=$K}|ConvertTo-Json
   $watch=[System.Diagnostics.Stopwatch]::StartNew()
   try{$response=Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/knowledge/search" -ContentType "application/json" -Body $body -TimeoutSec 120;$watch.Stop();$latencies.Add($watch.Elapsed.TotalMilliseconds);if(@($response.results).Count -eq 0){$empty++}}
   catch{$watch.Stop();$errors.Add($_.Exception.Message)}
  }
  [pscustomobject]@{worker_id=$WorkerId;base_url=$BaseUrl;requested=$Count;completed=$latencies.Count;failed=$errors.Count;empty_results=$empty;latency_ms=@($latencies);errors=@($errors|Select-Object -First 10)}
 }
}
$results=@($jobs|Wait-Job|Receive-Job)
$jobs|Remove-Job -Force
$latencies=@($results|ForEach-Object{$_.latency_ms}|Sort-Object)
$failed=($results|Measure-Object -Property failed -Sum).Sum
$completed=($results|Measure-Object -Property completed -Sum).Sum
function Get-Percentile([double[]]$Values,[int]$Percentile){if($Values.Count -eq 0){return $null};$rank=[Math]::Max(1,[Math]::Ceiling($Percentile/100.0*$Values.Count));return $Values[$rank-1]}
$report=[ordered]@{
 created_at=(Get-Date).ToUniversalTime().ToString("o")
 workers=$Workers
 requests_per_worker=$RequestsPerWorker
 requested=$Workers*$RequestsPerWorker
 completed=$completed
 failed=$failed
 empty_results=($results|Measure-Object -Property empty_results -Sum).Sum
 latency_ms=@{p50=(Get-Percentile $latencies 50);p95=(Get-Percentile $latencies 95);p99=(Get-Percentile $latencies 99);max=if($latencies.Count){$latencies[-1]}else{$null}}
 backends=$BaseUrls
 worker_results=$results
}
$parent=Split-Path -Parent ([System.IO.Path]::GetFullPath($OutputPath))
if(-not(Test-Path -LiteralPath $parent)){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
$report|ConvertTo-Json -Depth 20|Set-Content -LiteralPath $OutputPath -Encoding utf8
Write-Host "Completed: $completed / $($Workers*$RequestsPerWorker); failed: $failed"
Write-Host "Latency ms: p50=$($report.latency_ms.p50), p95=$($report.latency_ms.p95), p99=$($report.latency_ms.p99)"
Write-Host "Report: $OutputPath"
if($failed -gt 0){exit 2}
