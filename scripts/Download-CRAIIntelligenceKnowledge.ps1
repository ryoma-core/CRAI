[CmdletBinding()]
param(
    [string]$KnowledgeRoot,
    [string]$SourceRoot,
    [string]$BaseUrl = 'http://127.0.0.1:8080',
    [switch]$SkipExistingEngineering,
    [Alias('RunEmbedding')][switch]$Sync
)
$ErrorActionPreference = 'Stop'
$Utf8NoBom = [System.Text.UTF8Encoding]::new($false)
if ([string]::IsNullOrWhiteSpace($KnowledgeRoot)) {
    $KnowledgeRoot = if ($env:CRAI_KNOWLEDGE_DIR) { $env:CRAI_KNOWLEDGE_DIR } else { 'D:\RYOMA-AI\Knowledge' }
}
$KnowledgeRoot = [IO.Path]::GetFullPath($KnowledgeRoot)
if ([string]::IsNullOrWhiteSpace($SourceRoot)) {
    $SourceRoot = if ($env:CRAI_KNOWLEDGE_SOURCE_DIR) { $env:CRAI_KNOWLEDGE_SOURCE_DIR } else { Join-Path $KnowledgeRoot 'Sources' }
}
$SourceRoot = [IO.Path]::GetFullPath($SourceRoot)
$Root = Join-Path $SourceRoot 'Engineering'
New-Item -ItemType Directory -Force -Path $Root | Out-Null

function Normalize-Remote([string]$Value) {
    $Value = $Value.Trim().ToLowerInvariant()
    $Value = $Value -replace '^git@github\.com:', 'https://github.com/'
    $Value = $Value -replace '^ssh://git@github\.com/', 'https://github.com/'
    return ($Value -replace '\.git$', '').TrimEnd('/')
}
function Get-Source([string]$Category,[string]$Name,[string]$Url,[string[]]$Paths) {
    $parent = Join-Path $Root $Category
    $dest = Join-Path $parent $Name
    New-Item -ItemType Directory -Force -Path $parent | Out-Null
    if (-not (Test-Path -LiteralPath (Join-Path $dest '.git'))) {
        if (Test-Path -LiteralPath $dest) { throw "Non-Git destination exists; refusing overwrite: $dest" }
        Write-Host "[CLONE] $Category/$Name" -ForegroundColor Cyan
        git clone --depth 1 --filter=blob:none --sparse $Url $dest
        if ($LASTEXITCODE -ne 0) { throw "Clone failed: $Url" }
        git -C $dest sparse-checkout set --cone -- $Paths
        if ($LASTEXITCODE -ne 0) { throw "Sparse checkout failed: $Name" }
        $action = 'cloned'
    } else {
        $remote = (git -C $dest remote get-url origin).Trim()
        if ($LASTEXITCODE -ne 0 -or (Normalize-Remote $remote) -ne (Normalize-Remote $Url)) { throw "Origin mismatch for $Name; expected $Url, got $remote" }
        $dirty = @(git -C $dest status --porcelain --untracked-files=normal)
        if ($LASTEXITCODE -ne 0) { throw "Cannot inspect checkout: $dest" }
        if ($dirty.Count -gt 0) {
            Write-Warning "Dirty checkout preserved without update: $dest"
            $action = 'preserved_local_changes'
        } else {
            $head = (git -C $dest symbolic-ref --quiet --short refs/remotes/origin/HEAD 2>$null)
            if ($LASTEXITCODE -eq 0 -and $head) { $branch = $head -replace '^origin/','' } else { $branch = (git -C $dest branch --show-current).Trim() }
            if (-not $branch) { throw "Cannot determine upstream branch: $Name" }
            $isShallow = (git -C $dest rev-parse --is-shallow-repository).Trim()
            if ($LASTEXITCODE -ne 0) { throw "Could not inspect repository history: $Name" }
            if ($isShallow -eq 'true') { git -C $dest fetch --deepen=1000 origin $branch }
            else { git -C $dest fetch origin $branch }
            if ($LASTEXITCODE -ne 0) { throw "Fetch failed: $Name" }
            git -C $dest merge --ff-only FETCH_HEAD
            if ($LASTEXITCODE -ne 0) { throw "Fast-forward failed; no reset attempted: $Name" }
            $action = 'fast_forwarded_or_current'
        }
    }
    $sha = (git -C $dest rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or -not $sha) { throw "Cannot resolve commit: $Name" }
    return [ordered]@{ category=$Category; name=$Name; url=$Url; path=$dest; commit=$sha; action=$action; sparse_paths=@($Paths) }
}

