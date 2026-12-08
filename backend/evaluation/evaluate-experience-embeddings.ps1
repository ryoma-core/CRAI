[CmdletBinding()]
param(
    [string]$EmbeddingUrl = $(if ($env:CRAI_EMBEDDING_URL) { $env:CRAI_EMBEDDING_URL } else { 'http://127.0.0.1:8081' }),
    [string]$Model = $(if ($env:CRAI_EMBEDDING_MODEL) { $env:CRAI_EMBEDDING_MODEL } else { 'Qwen3-Embedding-0.6B' }),
    [string]$DatasetPath = (Join-Path $PSScriptRoot 'experience-embedding-golden-v1.json'),
    [double]$Threshold = $(if ($env:CRAI_EXPERIENCE_CLUSTER_COSINE_THRESHOLD) { [double]$env:CRAI_EXPERIENCE_CLUSTER_COSINE_THRESHOLD } else { 0.82 }),
    [string]$OutputPath = (Join-Path $PSScriptRoot 'experience-embedding-evaluation-result.json')
)
$ErrorActionPreference = 'Stop'
if ($Threshold -lt 0.50 -or $Threshold -gt 0.99) { throw 'Threshold must be between 0.50 and 0.99.' }
$data = Get-Content -LiteralPath $DatasetPath -Raw -Encoding UTF8 | ConvertFrom-Json
$texts = @()
foreach ($pair in $data.pairs) { $texts += [string]$pair.left; $texts += [string]$pair.right }
$payload = @{ model=$Model; input=$texts }
$response = Invoke-RestMethod -Method Post -Uri ($EmbeddingUrl.TrimEnd('/') + '/v1/embeddings') -ContentType 'application/json' -TimeoutSec 180 -Body ($payload | ConvertTo-Json -Depth 8)
$vectors = @($response.data | Sort-Object index | ForEach-Object { ,@($_.embedding | ForEach-Object { [double]$_ }) })
if ($vectors.Count -ne $texts.Count) { throw "Expected $($texts.Count) vectors, received $($vectors.Count)." }
function Get-Cosine([double[]]$Left, [double[]]$Right) {
    if ($Left.Count -eq 0 -or $Left.Count -ne $Right.Count) { throw 'Embedding dimensions are empty or inconsistent.' }
    $dot=0.0; $leftNorm=0.0; $rightNorm=0.0
    for ($i=0; $i -lt $Left.Count; $i++) {
        $dot += $Left[$i] * $Right[$i]
        $leftNorm += $Left[$i] * $Left[$i]
        $rightNorm += $Right[$i] * $Right[$i]
    }
    if ($leftNorm -le 0 -or $rightNorm -le 0) { throw 'Embedding contains a zero-norm vector.' }
    return $dot / ([math]::Sqrt($leftNorm) * [math]::Sqrt($rightNorm))
}
$rows = for ($i=0; $i -lt $data.pairs.Count; $i++) {
    $pair=$data.pairs[$i]
    $score=Get-Cosine -Left $vectors[$i*2] -Right $vectors[$i*2+1]
    $predicted=($score -ge $Threshold)
    [pscustomobject]@{ id=$pair.id; category=$pair.category; expected_same_cluster=[bool]$pair.same_cluster; predicted_same_cluster=$predicted; cosine=[math]::Round($score,6); correct=($predicted -eq [bool]$pair.same_cluster) }
}
$tp=@($rows | Where-Object { $_.expected_same_cluster -and $_.predicted_same_cluster }).Count
$fp=@($rows | Where-Object { -not $_.expected_same_cluster -and $_.predicted_same_cluster }).Count
$fn=@($rows | Where-Object { $_.expected_same_cluster -and -not $_.predicted_same_cluster }).Count
$tn=@($rows | Where-Object { -not $_.expected_same_cluster -and -not $_.predicted_same_cluster }).Count
$precision=if (($tp+$fp) -gt 0) { $tp/($tp+$fp) } else { 0.0 }
$recall=if (($tp+$fn) -gt 0) { $tp/($tp+$fn) } else { 0.0 }
$f1=if (($precision+$recall) -gt 0) { 2*$precision*$recall/($precision+$recall) } else { 0.0 }
$result=[ordered]@{
 schema_version='crai-experience-embedding-evaluation-v1'
 embedding_url=$EmbeddingUrl
 model=$Model
 threshold=$Threshold
 pair_count=$rows.Count
 accuracy=[math]::Round((@($rows | Where-Object correct).Count / $rows.Count),4)
 precision=[math]::Round($precision,4)
 recall=[math]::Round($recall,4)
 f1=[math]::Round($f1,4)
 confusion_matrix=@{ true_positive=$tp; false_positive=$fp; false_negative=$fn; true_negative=$tn }
 results=$rows
}
$result | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $OutputPath -Encoding UTF8
$result | ConvertTo-Json -Depth 10
Write-Host "Saved evaluation result: $OutputPath" -ForegroundColor Green
