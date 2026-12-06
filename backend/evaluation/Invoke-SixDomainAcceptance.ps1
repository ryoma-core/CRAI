[CmdletBinding()]
param(
    [string]$RepositoryRoot = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)),
    [ValidateRange(30,7200)][int]$CommandTimeoutSeconds = 1800,
    [string]$OutputPath = ".\artifacts\six-domain-acceptance.json",
    [string]$GameProjectPath,
    [switch]$RunGameE2E,
    [switch]$SkipReleaseBuild
)
$ErrorActionPreference = 'Stop'
$RepositoryRoot = [System.IO.Path]::GetFullPath($RepositoryRoot)
$manifest = Join-Path $RepositoryRoot 'backend\Cargo.toml'
if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) { throw "Missing backend manifest: $manifest" }
if ($RunGameE2E -and [string]::IsNullOrWhiteSpace($GameProjectPath)) { throw '-RunGameE2E requires -GameProjectPath.' }
if ($GameProjectPath) {
    $GameProjectPath = [System.IO.Path]::GetFullPath($GameProjectPath)
    if (-not (Test-Path -LiteralPath (Join-Path $GameProjectPath 'Cargo.toml') -PathType Leaf)) { throw "Missing game workspace: $GameProjectPath" }
}
$cargo = Get-Command cargo.exe -ErrorAction Stop
$results = [System.Collections.Generic.List[object]]::new()
$started = (Get-Date).ToUniversalTime()
$runId = [Guid]::NewGuid().ToString('N')
$temp = Join-Path ([IO.Path]::GetTempPath()) "crai-six-domain-$runId"
New-Item -ItemType Directory -Path $temp -Force | Out-Null

function Invoke-CraiCommand {
    param([string]$Name,[string]$WorkingDirectory,[string[]]$Arguments)
    $index = $results.Count
    $outFile = Join-Path $temp "$index-out.txt"
    $errFile = Join-Path $temp "$index-err.txt"
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $exitCode = -1; $timedOut = $false; $errorText = $null
    try {
        $quoted = @($Arguments | ForEach-Object { '"' + $_.Replace('"','\"') + '"' })
        $proc = Start-Process -FilePath $cargo.Source -ArgumentList $quoted -WorkingDirectory $WorkingDirectory -PassThru -WindowStyle Hidden -RedirectStandardOutput $outFile -RedirectStandardError $errFile
        if (-not $proc.WaitForExit($CommandTimeoutSeconds * 1000)) {
            $timedOut = $true
            & taskkill.exe /PID $proc.Id /T /F 2>$null | Out-Null
            $proc.WaitForExit()
        } else { $exitCode = $proc.ExitCode }
    } catch { $errorText = $_.Exception.Message }
    $watch.Stop()
    $stdout = if (Test-Path $outFile) { Get-Content $outFile -Raw -ErrorAction SilentlyContinue } else { '' }
    $stderr = if (Test-Path $errFile) { Get-Content $errFile -Raw -ErrorAction SilentlyContinue } else { '' }
    $status = if ($timedOut) { 'TIMEOUT' } elseif ($errorText) { 'ERROR' } elseif ($exitCode -eq 0) { 'PASS' } else { 'FAIL' }
    $item = [pscustomobject]@{
        name=$Name; status=$status; exit_code=$exitCode; timed_out=$timedOut
        elapsed_seconds=[Math]::Round($watch.Elapsed.TotalSeconds,3)
        command=($cargo.Source+' '+($Arguments -join ' '))
        working_directory=$WorkingDirectory
        stdout_tail=(($stdout -split '\r?\n' | Select-Object -Last 50) -join [Environment]::NewLine)
        stderr_tail=(($stderr -split '\r?\n' | Select-Object -Last 50) -join [Environment]::NewLine)
        error=$errorText
    }
    $results.Add($item)
    Write-Host ("[{0}] {1} ({2:N1}s)" -f $status,$Name,$watch.Elapsed.TotalSeconds)
    return $item
}

