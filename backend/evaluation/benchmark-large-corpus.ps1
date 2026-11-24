param(
 [string]$BaseUrl="http://127.0.0.1:8080",
 [Parameter(Mandatory=$true)][string]$DatasetFile,
 [ValidateRange(1,100)][int]$TopK=10,
 [ValidateRange(1,20)][int]$Repeats=5,
 [string[]]$Modes=@("bm25","hybrid"),
 [string]$OutputPath=".\large-corpus-benchmark.json"
)
$ErrorActionPreference="Stop"
$BaseUrl=$BaseUrl.TrimEnd("/")
$dataset=Get-Content -LiteralPath $DatasetFile -Raw|ConvertFrom-Json
if(@($dataset.cases).Count -lt 20){throw "Large-corpus benchmark requires at least 20 human-labeled cases; current count is $(@($dataset.cases).Count)."}
foreach($case in $dataset.cases){if(-not $case.id -or -not $case.question -or @($case.expected_sources).Count -eq 0){throw "Dataset contains an unlabeled or incomplete case."}}
$runs=@()
$generation=$null
$fingerprint=$null
for($repeat=1;$repeat -le $Repeats;$repeat++){
 foreach($mode in $Modes){
  $body=@{dataset=$dataset;top_k=$TopK;retrieval_mode=$mode}|ConvertTo-Json -Depth 30
  $watch=[System.Diagnostics.Stopwatch]::StartNew()
  $response=Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/evaluation/run" -ContentType "application/json" -Body $body -TimeoutSec 7200
  $watch.Stop()
  if(-not $response.success -or -not $response.report){throw "Evaluation failed: repeat=$repeat mode=$mode"}
  $report=$response.report
  if($null -eq $generation){$generation=$report.generation_id;$fingerprint=$report.dataset_fingerprint}
  if($report.generation_id -ne $generation -or $report.dataset_fingerprint -ne $fingerprint){throw "Generation or dataset fingerprint changed during benchmark. Discard all results."}
  $runs+=@([pscustomobject]@{
   repeat=$repeat
   mode=$mode
   elapsed_ms=$watch.Elapsed.TotalMilliseconds
   recall_at_k=$report.metrics.recall_at_k
   precision_at_k=$report.metrics.precision_at_k
   mrr=$report.metrics.mean_reciprocal_rank
   ndcg_at_k=$report.metrics.ndcg_at_k
   report_path=$response.report_path
  })
 }
}
function Get-Percentile([double[]]$Values,[int]$Percentile){$sorted=@($Values|Sort-Object);if($sorted.Count -eq 0){return $null};$rank=[Math]::Max(1,[Math]::Ceiling($Percentile/100.0*$sorted.Count));return $sorted[$rank-1]}
$summary=[ordered]@{
 created_at=(Get-Date).ToUniversalTime().ToString("o")
 dataset_version=$dataset.version
 dataset_cases=@($dataset.cases).Count
 top_k=$TopK
 repeats=$Repeats
 generation_id=$generation
 dataset_fingerprint=$fingerprint
 modes=@{}
 runs=$runs
}
foreach($mode in $Modes){
 $selected=@($runs|Where-Object{$_.mode -eq $mode})
 $elapsed=@($selected|ForEach-Object{$_.elapsed_ms})
 $summary.modes[$mode]=@{
  elapsed_ms_p50=(Get-Percentile $elapsed 50)
  elapsed_ms_p95=(Get-Percentile $elapsed 95)
  recall_at_k=($selected|Measure-Object recall_at_k -Average).Average
  precision_at_k=($selected|Measure-Object precision_at_k -Average).Average
  mrr=($selected|Measure-Object mrr -Average).Average
  ndcg_at_k=($selected|Measure-Object ndcg_at_k -Average).Average
 }
}
$parent=Split-Path -Parent ([System.IO.Path]::GetFullPath($OutputPath))
if(-not(Test-Path -LiteralPath $parent)){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
$summary|ConvertTo-Json -Depth 30|Set-Content -LiteralPath $OutputPath -Encoding utf8
foreach($mode in $Modes){$m=$summary.modes[$mode];Write-Host ("{0,-12} elapsed p50={1:N0}ms p95={2:N0}ms Recall@K={3:P2} MRR={4:F4} nDCG@K={5:F4}" -f $mode,$m.elapsed_ms_p50,$m.elapsed_ms_p95,$m.recall_at_k,$m.mrr,$m.ndcg_at_k)}
Write-Host "Report: $OutputPath"
