[CmdletBinding()]
param(
    [string]$KnowledgeRoot,
    [string]$SourceRoot,
    [string]$BaseUrl = 'http://127.0.0.1:8080',
    [switch]$IncludeBevy,
    [string]$BevyVersion = 'v0.20.1',
    [switch]$Sync
)

$ErrorActionPreference = 'Stop'
$Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
if ($BevyVersion -notmatch '^v?\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?

if ([string]::IsNullOrWhiteSpace($KnowledgeRoot)) {
    if (-not [string]::IsNullOrWhiteSpace($env:CRAI_KNOWLEDGE_DIR)) {
        $KnowledgeRoot = $env:CRAI_KNOWLEDGE_DIR
    } else {
        $KnowledgeRoot = 'D:\RYOMA-AI\Knowledge'
    }
}
$KnowledgeRoot = [IO.Path]::GetFullPath($KnowledgeRoot)
if ([string]::IsNullOrWhiteSpace($SourceRoot)) {
    if (-not [string]::IsNullOrWhiteSpace($env:CRAI_KNOWLEDGE_SOURCE_DIR)) {
        $SourceRoot = $env:CRAI_KNOWLEDGE_SOURCE_DIR
    } else {
        $SourceRoot = Join-Path $KnowledgeRoot 'Sources'
    }
}
$SourceRoot = [IO.Path]::GetFullPath($SourceRoot)
$EngineeringRoot = Join-Path $SourceRoot 'Engineering'
New-Item -ItemType Directory -Force -Path $EngineeringRoot | Out-Null

function Normalize-GitRemote {
    param([Parameter(Mandatory)][string]$Value)
    $Normalized = $Value.Trim().ToLowerInvariant()
    $Normalized = $Normalized -replace '^git@github\.com:', 'https://github.com/'
    $Normalized = $Normalized -replace '^ssh://git@github\.com/', 'https://github.com/'
    $Normalized = $Normalized -replace '\.git$', ''
    return $Normalized.TrimEnd('/')
}

function Invoke-SparseRepository {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$Url,
        [Parameter(Mandatory)][string]$Destination,
        [Parameter(Mandatory)][string[]]$Paths
    )

    $GitDirectory = Join-Path $Destination '.git'
    $Action = 'preserved_existing'
    $WorkingTreeState = 'clean'
    if (-not (Test-Path -LiteralPath $GitDirectory)) {
        if (Test-Path -LiteralPath $Destination) {
            throw "Destination exists but is not a Git checkout; refusing to overwrite: $Destination"
        }
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Destination) | Out-Null
        Write-Host "Cloning $Name (shallow + blob-filtered sparse checkout)"
        git clone --depth 1 --filter=blob:none --sparse $Url $Destination | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Git clone failed for $Name" }
        git -C $Destination sparse-checkout set --cone -- $Paths | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Sparse checkout failed for $Name" }
        $Action = 'cloned'
    } else {
        $ExistingRemote = (git -C $Destination remote get-url origin).Trim()
        if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($ExistingRemote)) {
            throw "Existing checkout has no readable origin remote: $Destination"
        }
        if ((Normalize-GitRemote $ExistingRemote) -ne (Normalize-GitRemote $Url)) {
            throw "Existing checkout origin does not match expected upstream for $Name. Expected: $Url; actual: $ExistingRemote"
        }

        $TrackedChanges = @(git -C $Destination status --porcelain --untracked-files=normal)
        if ($LASTEXITCODE -ne 0) { throw "Unable to inspect existing checkout: $Destination" }
        if ($TrackedChanges.Count -eq 0) {
            git -C $Destination fetch --deepen=1000 origin HEAD | Out-Host
            if ($LASTEXITCODE -ne 0) { throw "Git fetch failed for $Name" }
            $Divergence = (git -C $Destination rev-list --left-right --count HEAD...FETCH_HEAD).Trim()
            if ($LASTEXITCODE -ne 0) { throw "Unable to compare local and upstream commits for $Name" }
            $Counts = @($Divergence -split '\s+' | Where-Object { $_ -ne '' })
            if ($Counts.Count -ne 2) { throw "Unexpected Git divergence result for $Name: $Divergence" }
            $Ahead = [int]$Counts[0]
            $Behind = [int]$Counts[1]
            if ($Ahead -gt 0) {
                throw "Local checkout for $Name contains $Ahead commit(s) not present upstream. It was preserved; review it before collecting."
            }
            if ($Behind -gt 0) {
                git -C $Destination merge --ff-only FETCH_HEAD | Out-Host
                if ($LASTEXITCODE -ne 0) {
                    throw "Could not fast-forward $Name safely. The local checkout was preserved; inspect its branch and history before retrying."
                }
                $Action = 'fast_forwarded'
            } else {
                $Action = 'already_current'
            }
        } else {
            $Action = 'preserved_local_changes'
            $WorkingTreeState = 'modified_or_untracked'
            Write-Warning "Tracked local changes detected; checkout was not updated: $Destination"
        }
    }

    $Commit = (git -C $Destination rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($Commit)) {
        throw "Unable to resolve collected commit for $Name"
    }
    Write-Host "$Name source state: $Action ($Commit)"
    return [ordered]@{
        name = $Name
        url = $Url
        local_path = $Destination
        commit = $Commit
        working_tree_state = $WorkingTreeState
        sparse_paths = @($Paths)
    }
}