$items = @(
    @{C='Assembly';N='LLVM-IR';U='https://github.com/llvm/llvm-project.git';P=@('llvm/docs','llvm/include/llvm/IR','llvm/lib/IR')},
    @{C='Assembly';N='Capstone';U='https://github.com/capstone-engine/capstone.git';P=@('docs','include','bindings/python')},
    @{C='ReverseEngineering';N='angr-doc';U='https://github.com/angr/angr-doc.git';P=@('.')},
    @{C='ReverseEngineering';N='Ghidra';U='https://github.com/NationalSecurityAgency/ghidra.git';P=@('Ghidra/Features/Decompiler/src/main/doc','Ghidra/Processors/x86/data/languages')},
    @{C='Compiler';N='rustc-dev-guide';U='https://github.com/rust-lang/rustc-dev-guide.git';P=@('src')},
    @{C='OSInternals';N='Linux-Kernel-Documentation';U='https://github.com/torvalds/linux.git';P=@('Documentation')},
    @{C='Concurrency';N='Rust-Atomics-and-Locks';U='https://github.com/m-ou-se/rust-atomics-and-locks.git';P=@('.')},
    @{C='Concurrency';N='Tokio';U='https://github.com/tokio-rs/tokio.git';P=@('docs','tokio/src/runtime','tokio/src/sync')}
)
$repos = @()
foreach ($item in $items) { $repos += Get-Source $item.C $item.N $item.U $item.P }

if (-not $SkipExistingEngineering) {
    $existing = Join-Path $PSScriptRoot 'Download-EngineeringKnowledge.ps1'
    if (-not (Test-Path -LiteralPath $existing)) { throw "Missing existing collector: $existing" }
    & $existing -KnowledgeRoot $KnowledgeRoot -SourceRoot $SourceRoot
    if ($LASTEXITCODE -ne 0) { throw 'Existing engineering collector failed.' }
}

$catalog = @'
# CRAI Intelligence Knowledge Source Catalog

Generated by scripts/Download-CRAIIntelligenceKnowledge.ps1. Downloaded repositories are grouped under Sources/Engineering by domain.

## Assembly and computer architecture
- Intel SDM: https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html
- AMD64 APM: https://www.amd.com/en/search/documentation/hub.html
- System V AMD64 ABI: https://gitlab.com/x86-psABIs/x86-64-ABI
- Microsoft x64 calling convention: https://learn.microsoft.com/en-us/cpp/build/x64-calling-convention
- Arm ARM: https://developer.arm.com/documentation
- RISC-V: https://docs.riscv.org/
- NASM: https://www.nasm.us/doc/
- GNU assembler: https://sourceware.org/binutils/docs/as/
- LLVM IR: https://llvm.org/docs/

## Reverse engineering and binary analysis
- Ghidra: https://github.com/NationalSecurityAgency/ghidra
- angr: https://github.com/angr/angr-doc
- Capstone: https://github.com/capstone-engine/capstone
- PE/COFF: https://learn.microsoft.com/en-us/windows/win32/debug/pe-format
- ELF ABI: https://gabi.xinuos.com/
- DWARF: https://dwarfstd.org/
- QEMU TCG: https://www.qemu.org/docs/master/devel/tcg.html
- GDB: https://sourceware.org/gdb/documentation/
- WinDbg: https://learn.microsoft.com/en-us/windows-hardware/drivers/debugger/
- LLDB: https://lldb.llvm.org/
- Frida: https://frida.re/docs/
- DynamoRIO: https://dynamorio.org/

## Compiler, OS and program analysis
- Rust compiler guide: https://rustc-dev-guide.rust-lang.org/
- LLVM: https://llvm.org/docs/
- GCC internals: https://gcc.gnu.org/onlinedocs/gccint/
- Linux kernel: https://docs.kernel.org/
- Linux man-pages: https://www.kernel.org/doc/man-pages/
- eBPF: https://docs.ebpf.io/
- Clang Static Analyzer: https://clang.llvm.org/docs/ClangStaticAnalyzer.html
- CodeQL: https://codeql.github.com/docs/
- Z3: https://github.com/Z3Prover/z3
- CBMC: https://www.cprover.org/cbmc/
- TLA+: https://lamport.azurewebsites.net/tla/tla.html
- Alloy: https://alloytools.org/

## Concurrency and distributed systems
- Rust Atomics and Locks: https://marabos.nl/atomics/
- Tokio: https://docs.rs/tokio/latest/tokio/
- PostgreSQL internals: https://www.postgresql.org/docs/current/internals.html
- SQLite architecture: https://www.sqlite.org/arch.html
- etcd: https://etcd.io/docs/
- Temporal: https://docs.temporal.io/
- Jepsen: https://jepsen.io/

