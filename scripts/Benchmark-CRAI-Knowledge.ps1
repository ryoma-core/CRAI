param(
 [string]$BaseUrl="http://127.0.0.1:8080",
 [Parameter(Mandatory=$true)][string]$DatasetFile,
 [ValidateRange(1,100)][int]$TopK=5,
 [ValidateRange(1,30)][int]$Iterations=5,
 [ValidateRange(0,5)][int]$WarmupRuns=1,
 [string[]]$RetrievalModes=@("bm25","hybrid","planned_hybrid"),
 [string]$LlmModel="unspecified",
 [string]$LlmQuantization="unspecified",
 [string]$OutputDirectory=".\artifacts\knowledge-benchmark"
)
Set-StrictMode -Version Latest
$ErrorActionPreference="Stop"
function Percentile([double[]]$Values,[double]$P) {
 if(!$Values -or $Values.Count -eq 0){return 0.0}
 $s=@($Values|Sort-Object); $i=[Math]::Max(0,[Math]::Min($s.Count-1,[Math]::Ceiling($P/100*$s.Count)-1))
 return [Math]::Round([double]$s[$i],3)
}
function Run-Eval([string]$Mode) {
 $body=@{dataset_file=$DatasetFile;top_k=$TopK;retrieval_mode=$Mode}|ConvertTo-Json -Compress
 $sw=[Diagnostics.Stopwatch]::StartNew()
 $r=Invoke-RestMethod -Method Post -Uri "$($BaseUrl.TrimEnd('/'))/api/evaluation/run" -ContentType "application/json" -Body $body -TimeoutSec 3600
 $sw.Stop()
 if(!$r.success -or !$r.report){throw "Evaluation failed for mode $Mode"}
 foreach($n in @("recall_at_k","precision_at_k","mean_reciprocal_rank","ndcg_at_k")){if($null -eq $r.report.metrics.$n){throw "Missing metric $n"}}
 [PSCustomObject]@{elapsed_ms=[Math]::Round($sw.Elapsed.TotalMilliseconds,3);cases_per_second=[Math]::Round($r.report.case_count/[Math]::Max(.001,$sw.Elapsed.TotalSeconds),3);report=$r.report;report_path=$r.report_path}
}
$base=$BaseUrl.TrimEnd('/')
$health=Invoke-RestMethod -Uri "$base/health" -TimeoutSec 15
if($health.status -ne "ok"){throw "CRAI backend is not healthy"}
$embedding=$null;$pipeline=$null;$runtime=$null
try{$embedding=Invoke-RestMethod -Uri "$base/api/embedding/status" -TimeoutSec 15}catch{}
try{$pipeline=Invoke-RestMethod -Uri "$base/api/knowledge/pipeline/status" -TimeoutSec 15}catch{}
try{$runtime=Invoke-RestMethod -Uri "$base/api/runtime/status" -TimeoutSec 15}catch{}
$hardware=[ordered]@{computer=$env:COMPUTERNAME;os=[Runtime.InteropServices.RuntimeInformation]::OSDescription;cpu=$env:PROCESSOR_IDENTIFIER;logical_processors=$env:NUMBER_OF_PROCESSORS;ram_gb=$null;gpu=$null}
try{$cs=Get-CimInstance Win32_ComputerSystem;$hardware.ram_gb=[Math]::Round($cs.TotalPhysicalMemory/1GB,2)}catch{}
try{$gpu=& nvidia-smi --query-gpu=name,memory.total,driver_version --format=csv,noheader 2>$null;if($LASTEXITCODE -eq 0){$hardware.gpu=@($gpu)}}catch{}
$summaries=[Collections.Generic.List[object]]::new();$runs=[Collections.Generic.List[object]]::new()
foreach($mode in $RetrievalModes){
 Write-Host "Running $mode warm-up=$WarmupRuns iterations=$Iterations"
 for($w=0;$w -lt $WarmupRuns;$w++){$null=Run-Eval $mode}
 $measured=[Collections.Generic.List[object]]::new()
 for($i=1;$i -le $Iterations;$i++){
  $x=Run-Eval $mode;$measured.Add($x)
  $runs.Add([PSCustomObject]@{mode=$mode;iteration=$i;elapsed_ms=$x.elapsed_ms;cases_per_second=$x.cases_per_second;report_path=$x.report_path;metrics=$x.report.metrics})
  Write-Host (" {0}/{1}: {2}ms Recall={3:N3} MRR={4:N3}" -f $i,$Iterations,$x.elapsed_ms,$x.report.metrics.recall_at_k,$x.report.metrics.mean_reciprocal_rank)
 }
 $lat=[double[]]@($measured|% elapsed_ms);$rate=[double[]]@($measured|% cases_per_second)
 $m=[ordered]@{}
 foreach($n in @("recall_at_k","precision_at_k","mean_reciprocal_rank","ndcg_at_k")){$v=[double[]]@($measured|%{[double]$_.report.metrics.$n});$m[$n]=[Math]::Round(($v|Measure-Object -Average).Average,6)}
 $first=$measured[0].report
 $summaries.Add([PSCustomObject]@{mode=$mode;dataset_version=$first.dataset_version;dataset_fingerprint=$first.dataset_fingerprint;generation_id=$first.generation_id;top_k=$TopK;case_count=$first.case_count;metrics_mean=$m;latency_ms=[ordered]@{mean=[Math]::Round(($lat|Measure-Object -Average).Average,3);median=(Percentile -Values $lat -P 50);p95=(Percentile -Values $lat -P 95);min=($lat|Measure-Object -Minimum).Minimum;max=($lat|Measure-Object -Maximum).Maximum};cases_per_second_mean=[Math]::Round(($rate|Measure-Object -Average).Average,3)})
}
$ref=$summaries[0]
foreach($s in $summaries){if($s.dataset_fingerprint -ne $ref.dataset_fingerprint -or $s.generation_id -ne $ref.generation_id -or $s.top_k -ne $ref.top_k){throw "Modes are not comparable: dataset fingerprint, generation, or top_k differs"}}
$stamp=Get-Date -Format "yyyyMMdd-HHmmss";$dir=Join-Path $OutputDirectory $stamp;New-Item -ItemType Directory -Path $dir -Force|Out-Null
$result=[ordered]@{schema_version="1.0";created_at=(Get-Date).ToString("o");endpoint=$base;dataset_file=$DatasetFile;top_k=$TopK;warmups=$WarmupRuns;iterations=$Iterations;model=@{llm=$LlmModel;quantization=$LlmQuantization;runtime=$runtime};hardware=$hardware;embedding=$embedding;pipeline=$pipeline;summaries=@($summaries);runs=@($runs)}
$json=Join-Path $dir "benchmark.json";$md=Join-Path $dir "benchmark.md"
$result|ConvertTo-Json -Depth 30|Set-Content -LiteralPath $json -Encoding utf8
$lines=[Collections.Generic.List[string]]::new();$lines.Add("# CRAI Knowledge Retrieval Benchmark");$lines.Add("");$lines.Add("Dataset: $DatasetFile | Generation: $($ref.generation_id) | TopK: $TopK");$lines.Add("LLM metadata: $LlmModel ($LlmQuantization)");$lines.Add("");$lines.Add("| Mode | Recall@$TopK | Precision@$TopK | MRR | nDCG@$TopK | Mean ms | P95 ms | Cases/s |");$lines.Add("|---|---:|---:|---:|---:|---:|---:|---:|")
foreach($s in $summaries){$m=$s.metrics_mean;$lines.Add("| $($s.mode) | $($m.recall_at_k) | $($m.precision_at_k) | $($m.mean_reciprocal_rank) | $($m.ndcg_at_k) | $($s.latency_ms.mean) | $($s.latency_ms.p95) | $($s.cases_per_second_mean) |")}
$lines.Add("");$lines.Add("Latency is end-to-end /api/evaluation/run time, including retrieval, metric calculation and report persistence. Cases/s is not model tokens/s.");$lines.Add("This retrieval benchmark does not measure 35B generation TTFT, tokens/s, GPU utilization, or answer factuality.");$lines.Add("Each evaluation request persists a CRAI report.");$lines|Set-Content -LiteralPath $md -Encoding utf8
Write-Host "JSON: $((Resolve-Path $json).Path)";Write-Host "Markdown: $((Resolve-Path $md).Path)"
$summaries|Format-Table mode,cases_per_second_mean,@{N="Mean ms";E={$_.latency_ms.mean}},@{N="P95 ms";E={$_.latency_ms.p95}},@{N="Recall";E={$_.metrics_mean.recall_at_k}},@{N="MRR";E={$_.metrics_mean.mean_reciprocal_rank}} -AutoSize