$Repositories = @()
$Repositories += Invoke-SparseRepository -Name 'Rust-Performance-Book' -Url 'https://github.com/nnethercote/perf-book.git' -Destination (Join-Path $EngineeringRoot 'Rust-Performance-Book') -Paths @('.')
$Repositories += Invoke-SparseRepository -Name 'Rust-Reference' -Url 'https://github.com/rust-lang/reference.git' -Destination (Join-Path $EngineeringRoot 'Rust-Reference') -Paths @('src')
$Repositories += Invoke-SparseRepository -Name 'Rustonomicon' -Url 'https://github.com/rust-lang/nomicon.git' -Destination (Join-Path $EngineeringRoot 'Rustonomicon') -Paths @('src')
$Repositories += Invoke-SparseRepository -Name 'Criterion' -Url 'https://github.com/criterion-rs/criterion.rs.git' -Destination (Join-Path $EngineeringRoot 'Criterion') -Paths @('.')
$Repositories += Invoke-SparseRepository -Name 'Blender-Manual' -Url 'https://projects.blender.org/blender/blender-manual.git' -Destination (Join-Path $EngineeringRoot 'Blender-Manual') -Paths @('manual/modeling','manual/render','manual/scene_layout','manual/scene_properties','manual/editors/3dview','manual/addons/import_export')
$Repositories += Invoke-SparseRepository -Name 'glTF-Specification' -Url 'https://github.com/KhronosGroup/glTF.git' -Destination (Join-Path $EngineeringRoot 'glTF-Specification') -Paths @('specification/2.0')

$Index = @'
# CRAI Engineering Source Index

This file is generated by scripts/Download-EngineeringKnowledge.ps1.
It is an indexable landing page; authoritative source content remains in the adjacent upstream checkouts.

## Practical systems performance
- Rust Performance Book: https://nnethercote.github.io/perf-book/
- Rust Reference type layout: https://doc.rust-lang.org/reference/type-layout.html
- Rustonomicon: https://doc.rust-lang.org/nomicon/
- Intel architecture optimization references: https://www.intel.com/content/www/us/en/developer/articles/technical/intel64-and-ia-32-architectures-optimization.html
- Criterion benchmarking: https://criterion-rs.github.io/book/

## Graphics and asset performance
- Versioned Blender 5.0 modeling manual (web reference): https://docs.blender.org/manual/en/5.0/modeling/
- Blender Manual source checkout: https://projects.blender.org/blender/blender-manual (current upstream default branch; may differ from 5.0)
- Blender Decimate modifier: https://docs.blender.org/manual/en/5.0/modeling/modifiers/generate/decimate.html
- glTF 2.0 specification: https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html
- Bevy learning and runtime: https://bevy.org/learn/
- NVIDIA Nsight Graphics: https://docs.nvidia.com/nsight-graphics/

## Vector retrieval
- HNSW paper: https://pubmed.ncbi.nlm.nih.gov/30602420/
- HNSW Rust implementation (pinned docs): https://docs.rs/hnsw_rs/0.3.5/hnsw_rs/
- CRAI local ANN evaluation: backend/src/ann_evaluation.rs and backend/src/ann_api.rs

## Collection rules
- Keep upstream licenses/notices in each checkout.
- Do not index Git metadata or binary artifacts.
- Do not assume a web reference is locally indexed.
- Run incremental CRAI Sync after collection; never trigger a full rebuild from this script.
'@
$IndexPath = Join-Path $EngineeringRoot 'CRAI_ENGINEERING_SOURCE_INDEX.md'
[IO.File]::WriteAllText($IndexPath, $Index, $Utf8NoBom)

$PolicyRoot = Join-Path $EngineeringRoot 'CRAI-Policies'
New-Item -ItemType Directory -Force -Path $PolicyRoot | Out-Null
$PolicySource = Join-Path (Split-Path -Parent $PSScriptRoot) 'docs\engineering'
if (-not (Test-Path -LiteralPath $PolicySource)) {
    throw "Engineering policy documents were not found in the repository: $PolicySource"
}
$PolicyFiles = @(Get-ChildItem -LiteralPath $PolicySource -File -Filter '*.md' | Sort-Object Name)
if ($PolicyFiles.Count -eq 0) { throw 'No Engineering policy Markdown files were found to copy.' }
foreach ($PolicyFile in $PolicyFiles) {
    Copy-Item -LiteralPath $PolicyFile.FullName -Destination (Join-Path $PolicyRoot $PolicyFile.Name) -Force
}
$PolicyManifest = @($PolicyFiles | ForEach-Object {
    $Copied = Join-Path $PolicyRoot $_.Name
    [ordered]@{
        name = $_.Name
        local_path = $Copied
        sha256 = (Get-FileHash -LiteralPath $Copied -Algorithm SHA256).Hash.ToLowerInvariant()
    }
})


$Manifest = [ordered]@{
    schema_version = 1
    knowledge_root = $KnowledgeRoot
    source_root = $SourceRoot
    index_file = $IndexPath
    repositories = @($Repositories)
    policy_documents = @($PolicyManifest)
}
$ManifestPath = Join-Path $EngineeringRoot 'CRAI_ENGINEERING_SOURCE_MANIFEST.json'
$ManifestJson = $Manifest | ConvertTo-Json -Depth 8
[IO.File]::WriteAllText($ManifestPath, $ManifestJson, $Utf8NoBom)

if ($IncludeBevy) {
    $BevyCollector = Join-Path $PSScriptRoot 'Download-BevyKnowledge.ps1'
    if (-not (Test-Path -LiteralPath $BevyCollector)) {
        throw "Existing Bevy collector was not found: $BevyCollector"
    }
    $BevyDestination = Join-Path $SourceRoot "Bevy\$($BevyVersion.TrimStart('v'))"
    & $BevyCollector -Version $BevyVersion -Destination $BevyDestination
}

Write-Host ''
Write-Host 'CRAI Engineering Knowledge sources are ready.' -ForegroundColor Green
Write-Host "Knowledge root: $KnowledgeRoot"
Write-Host "Indexable sources: $EngineeringRoot"
Write-Host "Manifest: $ManifestPath"
Write-Host 'Engineering checkouts were fast-forwarded only when clean; no git reset or Knowledge FullRebuild was performed.'