try {
    Write-Host "CRAI six-domain acceptance: $runId"
    [void](Invoke-CraiCommand 'Backend Rust format' $RepositoryRoot @('fmt','--manifest-path',$manifest,'--all','--','--check'))
    [void](Invoke-CraiCommand 'Backend workspace tests' $RepositoryRoot @('test','--manifest-path',$manifest,'--locked','--workspace','--','--nocapture'))
    if (-not $SkipReleaseBuild) {
        [void](Invoke-CraiCommand 'Backend release build' $RepositoryRoot @('build','--manifest-path',$manifest,'--release','--locked'))
    }

    $game = [ordered]@{ status='NOT_REQUESTED'; project_path=$GameProjectPath; test_files=@(); missing_categories=@() }
    if ($RunGameE2E) {
        $files = @(Get-ChildItem -LiteralPath $GameProjectPath -Filter 'crai_e2e.rs' -File -Recurse -ErrorAction SilentlyContinue | Where-Object { $_.FullName -notmatch '[\\/](target|\.git|node_modules)[\\/]' })
        $required = @('crai_e2e_startup','crai_e2e_scene_spawn','crai_e2e_player_input','crai_e2e_gameplay_interaction','crai_e2e_multiplayer_session','crai_e2e_network_replication','crai_e2e_disconnect_reconnect','crai_e2e_deterministic_replay','crai_e2e_visual_qa')
        $source = ($files | ForEach-Object { Get-Content -LiteralPath $_.FullName -Raw }) -join [Environment]::NewLine
        $missing = @()
        foreach ($name in $required) {
            $pattern = '(?ms)#\s*\[(?:tokio::)?test\](?:\s*#\[[^\]]+\])*\s*(?:pub\s+)?(?:async\s+)?fn\s+'+[Regex]::Escape($name)+'\b'
            if (-not [Regex]::IsMatch($source,$pattern)) { $missing += $name }
        }
        $game.status = if ($files.Count -eq 0) { 'MISSING_TEST_TARGET' } elseif ($missing.Count -gt 0) { 'MISSING_COVERAGE' } else { 'STRUCTURE_PASS_PENDING_EXECUTION' }
        $game.test_files = @($files | ForEach-Object { $_.FullName })
        $game.missing_categories = $missing
        if ($game.status -eq 'STRUCTURE_PASS_PENDING_EXECUTION') {
            $run = Invoke-CraiCommand 'Project-owned Game E2E' $GameProjectPath @('test','--locked','--workspace','--test','crai_e2e','--','--nocapture')
            $game.status = $run.status
        }
        Write-Host "[GAME E2E] $($game.status)"
    }

    $failed = @($results | Where-Object { $_.status -ne 'PASS' })
    $overall = if ($failed.Count -gt 0 -or ($RunGameE2E -and $game.status -ne 'PASS')) { 'FAIL' } else { 'PASS' }
    $report = [ordered]@{
        schema_version=1; run_id=$runId; started_at_utc=$started.ToString('o')
        finished_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        repository_root=$RepositoryRoot; git_head=$null; overall_status=$overall; game_e2e=$game
        domain_status=[ordered]@{
            engineering_e2e=if ($overall -eq 'PASS') {'BACKEND_ACCEPTANCE_PASS'} else {'FAILED_OR_INCOMPLETE'}
            semantic_project_intelligence='INCLUDED_IN_BACKEND_TEST_SUITE_NOT_SEPARATELY_CERTIFIED'
            multi_agent_reliability='INCLUDED_IN_BACKEND_TEST_SUITE_NOT_SEPARATELY_CERTIFIED'
            self_repair_safety='INCLUDED_IN_BACKEND_TEST_SUITE_NOT_SEPARATELY_CERTIFIED'
            knowledge_reasoning_quality='INCLUDED_IN_BACKEND_TEST_SUITE_NOT_SEPARATELY_CERTIFIED'
            runtime_performance='NOT_MEASURED'
        }
        commands=@($results)
        limitations=@('Unit tests and release compilation do not prove production runtime behavior.','Domain inclusion is not an independent quality score.','Runtime throughput, tail latency, memory pressure and soak stability require separate workload tests.')
    }
    try { $head = & git -C $RepositoryRoot rev-parse HEAD 2>$null; if ($LASTEXITCODE -eq 0) { $report.git_head = [string]$head } } catch {}
    $dest=if ([IO.Path]::IsPathRooted($OutputPath)) { [IO.Path]::GetFullPath($OutputPath) } else { [IO.Path]::GetFullPath((Join-Path $RepositoryRoot $OutputPath)) }
    $dir=Split-Path -Parent $dest
    if (-not (Test-Path $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $report | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $dest -Encoding UTF8
    Write-Host "Overall: $overall"
    Write-Host "Report: $dest"
    if ($overall -ne 'PASS') { exit 2 }
}
finally {
    if (Test-Path $temp) { Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue }
}