## Security, identity and observability
- IETF RFC Editor: https://www.rfc-editor.org/
- Active Directory DS: https://learn.microsoft.com/en-us/windows-server/identity/ad-ds/
- Microsoft Entra: https://learn.microsoft.com/en-us/entra/
- MITRE ATT&CK: https://attack.mitre.org/
- CWE: https://cwe.mitre.org/
- NIST CSRC: https://csrc.nist.gov/
- OWASP Cheat Sheets: https://cheatsheetseries.owasp.org/
- OpenTelemetry: https://opentelemetry.io/docs/

## LLM runtime, retrieval and evaluation
- llama.cpp: https://github.com/ggml-org/llama.cpp
- Transformers: https://huggingface.co/docs/transformers/
- vLLM: https://docs.vllm.ai/
- CUDA: https://docs.nvidia.com/cuda/
- Nsight Systems: https://docs.nvidia.com/nsight-systems/
- FAISS: https://github.com/facebookresearch/faiss
- Qdrant: https://qdrant.tech/documentation/
- BEIR: https://github.com/beir-cellar/beir
- MTEB: https://github.com/embeddings-benchmark/mteb
- RAGAS: https://docs.ragas.io/
- DSPy: https://dspy.ai/

## Collection safety
1. Prefer official sources; record URL and commit SHA.
2. Keep each domain in a separate directory and preserve LICENSE/NOTICE files.
3. Never execute downloaded binaries, installers, scripts, macros or samples.
4. Large manuals, videos, model weights and binary datasets remain external references or separate asset archives.
5. Scanner must exclude .git, build output, generated binaries and caches.
6. Re-runs fast-forward clean checkouts only; dirty checkouts are preserved. Mismatched origins and path collisions fail closed.
7. Only incremental Knowledge Sync is used. No FullRebuild, migration or deletion is performed.
8. Verify extraction, chunking, embedding generation/reuse and active-generation publication before claiming indexing is complete.
'@
$catalogPath = Join-Path $Root '00-CRAI-INTELLIGENCE-SOURCE-CATALOG.md'
[IO.File]::WriteAllText($catalogPath,$catalog,$Utf8NoBom)
$manifest = [ordered]@{schema_version=1;created_at=(Get-Date).ToString('o');knowledge_root=$KnowledgeRoot;source_root=$SourceRoot;catalog_file=$catalogPath;repositories=@($repos)}
$manifestPath = Join-Path $Root 'CRAI_INTELLIGENCE_SOURCE_MANIFEST.json'
[IO.File]::WriteAllText($manifestPath,($manifest|ConvertTo-Json -Depth 10),$Utf8NoBom)
Write-Host "[DONE] Classified $($repos.Count) advanced repositories under $Root" -ForegroundColor Green
Write-Host "Catalog: $catalogPath"
Write-Host "Manifest: $manifestPath"
Write-Host 'No downloaded executable was run; no checkout was reset or discarded.'

if ($Sync) {
    $uri = "$($BaseUrl.TrimEnd('/'))/api/knowledge/sync"
    Write-Host "[SYNC] Incremental Knowledge Sync: $uri" -ForegroundColor Cyan
    $result = Invoke-RestMethod -Method Post -Uri $uri -TimeoutSec 0
    if ($result.success -ne $true) { throw 'Knowledge Sync did not report success. Inspect backend logs.' }
    if ($null -eq $result.stats) { throw 'Sync returned no source stats.' }
    if ($null -eq $result.embeddings -or $result.embeddings.enabled -ne $true) {
        throw 'Incremental Sync completed, but the embedding provider is disabled or no embedding result was returned. Configure CRAI_EMBEDDING_URL and CRAI_EMBEDDING_MODEL before retrying.'
    }
    Write-Host '[SYNC-STATS]'
    $result.stats | ConvertTo-Json -Depth 20 | Write-Host
    Write-Host '[EMBEDDING-STATS]'
    $result.embeddings | ConvertTo-Json -Depth 20 | Write-Host
    if ($result.embeddings.skipped -ne $true -and $result.embeddings.total_chunks -gt 0 -and [string]::IsNullOrWhiteSpace([string]$result.embeddings.model_id)) {
        throw 'Embedding vectors exist but the model_id is missing from the Sync response.'
    }
    $body = @{query='Capstone';top_k=10} | ConvertTo-Json -Depth 5
    $search = Invoke-RestMethod -Method Post -Uri "$($BaseUrl.TrimEnd('/'))/api/knowledge/search" -ContentType 'application/json' -Body $body -TimeoutSec 120
    if (@($search.results).Count -eq 0) { throw 'Sync completed but the new source catalog was not found by Knowledge Search.' }
    Write-Host "[VERIFY] Knowledge Search returned $(@($search.results).Count) results." -ForegroundColor Green
    Write-Host 'Check Sync stats for generated_embeddings, reused_embeddings and model_id to verify vector embedding.'
}