if ($Sync) {
    $SyncUri = "$($BaseUrl.TrimEnd('/'))/api/knowledge/sync"
    Write-Host "Requesting incremental Knowledge Sync: $SyncUri"
    $Result = Invoke-RestMethod -Method Post -Uri $SyncUri -TimeoutSec 3600
    if ($Result.success -ne $true) {
        throw 'Sources were collected, but CRAI incremental sync did not report success. Inspect the backend response and logs.'
    }
    $PolicySearch = Invoke-RestMethod -Method Post -Uri "$($BaseUrl.TrimEnd('/'))/api/knowledge/search" -ContentType 'application/json' -Body (@{
        query = 'CRAI Agent Engineering Rules'
        top_k = 20
    } | ConvertTo-Json -Depth 5) -TimeoutSec 120
    $IndexedPolicy = @($PolicySearch.results | Where-Object {
        $_.source_path -like '*CRAI-Policies*' -or $_.source_path -like '*AGENT_ENGINEERING_RULES.md*'
    } | Select-Object -First 1)
    if ($IndexedPolicy.Count -eq 0) {
        throw 'Incremental sync succeeded, but the Agent Engineering Rules document was not found in active Knowledge Search.'
    }
    Write-Host "Indexed Agent policy verified: $($IndexedPolicy[0].source_path)" -ForegroundColor Green
    $Result | ConvertTo-Json -Depth 20
    Write-Host 'Incremental CRAI Knowledge Sync completed.' -ForegroundColor Green
}
, ''
    return $Normalized.TrimEnd('/')
}

function Invoke-SparseRepository {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$Url,
        [Parameter(Mandatory)][string]$Destination,
        [Parameter(Mandatory)][string[]]$Paths
    )

    $GitDirectory = Join-Path $Destination '.git'
    $Action = 'preserved_existing'
    if (-not (Test-Path -LiteralPath $GitDirectory)) {
        if (Test-Path -LiteralPath $Destination) {
            throw "Destination exists but is not a Git checkout; refusing to overwrite: $Destination"
        }
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Destination) | Out-Null
        Write-Host "Cloning $Name (shallow + blob-filtered sparse checkout)"
        git clone --depth 1 --filter=blob:none --sparse $Url $Destination | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Git clone failed for $Name" }
        git -C $Destination sparse-checkout set --cone -- $Paths | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Sparse checkout failed for $Name" }
        $Action = 'cloned'
    } else {
        $TrackedChanges = @(git -C $Destination status --porcelain --untracked-files=no)
        if ($LASTEXITCODE -ne 0) { throw "Unable to inspect existing checkout: $Destination" }
        if ($TrackedChanges.Count -eq 0) {
            git -C $Destination fetch --deepen=1000 origin HEAD | Out-Host
            if ($LASTEXITCODE -ne 0) { throw "Git fetch failed for $Name" }
            git -C $Destination merge --ff-only FETCH_HEAD | Out-Host
            if ($LASTEXITCODE -eq 0) {
                $Action = 'fast_forwarded_or_current'
            } else {
                throw "Could not fast-forward $Name safely. The local checkout was preserved; inspect its branch and history before retrying."
            }
        } else {
            $Action = 'preserved_local_changes'
            Write-Warning "Tracked local changes detected; checkout was not updated: $Destination"
        }
    }

    $Commit = (git -C $Destination rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($Commit)) {
        throw "Unable to resolve collected commit for $Name"
    }
    return [ordered]@{
        name = $Name
        url = $Url
        local_path = $Destination
        commit = $Commit
        sparse_paths = @($Paths)
    }
    Write-Host "$Name source state: $Action ($Commit)"
}

$Repositories = @()
$Repositories += Invoke-SparseRepository -Name 'Rust-Performance-Book' -Url 'https://github.com/nnethercote/perf-book.git' -Destination (Join-Path $EngineeringRoot 'Rust-Performance-Book') -Paths @('.')
$Repositories += Invoke-SparseRepository -Name 'Rust-Reference' -Url 'https://github.com/rust-lang/reference.git' -Destination (Join-Path $EngineeringRoot 'Rust-Reference') -Paths @('src')
$Repositories += Invoke-SparseRepository -Name 'Rustonomicon' -Url 'https://github.com/rust-lang/nomicon.git' -Destination (Join-Path $EngineeringRoot 'Rustonomicon') -Paths @('src')
$Repositories += Invoke-SparseRepository -Name 'Criterion' -Url 'https://github.com/criterion-rs/criterion.rs.git' -Destination (Join-Path $EngineeringRoot 'Criterion') -Paths @('.')
$Repositories += Invoke-SparseRepository -Name 'Blender-Manual' -Url 'https://projects.blender.org/blender/blender-manual.git' -Destination (Join-Path $EngineeringRoot 'Blender-Manual') -Paths @('manual/modeling','manual/render','manual/scene_layout','manual/scene_properties','manual/editors/3dview','manual/addons/import_export')
$Repositories += Invoke-SparseRepository -Name 'glTF-Specification' -Url 'https://github.com/KhronosGroup/glTF.git' -Destination (Join-Path $EngineeringRoot 'glTF-Specification') -Paths @('specification/2.0')

$Index = @'
# CRAI Engineering Source Index

This file is generated by scripts/Download-EngineeringKnowledge.ps1.
It is an indexable landing page; authoritative source content remains in the adjacent upstream checkouts.

