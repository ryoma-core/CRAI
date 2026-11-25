[CmdletBinding()]
param(
    [string]$BaseUrl = 'http://127.0.0.1:8080',
    [string]$Query = 'Rust memory layout and cache locality',
    [ValidateRange(1,20)][int]$TopK = 5,
    [switch]$AllowUnmatchedVectors
)

$ErrorActionPreference = 'Stop'
$BaseUrl = $BaseUrl.TrimEnd('/')
$Headers = @{ 'Content-Type' = 'application/json' }

Write-Host "Checking CRAI embedding and vector retrieval at $BaseUrl"

$EmbeddingStatus = Invoke-RestMethod -Method Get -Uri "$BaseUrl/api/embedding/status" -TimeoutSec 30
if (-not $EmbeddingStatus.provider_configured) {
    throw 'Embedding provider is not configured. Vector retrieval cannot be tested.'
}
if (-not $EmbeddingStatus.vector_index_ready) {
    throw ("ANN vector index is not usable. state={0}; provider={1}; retriever={2}; ANN={3}; error={4}" -f $EmbeddingStatus.vector_index_state, $EmbeddingStatus.provider_model, $EmbeddingStatus.retriever_model, $EmbeddingStatus.ann_model, $EmbeddingStatus.vector_index_error)
}
if ($EmbeddingStatus.vector_index_state -ne 'ready' -and -not $AllowUnmatchedVectors) {
    throw ("ANN index is degraded: state={0}; unmatched={1}. Use -AllowUnmatchedVectors only when the stale mapping is understood." -f $EmbeddingStatus.vector_index_state, $EmbeddingStatus.unmatched_embedding_records)
}
if ([int]$EmbeddingStatus.vector_documents -le 0) {
    throw 'ANN index reports zero vector documents.'
}

$EmbeddingProbe = Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/embedding/test" -ContentType 'application/json' -Body (@{
    text = 'CRAI vector retrieval connectivity and semantic similarity verification'
} | ConvertTo-Json) -TimeoutSec 120
if (-not $EmbeddingProbe.success -or [int]$EmbeddingProbe.dimensions -le 0) {
    throw 'Embedding provider probe returned an invalid result.'
}
if ($EmbeddingProbe.model -ne $EmbeddingStatus.provider_model -or
    $EmbeddingStatus.retriever_model -ne $EmbeddingStatus.provider_model -or
    $EmbeddingStatus.ann_model -ne $EmbeddingStatus.provider_model) {
    throw ("Embedding model mismatch: probe={0}; provider={1}; retriever={2}; ANN={3}" -f $EmbeddingProbe.model, $EmbeddingStatus.provider_model, $EmbeddingStatus.retriever_model, $EmbeddingStatus.ann_model)
}

$IndexStatus = Invoke-RestMethod -Method Get -Uri "$BaseUrl/api/knowledge/index/status" -TimeoutSec 30
if ($IndexStatus.status -ne 'ready') {
    throw ("Knowledge index is not ready: {0}" -f $IndexStatus.status)
}
if ([int]$IndexStatus.indexed_chunks -le 0) {
    throw 'Knowledge index contains no chunks.'
}
if ([string]::IsNullOrWhiteSpace([string]$IndexStatus.vector_index_state) -or -not ([string]$IndexStatus.vector_index_state).StartsWith('ready')) {
    throw ("Knowledge index status does not report a ready vector index: {0}" -f $IndexStatus.vector_index_state)
}

$VectorSearch = Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/knowledge/search/vector" -Headers $Headers -Body (@{
    query = $Query
    top_k = $TopK
} | ConvertTo-Json -Depth 5) -TimeoutSec 120
if ($VectorSearch.retrieval_mode -ne 'vector_only') {
    throw 'Vector-only endpoint did not identify its retrieval mode.'
}
if (@($VectorSearch.results).Count -eq 0) {
    throw "Vector-only HNSW search returned no results for query: $Query"
}

$Search = Invoke-RestMethod -Method Post -Uri "$BaseUrl/api/knowledge/search" -Headers $Headers -Body (@{
    query = $Query
    top_k = $TopK
} | ConvertTo-Json -Depth 5) -TimeoutSec 120
if ([int]$Search.indexed_chunks -le 0) {
    throw 'Production Knowledge Search reported no indexed chunks.'
}
if (@($Search.results).Count -eq 0) {
    throw "Production Knowledge Search returned no results for query: $Query"
}

[ordered]@{
    success = $true
    embedding_probe_model = $EmbeddingProbe.model
    embedding_dimensions = $EmbeddingProbe.dimensions
    embedding_probe_ms = $EmbeddingProbe.elapsed_ms
    vector_index_state = $EmbeddingStatus.vector_index_state
    embedding_model = $EmbeddingStatus.provider_model
    ann_model = $EmbeddingStatus.ann_model
    vector_documents = $EmbeddingStatus.vector_documents
    matched_embedding_records = $EmbeddingStatus.matched_embedding_records
    unmatched_embedding_records = $EmbeddingStatus.unmatched_embedding_records
    indexed_chunks = $Search.indexed_chunks
    vector_only_result_count = @($VectorSearch.results).Count
    vector_only_top_result = $VectorSearch.results[0].source_path
    hybrid_result_count = @($Search.results).Count
    query = $Query
    top_result = if (@($Search.results).Count -gt 0) { $Search.results[0].source_path } else { $null }
    verification_scope = 'embedding provider probe + production vector-only HNSW search + production hybrid search; not Recall@K benchmark'
} | ConvertTo-Json -Depth 6

Write-Host 'Vector retrieval connection smoke test passed.' -ForegroundColor Green
