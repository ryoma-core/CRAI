param(
 [Parameter(Mandatory=$true)][string[]]$BaseUrls,
 [ValidateSet("sync","rebuild")][string]$Operation="sync",
 [ValidateRange(60,7200)][int]$TimeoutSeconds=3600,
 [switch]$ConfirmSharedKnowledgeRoot,
 [string]$OutputPath=".\generation-build-stress.json"
)
$ErrorActionPreference="Stop"
if(-not $ConfirmSharedKnowledgeRoot){throw "This test mutates Knowledge. Pass -ConfirmSharedKnowledgeRoot only after confirming all backends share the same intended Knowledge root."}
if($BaseUrls.Count -lt 2){throw "Provide at least two independent backend BaseUrls to test cross-process contention."}
$BaseUrls=@($BaseUrls|ForEach-Object{$_.TrimEnd("/")})
$endpoint=if($Operation -eq "rebuild"){"/api/knowledge/rebuild"}else{"/api/knowledge/sync"}
$jobs=@()
for($i=0;$i -lt $BaseUrls.Count;$i++){
 $url=$BaseUrls[$i]
 $jobs+=Start-Job -ArgumentList $i,$url,$endpoint,$TimeoutSeconds -ScriptBlock {
  param($Index,$BaseUrl,$Path,$Timeout)
  $watch=[System.Diagnostics.Stopwatch]::StartNew()
  try{$response=Invoke-RestMethod -Method Post -Uri "$BaseUrl$Path" -TimeoutSec $Timeout;$watch.Stop();[pscustomobject]@{backend_index=$Index;base_url=$BaseUrl;success=[bool]$response.success;generation_id=$response.stats.generation_id;elapsed_seconds=$watch.Elapsed.TotalSeconds;error=$null}}
  catch{$watch.Stop();[pscustomobject]@{backend_index=$Index;base_url=$BaseUrl;success=$false;generation_id=$null;elapsed_seconds=$watch.Elapsed.TotalSeconds;error=$_.Exception.Message}}
 }
}
$results=@($jobs|Wait-Job -Timeout ($TimeoutSeconds+30)|Receive-Job)
$jobs|Where-Object{$_.State -eq "Running"}|Stop-Job
$jobs|Remove-Job -Force
$successful=@($results|Where-Object{$_.success})
$unique=@($successful|Select-Object -ExpandProperty generation_id -Unique)
$statuses=@()
foreach($url in $BaseUrls){try{$status=Invoke-RestMethod -Method Get -Uri "$url/api/knowledge/pipeline/status" -TimeoutSec 30;$statuses+=@{base_url=$url;valid=$status.valid;active_generation=$status.active_generation}}catch{$statuses+=@{base_url=$url;valid=$false;error=$_.Exception.Message}}}
$activeIds=@($statuses|Where-Object{$_.active_generation}|Select-Object -ExpandProperty active_generation -Unique)
$pointerDivergence=$activeIds.Count -gt 1
$report=[ordered]@{
 created_at=(Get-Date).ToUniversalTime().ToString("o")
 operation=$Operation
 backend_count=$BaseUrls.Count
 successful_builds=$successful.Count
 failed_builds=$results.Count-$successful.Count
 unique_generation_ids=$unique
 unique_active_generation_ids=$activeIds
 active_pointer_divergence=$pointerDivergence
 results=$results
 post_build_status=$statuses
 interpretation="Candidate Generation IDs may differ; after serialized activation, all processes sharing one Knowledge root must observe the same active pointer."
}
$parent=Split-Path -Parent ([System.IO.Path]::GetFullPath($OutputPath))
if(-not(Test-Path -LiteralPath $parent)){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
$report|ConvertTo-Json -Depth 30|Set-Content -LiteralPath $OutputPath -Encoding utf8
$report|ConvertTo-Json -Depth 10
if($successful.Count -ne $BaseUrls.Count -or @($statuses|Where-Object{-not $_.valid}).Count -gt 0 -or $pointerDivergence){exit 2}