## Practical systems performance
- Rust Performance Book: https://nnethercote.github.io/perf-book/
- Rust Reference type layout: https://doc.rust-lang.org/reference/type-layout.html
- Rustonomicon: https://doc.rust-lang.org/nomicon/
- Intel architecture optimization references: https://www.intel.com/content/www/us/en/developer/articles/technical/intel64-and-ia-32-architectures-optimization.html
- Criterion benchmarking: https://criterion-rs.github.io/book/

## Graphics and asset performance
- Versioned Blender 5.0 modeling manual (web reference): https://docs.blender.org/manual/en/5.0/modeling/
- Blender Manual source checkout: https://projects.blender.org/blender/blender-manual (current upstream default branch; may differ from 5.0)
- Blender Decimate modifier: https://docs.blender.org/manual/en/5.0/modeling/modifiers/generate/decimate.html
- glTF 2.0 specification: https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html
- Bevy learning and runtime: https://bevy.org/learn/
- NVIDIA Nsight Graphics: https://docs.nvidia.com/nsight-graphics/

## Vector retrieval
- HNSW paper: https://pubmed.ncbi.nlm.nih.gov/30602420/
- HNSW Rust implementation (pinned docs): https://docs.rs/hnsw_rs/0.3.5/hnsw_rs/
- CRAI local ANN evaluation: backend/src/ann_evaluation.rs and backend/src/ann_api.rs

## Collection rules
- Keep upstream licenses/notices in each checkout.
- Do not index Git metadata or binary artifacts.
- Do not assume a web reference is locally indexed.
- Run incremental CRAI Sync after collection; never trigger a full rebuild from this script.
'@
$IndexPath = Join-Path $EngineeringRoot 'CRAI_ENGINEERING_SOURCE_INDEX.md'
[IO.File]::WriteAllText($IndexPath, $Index, $Utf8NoBom)

$PolicyRoot = Join-Path $EngineeringRoot 'CRAI-Policies'
New-Item -ItemType Directory -Force -Path $PolicyRoot | Out-Null
$PolicySource = Join-Path (Split-Path -Parent $PSScriptRoot) 'docs\engineering'
if (-not (Test-Path -LiteralPath $PolicySource)) {
    throw "Engineering policy documents were not found in the repository: $PolicySource"
}
$PolicyFiles = @(Get-ChildItem -LiteralPath $PolicySource -File -Filter '*.md' | Sort-Object Name)
if ($PolicyFiles.Count -eq 0) { throw 'No Engineering policy Markdown files were found to copy.' }
foreach ($PolicyFile in $PolicyFiles) {
    Copy-Item -LiteralPath $PolicyFile.FullName -Destination (Join-Path $PolicyRoot $PolicyFile.Name) -Force
}
$PolicyManifest = @($PolicyFiles | ForEach-Object {
    $Copied = Join-Path $PolicyRoot $_.Name
    [ordered]@{
        name = $_.Name
        local_path = $Copied
        sha256 = (Get-FileHash -LiteralPath $Copied -Algorithm SHA256).Hash.ToLowerInvariant()
    }
})


$Manifest = [ordered]@{
    schema_version = 1
    knowledge_root = $KnowledgeRoot
    source_root = $SourceRoot
    index_file = $IndexPath
    repositories = @($Repositories)
    policy_documents = @($PolicyManifest)
}
$ManifestPath = Join-Path $EngineeringRoot 'CRAI_ENGINEERING_SOURCE_MANIFEST.json'
$ManifestJson = $Manifest | ConvertTo-Json -Depth 8
[IO.File]::WriteAllText($ManifestPath, $ManifestJson, $Utf8NoBom)

if ($IncludeBevy) {
    $BevyCollector = Join-Path $PSScriptRoot 'Download-BevyKnowledge.ps1'
    if (-not (Test-Path -LiteralPath $BevyCollector)) {
        throw "Existing Bevy collector was not found: $BevyCollector"
    }
    $BevyDestination = Join-Path $SourceRoot "Bevy\$($BevyVersion.TrimStart('v'))"
    & $BevyCollector -Version $BevyVersion -Destination $BevyDestination
}

Write-Host ''
Write-Host 'CRAI Engineering Knowledge sources are ready.' -ForegroundColor Green
Write-Host "Knowledge root: $KnowledgeRoot"
Write-Host "Indexable sources: $EngineeringRoot"
Write-Host "Manifest: $ManifestPath"
Write-Host 'Existing checkouts were preserved; no repository reset, source deletion, or Knowledge FullRebuild was performed.'

if ($Sync) {
    $SyncUri = "$($BaseUrl.TrimEnd('/'))/api/knowledge/sync"
    Write-Host "Requesting incremental Knowledge Sync: $SyncUri"
    $Result = Invoke-RestMethod -Method Post -Uri $SyncUri -TimeoutSec 3600
    if ($Result.success -ne $true) {
        throw 'Sources were collected, but CRAI incremental sync did not report success. Inspect the backend response and logs.'
    }
    $PolicySearch = Invoke-RestMethod -Method Post -Uri "$($BaseUrl.TrimEnd('/'))/api/knowledge/search" -ContentType 'application/json' -Body (@{
        query = 'CRAI Agent Engineering Rules'
        top_k = 20
    } | ConvertTo-Json -Depth 5) -TimeoutSec 120
    $IndexedPolicy = @($PolicySearch.results | Where-Object {
        $_.source_path -like '*CRAI-Policies*' -or $_.source_path -like '*AGENT_ENGINEERING_RULES.md*'
    } | Select-Object -First 1)
    if ($IndexedPolicy.Count -eq 0) {
        throw 'Incremental sync succeeded, but the Agent Engineering Rules document was not found in active Knowledge Search.'
    }
    Write-Host "Indexed Agent policy verified: $($IndexedPolicy[0].source_path)" -ForegroundColor Green
    $Result | ConvertTo-Json -Depth 20
    Write-Host 'Incremental CRAI Knowledge Sync completed.' -ForegroundColor Green
}
) {
    throw "BevyVersion must be a semantic version tag such as v0.20.1; received: $BevyVersion"
}
if (-not $BevyVersion.StartsWith('v')) { $BevyVersion = "v$BevyVersion" }

