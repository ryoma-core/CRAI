param(
 [Parameter(Mandatory=$true)][string]$KnowledgeRoot,
 [string]$BaseUrl="http://127.0.0.1:8080",
 [Parameter(Mandatory=$true)][string]$Query,
 [string]$ExpectedGenerationId
)
$ErrorActionPreference="Stop"
$BaseUrl=$BaseUrl.TrimEnd("/")
$root=(Resolve-Path -LiteralPath $KnowledgeRoot).Path
$pointerPath=Join-Path $root "State\active-generation.txt"
$diskGeneration=if(Test-Path -LiteralPath $pointerPath){(Get-Content -LiteralPath $pointerPath -Raw).Trim()}else{$null}
if(-not $diskGeneration){throw "active-generation.txt is missing or empty."}
if($ExpectedGenerationId -and $diskGeneration -ne $ExpectedGenerationId){throw "Active Generation mismatch. Expected '$ExpectedGenerationId', found '$diskGeneration'."}
$status=Invoke-RestMethod -Method Get -Uri "$BaseUrl/api/knowledge/pipeline/status" -TimeoutSec 30
if(-not $status.valid -or $status.active_generation -ne $diskGeneration){throw "Pipeline status does not match durable active pointer."}
$body=@{query=$Query;top_k=3}|ConvertTo-Json
$search=Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/knowledge/search" -ContentType "application/json" -Body $body -TimeoutSec 120
$expected=[System.IO.Path]::GetFullPath((Join-Path $root "Generations\$diskGeneration\chunks.jsonl"))
$actual=[System.IO.Path]::GetFullPath([string]$search.chunks_file)
if(-not $search.chunks_file -or -not [string]::Equals($actual,$expected,[System.StringComparison]::OrdinalIgnoreCase)){throw "In-memory Retriever source path does not match durable active Generation."}
[pscustomobject]@{status="recovery_verified";active_generation=$diskGeneration;manifest_exists=$status.manifest_exists;chunks_exists=$status.chunks_exists;in_memory_retriever_matches_pointer=$true;query=$Query;result_count=@($search.results).Count;knowledge_root=$root}|Format-List
