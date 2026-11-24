param(
 [string]$BaseUrl="http://127.0.0.1:8080",
 [Parameter(Mandatory=$true)][string]$DatasetFile,
 [ValidateRange(1,100)][int]$TopK=5,
 [string[]]$Modes=@("bm25","vector_only","hybrid","planned_hybrid"),
 [string]$OutputDirectory=".\retrieval-golden-runs"
)
$ErrorActionPreference="Stop"
$BaseUrl=$BaseUrl.TrimEnd("/")
if(-not(Test-Path -LiteralPath $DatasetFile -PathType Leaf)){throw "Dataset file not found: $DatasetFile"}
$dataset=Get-Content -LiteralPath $DatasetFile -Raw | ConvertFrom-Json
if(-not $dataset.version -or @($dataset.cases).Count -eq 0){throw "Dataset must contain version and labeled cases."}
foreach($case in $dataset.cases){if(-not $case.id -or -not $case.question -or @($case.expected_sources).Count -eq 0){throw "Each case needs id, question, expected_sources."}}
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
$stamp=Get-Date -Format "yyyyMMdd-HHmmss"
$runs=[ordered]@{}
foreach($mode in $Modes){
 Write-Host "Running $mode"
 $body=@{dataset=$dataset;top_k=$TopK;retrieval_mode=$mode}|ConvertTo-Json -Depth 30
 $response=Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/evaluation/run" -ContentType "application/json" -Body $body -TimeoutSec 3600
 if(-not $response.success -or -not $response.report){throw "Incomplete evaluation response for $mode"}
 $report=$response.report
 if($report.case_count -ne @($dataset.cases).Count){throw "Case count mismatch for $mode"}
 $runs[$mode]=@{report=$report;report_path=$response.report_path}
 $report | ConvertTo-Json -Depth 40 | Set-Content -LiteralPath (Join-Path $OutputDirectory "$stamp-$mode.json") -Encoding utf8
}
$baselineMode=$Modes[0]
$baseline=$runs[$baselineMode].report
foreach($mode in $Modes){
 $candidate=$runs[$mode].report
 if($candidate.dataset_fingerprint -ne $baseline.dataset_fingerprint){throw "Dataset fingerprint mismatch: $mode"}
 if($candidate.generation_id -ne $baseline.generation_id){throw "Generation changed between runs. Discard comparison and rerun."}
 if($candidate.top_k -ne $TopK){throw "top_k mismatch: $mode"}
}
$comparisons=[ordered]@{}
foreach($mode in ($Modes|Select-Object -Skip 1)){
 $baseFile=[System.IO.Path]::GetFileName([string]$runs[$baselineMode].report_path)
 $candidateFile=[System.IO.Path]::GetFileName([string]$runs[$mode].report_path)
 $body=@{baseline_file=$baseFile;candidate_file=$candidateFile}|ConvertTo-Json
 $comparisons[$mode]=Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/evaluation/compare" -ContentType "application/json" -Body $body -TimeoutSec 120
}
$summary=[ordered]@{
 created_at=(Get-Date).ToUniversalTime().ToString("o")
 dataset_file=(Resolve-Path -LiteralPath $DatasetFile).Path
 dataset_version=$dataset.version
 dataset_case_count=@($dataset.cases).Count
 top_k=$TopK
 generation_id=$baseline.generation_id
 dataset_fingerprint=$baseline.dataset_fingerprint
 baseline_mode=$baselineMode
 metrics=[ordered]@{}
 comparisons=$comparisons
}
foreach($mode in $Modes){
 $m=$runs[$mode].report.metrics
 $summary.metrics[$mode]=@{recall_at_k=$m.recall_at_k;precision_at_k=$m.precision_at_k;mean_reciprocal_rank=$m.mean_reciprocal_rank;ndcg_at_k=$m.ndcg_at_k;report_path=$runs[$mode].report_path}
}
$summaryPath=Join-Path $OutputDirectory "$stamp-summary.json"
$summary|ConvertTo-Json -Depth 50|Set-Content -LiteralPath $summaryPath -Encoding utf8
Write-Host "Generation: $($baseline.generation_id); Dataset: $($dataset.version) ($(@($dataset.cases).Count) cases)"
foreach($mode in $Modes){$m=$summary.metrics[$mode];Write-Host ("{0,-16} Recall@K={1:P2} Precision@K={2:P2} MRR={3:F4} nDCG@K={4:F4}" -f $mode,$m.recall_at_k,$m.precision_at_k,$m.mean_reciprocal_rank,$m.ndcg_at_k)}
Write-Host "Summary: $summaryPath"