if ([string]::IsNullOrWhiteSpace($KnowledgeRoot)) {
    if (-not [string]::IsNullOrWhiteSpace($env:CRAI_KNOWLEDGE_DIR)) {
        $KnowledgeRoot = $env:CRAI_KNOWLEDGE_DIR
    } else {
        $KnowledgeRoot = 'D:\RYOMA-AI\Knowledge'
    }
}
$KnowledgeRoot = [IO.Path]::GetFullPath($KnowledgeRoot)
if ([string]::IsNullOrWhiteSpace($SourceRoot)) {
    if (-not [string]::IsNullOrWhiteSpace($env:CRAI_KNOWLEDGE_SOURCE_DIR)) {
        $SourceRoot = $env:CRAI_KNOWLEDGE_SOURCE_DIR
    } else {
        $SourceRoot = Join-Path $KnowledgeRoot 'Sources'
    }
}
$SourceRoot = [IO.Path]::GetFullPath($SourceRoot)
$EngineeringRoot = Join-Path $SourceRoot 'Engineering'
New-Item -ItemType Directory -Force -Path $EngineeringRoot | Out-Null

function Normalize-GitRemote {
    param([Parameter(Mandatory)][string]$Value)
    $Normalized = $Value.Trim().ToLowerInvariant()
    $Normalized = $Normalized -replace '^git@github\.com:', 'https://github.com/'
    $Normalized = $Normalized -replace '^ssh://git@github\.com/', 'https://github.com/'
    $Normalized = $Normalized -replace '\.git$', ''
    return $Normalized.TrimEnd('/')
}

function Invoke-SparseRepository {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$Url,
        [Parameter(Mandatory)][string]$Destination,
        [Parameter(Mandatory)][string[]]$Paths
    )

    $GitDirectory = Join-Path $Destination '.git'
    $Action = 'preserved_existing'
    $WorkingTreeState = 'clean'
    if (-not (Test-Path -LiteralPath $GitDirectory)) {
        if (Test-Path -LiteralPath $Destination) {
            throw "Destination exists but is not a Git checkout; refusing to overwrite: $Destination"
        }
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Destination) | Out-Null
        Write-Host "Cloning $Name (shallow + blob-filtered sparse checkout)"
        git clone --depth 1 --filter=blob:none --sparse $Url $Destination | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Git clone failed for $Name" }
        git -C $Destination sparse-checkout set --cone -- $Paths | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Sparse checkout failed for $Name" }
        $Action = 'cloned'
    } else {
        $ExistingRemote = (git -C $Destination remote get-url origin).Trim()
        if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($ExistingRemote)) {
            throw "Existing checkout has no readable origin remote: $Destination"
        }
        if ((Normalize-GitRemote $ExistingRemote) -ne (Normalize-GitRemote $Url)) {
            throw "Existing checkout origin does not match expected upstream for $Name. Expected: $Url; actual: $ExistingRemote"
        }

        $TrackedChanges = @(git -C $Destination status --porcelain --untracked-files=normal)
        if ($LASTEXITCODE -ne 0) { throw "Unable to inspect existing checkout: $Destination" }
        if ($TrackedChanges.Count -eq 0) {
            git -C $Destination fetch --deepen=1000 origin HEAD | Out-Host
            if ($LASTEXITCODE -ne 0) { throw "Git fetch failed for $Name" }
            $Divergence = (git -C $Destination rev-list --left-right --count HEAD...FETCH_HEAD).Trim()
            if ($LASTEXITCODE -ne 0) { throw "Unable to compare local and upstream commits for $Name" }
            $Counts = @($Divergence -split '\s+' | Where-Object { $_ -ne '' })
            if ($Counts.Count -ne 2) { throw "Unexpected Git divergence result for $Name: $Divergence" }
            $Ahead = [int]$Counts[0]
            $Behind = [int]$Counts[1]
            if ($Ahead -gt 0) {
                throw "Local checkout for $Name contains $Ahead commit(s) not present upstream. It was preserved; review it before collecting."
            }
            if ($Behind -gt 0) {
                git -C $Destination merge --ff-only FETCH_HEAD | Out-Host
                if ($LASTEXITCODE -ne 0) {
                    throw "Could not fast-forward $Name safely. The local checkout was preserved; inspect its branch and history before retrying."
                }
                $Action = 'fast_forwarded'
            } else {
                $Action = 'already_current'
            }
        } else {
            $Action = 'preserved_local_changes'
            $WorkingTreeState = 'modified_or_untracked'
            Write-Warning "Tracked local changes detected; checkout was not updated: $Destination"
        }
    }

    $Commit = (git -C $Destination rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($Commit)) {
        throw "Unable to resolve collected commit for $Name"
    }
    Write-Host "$Name source state: $Action ($Commit)"
    return [ordered]@{
        name = $Name
        url = $Url
        local_path = $Destination
        commit = $Commit
        working_tree_state = $WorkingTreeState
        sparse_paths = @($Paths)
    }
}

