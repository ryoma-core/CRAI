param(
 [string]$BaseUrl="http://127.0.0.1:8080",
 [ValidateRange(2,20)][int]$Repeats=5,
 [ValidateRange(60,7200)][int]$TimeoutSeconds=3600,
 [int]$BackendProcessId=0,
 [string]$OutputPath=".\knowledge-sync-repeat-benchmark.json"
)
$ErrorActionPreference="Stop"
$BaseUrl=$BaseUrl.TrimEnd("/")
function Get-ProcessMemorySample {
 param([int]$ProcessId)
 if($ProcessId -le 0){return $null}
 try{$p=Get-Process -Id $ProcessId -ErrorAction Stop;return [ordered]@{working_set_bytes=[int64]$p.WorkingSet64;private_bytes=[int64]$p.PrivateMemorySize64;virtual_bytes=[int64]$p.VirtualMemorySize64}}
 catch{return [ordered]@{error="Process $ProcessId is unavailable"}}
}
function Invoke-KnowledgeSync {
 param([int]$Iteration)
 $before=Get-ProcessMemorySample -ProcessId $BackendProcessId
 $watch=[System.Diagnostics.Stopwatch]::StartNew()
 $response=Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/knowledge/sync" -TimeoutSec $TimeoutSeconds
 $watch.Stop()
 if(-not $response.success -or -not $response.stats){throw "Knowledge Sync failed or returned no stats at iteration $Iteration"}
 $after=Get-ProcessMemorySample -ProcessId $BackendProcessId
 $stats=$response.stats
 $embeddings=$response.embeddings
 [pscustomobject]@{
  iteration=$Iteration
  elapsed_ms=[Math]::Round($watch.Elapsed.TotalMilliseconds,2)
  generation_id=$stats.generation_id
  reused_active_generation=[bool]$stats.reused_active_generation
  extraction_reused=[bool]$stats.extraction_reused
  aggregate_written=[bool]$stats.aggregate_written
  scanned=[int64]$stats.scanned
  added=[int64]$stats.added
  modified=[int64]$stats.modified
  unchanged=[int64]$stats.unchanged
  deleted=[int64]$stats.deleted
  resumed_documents=[int64]$stats.resumed_documents
  source_bytes=[int64]$stats.source_bytes
  source_hash_bytes_read=[int64]$stats.source_hash_bytes_read
  hash_cache_hits=[int64]$stats.hash_cache_hits
  hash_cache_misses=[int64]$stats.hash_cache_misses
  inventory_elapsed_ms=[int64]$stats.inventory_elapsed_ms
  extraction_elapsed_ms=[int64]$stats.extraction_elapsed_ms
  validation_elapsed_ms=[int64]$stats.validation_elapsed_ms
  aggregate_elapsed_ms=[int64]$stats.aggregate_elapsed_ms
  artifact_bytes=[int64]$stats.artifact_bytes
  embedding_total_chunks=[int64]$embeddings.total_chunks
  embedding_reused=[int64]$embeddings.reused_embeddings
  embedding_generated=[int64]$embeddings.generated_embeddings
  memory_before=$before
  memory_after=$after
 }
}
$initialStatus=Invoke-RestMethod -Method Get -Uri "$BaseUrl/api/knowledge/pipeline/status" -TimeoutSec 30
if(-not $initialStatus.valid -or -not $initialStatus.active_generation){throw "An active, valid Generation is required. Run the initial Sync first."}
$runs=@()
for($i=1;$i -le $Repeats;$i++){$runs+=Invoke-KnowledgeSync -Iteration $i}
$generationIds=@($runs|Select-Object -ExpandProperty generation_id -Unique)
if($generationIds.Count -ne 1){throw "Generation ID changed across no-op runs. Results are not a stable repeated-sync baseline."}
$badRuns=@($runs|Where-Object{ -not $_.reused_active_generation -or -not $_.extraction_reused -or $_.aggregate_written -or $_.added -ne 0 -or $_.modified -ne 0 -or $_.deleted -ne 0 -or $_.embedding_generated -ne 0})
$summary=[ordered]@{
 created_at=(Get-Date).ToUniversalTime().ToString("o")
 base_url=$BaseUrl
 backend_process_id=if($BackendProcessId -gt 0){$BackendProcessId}else{$null}
 initial_generation=$initialStatus.active_generation
 repeats=$Repeats
 generation_stable=($generationIds.Count -eq 1)
 no_op_contract_passed=($badRuns.Count -eq 0)
 no_op_contract_violations=$badRuns.Count
 elapsed_ms_p50=(@($runs|Sort-Object elapsed_ms)[[Math]::Floor(($runs.Count-1)*0.50)]).elapsed_ms
 elapsed_ms_p95=(@($runs|Sort-Object elapsed_ms)[[Math]::Floor(($runs.Count-1)*0.95)]).elapsed_ms
 source_hash_bytes_read_total=($runs|Measure-Object source_hash_bytes_read -Sum).Sum
 hash_cache_hits_total=($runs|Measure-Object hash_cache_hits -Sum).Sum
 hash_cache_misses_total=($runs|Measure-Object hash_cache_misses -Sum).Sum
 embedding_generated_total=($runs|Measure-Object embedding_generated -Sum).Sum
 runs=$runs
 interpretation="Repeated Sync should reuse the active Generation, avoid Extraction and Aggregate writes, and generate zero new embeddings. Memory samples are process snapshots, not peak-memory measurements."
}
$parent=Split-Path -Parent ([System.IO.Path]::GetFullPath($OutputPath))
if(-not(Test-Path -LiteralPath $parent)){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
$summary|ConvertTo-Json -Depth 30|Set-Content -LiteralPath $OutputPath -Encoding utf8
$summary|ConvertTo-Json -Depth 10
if(-not $summary.no_op_contract_passed){exit 2}