$Repositories = @()
$Repositories += Invoke-SparseRepository -Name 'Rust-Performance-Book' -Url 'https://github.com/nnethercote/perf-book.git' -Destination (Join-Path $EngineeringRoot 'Rust-Performance-Book') -Paths @('.')
$Repositories += Invoke-SparseRepository -Name 'Rust-Reference' -Url 'https://github.com/rust-lang/reference.git' -Destination (Join-Path $EngineeringRoot 'Rust-Reference') -Paths @('src')
$Repositories += Invoke-SparseRepository -Name 'Rustonomicon' -Url 'https://github.com/rust-lang/nomicon.git' -Destination (Join-Path $EngineeringRoot 'Rustonomicon') -Paths @('src')
$Repositories += Invoke-SparseRepository -Name 'Criterion' -Url 'https://github.com/criterion-rs/criterion.rs.git' -Destination (Join-Path $EngineeringRoot 'Criterion') -Paths @('.')
$Repositories += Invoke-SparseRepository -Name 'Blender-Manual' -Url 'https://projects.blender.org/blender/blender-manual.git' -Destination (Join-Path $EngineeringRoot 'Blender-Manual') -Paths @('manual/modeling','manual/render','manual/scene_layout','manual/scene_properties','manual/editors/3dview','manual/addons/import_export')
$Repositories += Invoke-SparseRepository -Name 'glTF-Specification' -Url 'https://github.com/KhronosGroup/glTF.git' -Destination (Join-Path $EngineeringRoot 'glTF-Specification') -Paths @('specification/2.0')

$Index = @'
# CRAI Engineering Source Index

This file is generated by scripts/Download-EngineeringKnowledge.ps1.
It is an indexable landing page; authoritative source content remains in the adjacent upstream checkouts.

## Practical systems performance
- Rust Performance Book: https://nnethercote.github.io/perf-book/
- Rust Reference type layout: https://doc.rust-lang.org/reference/type-layout.html
- Rustonomicon: https://doc.rust-lang.org/nomicon/
- Intel architecture optimization references: https://www.intel.com/content/www/us/en/developer/articles/technical/intel64-and-ia-32-architectures-optimization.html
- Criterion benchmarking: https://criterion-rs.github.io/book/

## Graphics and asset performance
- Versioned Blender 5.0 modeling manual (web reference): https://docs.blender.org/manual/en/5.0/modeling/
- Blender Manual source checkout: https://projects.blender.org/blender/blender-manual (current upstream default branch; may differ from 5.0)
- Blender Decimate modifier: https://docs.blender.org/manual/en/5.0/modeling/modifiers/generate/decimate.html
- glTF 2.0 specification: https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html
- Bevy learning and runtime: https://bevy.org/learn/
- NVIDIA Nsight Graphics: https://docs.nvidia.com/nsight-graphics/

## Vector retrieval
- HNSW paper: https://pubmed.ncbi.nlm.nih.gov/30602420/
- HNSW Rust implementation (pinned docs): https://docs.rs/hnsw_rs/0.3.5/hnsw_rs/
- CRAI local ANN evaluation: backend/src/ann_evaluation.rs and backend/src/ann_api.rs

## Collection rules
- Keep upstream licenses/notices in each checkout.
- Do not index Git metadata or binary artifacts.
- Do not assume a web reference is locally indexed.
- Run incremental CRAI Sync after collection; never trigger a full rebuild from this script.
'@
$IndexPath = Join-Path $EngineeringRoot 'CRAI_ENGINEERING_SOURCE_INDEX.md'
[IO.File]::WriteAllText($IndexPath, $Index, $Utf8NoBom)

$PolicyRoot = Join-Path $EngineeringRoot 'CRAI-Policies'
New-Item -ItemType Directory -Force -Path $PolicyRoot | Out-Null
$PolicySource = Join-Path (Split-Path -Parent $PSScriptRoot) 'docs\engineering'
if (-not (Test-Path -LiteralPath $PolicySource)) {
    throw "Engineering policy documents were not found in the repository: $PolicySource"
}
$PolicyFiles = @(Get-ChildItem -LiteralPath $PolicySource -File -Filter '*.md' | Sort-Object Name)
if ($PolicyFiles.Count -eq 0) { throw 'No Engineering policy Markdown files were found to copy.' }
foreach ($PolicyFile in $PolicyFiles) {
    Copy-Item -LiteralPath $PolicyFile.FullName -Destination (Join-Path $PolicyRoot $PolicyFile.Name) -Force
}
$PolicyManifest = @($PolicyFiles | ForEach-Object {
    $Copied = Join-Path $PolicyRoot $_.Name
    [ordered]@{
        name = $_.Name
        local_path = $Copied
        sha256 = (Get-FileHash -LiteralPath $Copied -Algorithm SHA256).Hash.ToLowerInvariant()
    }
})


$Manifest = [ordered]@{
    schema_version = 1
    knowledge_root = $KnowledgeRoot
    source_root = $SourceRoot
    index_file = $IndexPath
    repositories = @($Repositories)
    policy_documents = @($PolicyManifest)
}
$ManifestPath = Join-Path $EngineeringRoot 'CRAI_ENGINEERING_SOURCE_MANIFEST.json'
$ManifestJson = $Manifest | ConvertTo-Json -Depth 8
[IO.File]::WriteAllText($ManifestPath, $ManifestJson, $Utf8NoBom)

if ($IncludeBevy) {
    $BevyCollector = Join-Path $PSScriptRoot 'Download-BevyKnowledge.ps1'
    if (-not (Test-Path -LiteralPath $BevyCollector)) {
        throw "Existing Bevy collector was not found: $BevyCollector"
    }
    $BevyDestination = Join-Path $SourceRoot "Bevy\$($BevyVersion.TrimStart('v'))"
    & $BevyCollector -Version $BevyVersion -Destination $BevyDestination
}

Write-Host ''
Write-Host 'CRAI Engineering Knowledge sources are ready.' -ForegroundColor Green
Write-Host "Knowledge root: $KnowledgeRoot"
Write-Host "Indexable sources: $EngineeringRoot"
Write-Host "Manifest: $ManifestPath"
Write-Host 'Engineering checkouts were fast-forwarded only when clean; no git reset or Knowledge FullRebuild was performed.'

if ($Sync) {
    $SyncUri = "$($BaseUrl.TrimEnd('/'))/api/knowledge/sync"
    Write-Host "Requesting incremental Knowledge Sync: $SyncUri"
    $Result = Invoke-RestMethod -Method Post -Uri $SyncUri -TimeoutSec 3600
    if ($Result.success -ne $true) {
        throw 'Sources were collected, but CRAI incremental sync did not report success. Inspect the backend response and logs.'
    }
    $PolicySearch = Invoke-RestMethod -Method Post -Uri "$($BaseUrl.TrimEnd('/'))/api/knowledge/search" -ContentType 'application/json' -Body (@{
        query = 'CRAI Agent Engineering Rules'
        top_k = 20
    } | ConvertTo-Json -Depth 5) -TimeoutSec 120
    $IndexedPolicy = @($PolicySearch.results | Where-Object {
        $_.source_path -like '*CRAI-Policies*' -or $_.source_path -like '*AGENT_ENGINEERING_RULES.md*'
    } | Select-Object -First 1)
    if ($IndexedPolicy.Count -eq 0) {
        throw 'Incremental sync succeeded, but the Agent Engineering Rules document was not found in active Knowledge Search.'
    }
    Write-Host "Indexed Agent policy verified: $($IndexedPolicy[0].source_path)" -ForegroundColor Green
    $Result | ConvertTo-Json -Depth 20
    Write-Host 'Incremental CRAI Knowledge Sync completed.' -ForegroundColor Green
}
, ''
    return $Normalized.TrimEnd('/')
}

function Invoke-SparseRepository {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][string]$Url,
        [Parameter(Mandatory)][string]$Destination,
        [Parameter(Mandatory)][string[]]$Paths
    )

    $GitDirectory = Join-Path $Destination '.git'
    $Action = 'preserved_existing'
    if (-not (Test-Path -LiteralPath $GitDirectory)) {
        if (Test-Path -LiteralPath $Destination) {
            throw "Destination exists but is not a Git checkout; refusing to overwrite: $Destination"
        }
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Destination) | Out-Null
        Write-Host "Cloning $Name (shallow + blob-filtered sparse checkout)"
        git clone --depth 1 --filter=blob:none --sparse $Url $Destination | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Git clone failed for $Name" }
        git -C $Destination sparse-checkout set --cone -- $Paths | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Sparse checkout failed for $Name" }
        $Action = 'cloned'
    } else {
        $TrackedChanges = @(git -C $Destination status --porcelain --untracked-files=no)
        if ($LASTEXITCODE -ne 0) { throw "Unable to inspect existing checkout: $Destination" }
        if ($TrackedChanges.Count -eq 0) {
            git -C $Destination fetch --deepen=1000 origin HEAD | Out-Host
            if ($LASTEXITCODE -ne 0) { throw "Git fetch failed for $Name" }
            git -C $Destination merge --ff-only FETCH_HEAD | Out-Host
            if ($LASTEXITCODE -eq 0) {
                $Action = 'fast_forwarded_or_current'
            } else {
                throw "Could not fast-forward $Name safely. The local checkout was preserved; inspect its branch and history before retrying."
            }
        } else {
            $Action = 'preserved_local_changes'
            Write-Warning "Tracked local changes detected; checkout was not updated: $Destination"
        }
    }

    $Commit = (git -C $Destination rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($Commit)) {
        throw "Unable to resolve collected commit for $Name"
    }
    return [ordered]@{
        name = $Name
        url = $Url
        local_path = $Destination
        commit = $Commit
        sparse_paths = @($Paths)
    }
    Write-Host "$Name source state: $Action ($Commit)"
}

$Repositories = @()
$Repositories += Invoke-SparseRepository -Name 'Rust-Performance-Book' -Url 'https://github.com/nnethercote/perf-book.git' -Destination (Join-Path $EngineeringRoot 'Rust-Performance-Book') -Paths @('.')
$Repositories += Invoke-SparseRepository -Name 'Rust-Reference' -Url 'https://github.com/rust-lang/reference.git' -Destination (Join-Path $EngineeringRoot 'Rust-Reference') -Paths @('src')
$Repositories += Invoke-SparseRepository -Name 'Rustonomicon' -Url 'https://github.com/rust-lang/nomicon.git' -Destination (Join-Path $EngineeringRoot 'Rustonomicon') -Paths @('src')
$Repositories += Invoke-SparseRepository -Name 'Criterion' -Url 'https://github.com/criterion-rs/criterion.rs.git' -Destination (Join-Path $EngineeringRoot 'Criterion') -Paths @('.')
$Repositories += Invoke-SparseRepository -Name 'Blender-Manual' -Url 'https://projects.blender.org/blender/blender-manual.git' -Destination (Join-Path $EngineeringRoot 'Blender-Manual') -Paths @('manual/modeling','manual/render','manual/scene_layout','manual/scene_properties','manual/editors/3dview','manual/addons/import_export')
$Repositories += Invoke-SparseRepository -Name 'glTF-Specification' -Url 'https://github.com/KhronosGroup/glTF.git' -Destination (Join-Path $EngineeringRoot 'glTF-Specification') -Paths @('specification/2.0')

$Index = @'
# CRAI Engineering Source Index

This file is generated by scripts/Download-EngineeringKnowledge.ps1.
It is an indexable landing page; authoritative source content remains in the adjacent upstream checkouts.

## Practical systems performance
- Rust Performance Book: https://nnethercote.github.io/perf-book/
- Rust Reference type layout: https://doc.rust-lang.org/reference/type-layout.html
- Rustonomicon: https://doc.rust-lang.org/nomicon/
- Intel architecture optimization references: https://www.intel.com/content/www/us/en/developer/articles/technical/intel64-and-ia-32-architectures-optimization.html
- Criterion benchmarking: https://criterion-rs.github.io/book/

## Graphics and asset performance
- Versioned Blender 5.0 modeling manual (web reference): https://docs.blender.org/manual/en/5.0/modeling/
- Blender Manual source checkout: https://projects.blender.org/blender/blender-manual (current upstream default branch; may differ from 5.0)
- Blender Decimate modifier: https://docs.blender.org/manual/en/5.0/modeling/modifiers/generate/decimate.html
- glTF 2.0 specification: https://registry.khronos.org/glTF/specs/2.0/glTF-2.0.html
- Bevy learning and runtime: https://bevy.org/learn/
- NVIDIA Nsight Graphics: https://docs.nvidia.com/nsight-graphics/

## Vector retrieval
- HNSW paper: https://pubmed.ncbi.nlm.nih.gov/30602420/
- HNSW Rust implementation (pinned docs): https://docs.rs/hnsw_rs/0.3.5/hnsw_rs/
- CRAI local ANN evaluation: backend/src/ann_evaluation.rs and backend/src/ann_api.rs

## Collection rules
- Keep upstream licenses/notices in each checkout.
- Do not index Git metadata or binary artifacts.
- Do not assume a web reference is locally indexed.
- Run incremental CRAI Sync after collection; never trigger a full rebuild from this script.
'@
$IndexPath = Join-Path $EngineeringRoot 'CRAI_ENGINEERING_SOURCE_INDEX.md'
[IO.File]::WriteAllText($IndexPath, $Index, $Utf8NoBom)

$PolicyRoot = Join-Path $EngineeringRoot 'CRAI-Policies'
New-Item -ItemType Directory -Force -Path $PolicyRoot | Out-Null
$PolicySource = Join-Path (Split-Path -Parent $PSScriptRoot) 'docs\engineering'
if (-not (Test-Path -LiteralPath $PolicySource)) {
    throw "Engineering policy documents were not found in the repository: $PolicySource"
}
$PolicyFiles = @(Get-ChildItem -LiteralPath $PolicySource -File -Filter '*.md' | Sort-Object Name)
if ($PolicyFiles.Count -eq 0) { throw 'No Engineering policy Markdown files were found to copy.' }
foreach ($PolicyFile in $PolicyFiles) {
    Copy-Item -LiteralPath $PolicyFile.FullName -Destination (Join-Path $PolicyRoot $PolicyFile.Name) -Force
}
$PolicyManifest = @($PolicyFiles | ForEach-Object {
    $Copied = Join-Path $PolicyRoot $_.Name
    [ordered]@{
        name = $_.Name
        local_path = $Copied
        sha256 = (Get-FileHash -LiteralPath $Copied -Algorithm SHA256).Hash.ToLowerInvariant()
    }
})


$Manifest = [ordered]@{
    schema_version = 1
    knowledge_root = $KnowledgeRoot
    source_root = $SourceRoot
    index_file = $IndexPath
    repositories = @($Repositories)
    policy_documents = @($PolicyManifest)
}
$ManifestPath = Join-Path $EngineeringRoot 'CRAI_ENGINEERING_SOURCE_MANIFEST.json'
$ManifestJson = $Manifest | ConvertTo-Json -Depth 8
[IO.File]::WriteAllText($ManifestPath, $ManifestJson, $Utf8NoBom)

if ($IncludeBevy) {
    $BevyCollector = Join-Path $PSScriptRoot 'Download-BevyKnowledge.ps1'
    if (-not (Test-Path -LiteralPath $BevyCollector)) {
        throw "Existing Bevy collector was not found: $BevyCollector"
    }
    $BevyDestination = Join-Path $SourceRoot "Bevy\$($BevyVersion.TrimStart('v'))"
    & $BevyCollector -Version $BevyVersion -Destination $BevyDestination
}

Write-Host ''
Write-Host 'CRAI Engineering Knowledge sources are ready.' -ForegroundColor Green
Write-Host "Knowledge root: $KnowledgeRoot"
Write-Host "Indexable sources: $EngineeringRoot"
Write-Host "Manifest: $ManifestPath"
Write-Host 'Existing checkouts were preserved; no repository reset, source deletion, or Knowledge FullRebuild was performed.'

if ($Sync) {
    $SyncUri = "$($BaseUrl.TrimEnd('/'))/api/knowledge/sync"
    Write-Host "Requesting incremental Knowledge Sync: $SyncUri"
    $Result = Invoke-RestMethod -Method Post -Uri $SyncUri -TimeoutSec 3600
    if ($Result.success -ne $true) {
        throw 'Sources were collected, but CRAI incremental sync did not report success. Inspect the backend response and logs.'
    }
    $PolicySearch = Invoke-RestMethod -Method Post -Uri "$($BaseUrl.TrimEnd('/'))/api/knowledge/search" -ContentType 'application/json' -Body (@{
        query = 'CRAI Agent Engineering Rules'
        top_k = 20
    } | ConvertTo-Json -Depth 5) -TimeoutSec 120
    $IndexedPolicy = @($PolicySearch.results | Where-Object {
        $_.source_path -like '*CRAI-Policies*' -or $_.source_path -like '*AGENT_ENGINEERING_RULES.md*'
    } | Select-Object -First 1)
    if ($IndexedPolicy.Count -eq 0) {
        throw 'Incremental sync succeeded, but the Agent Engineering Rules document was not found in active Knowledge Search.'
    }
    Write-Host "Indexed Agent policy verified: $($IndexedPolicy[0].source_path)" -ForegroundColor Green
    $Result | ConvertTo-Json -Depth 20
    Write-Host 'Incremental CRAI Knowledge Sync completed.' -ForegroundColor Green
}
