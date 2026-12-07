[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$GameProjectPath,
    [ValidateRange(60,7200)][int]$TimeoutSeconds = 1800,
    [string]$EvidencePath = 'target\crai-e2e-evidence.json',
    [string]$OutputPath = '.\artifacts\game-e2e-acceptance.json'
)

$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }
$root = [IO.Path]::GetFullPath($GameProjectPath)
if (-not (Test-Path -LiteralPath (Join-Path $root 'Cargo.toml') -PathType Leaf)) { throw "Game workspace Cargo.toml not found: $root" }
if (-not (Test-Path -LiteralPath (Join-Path $root 'Cargo.lock') -PathType Leaf)) { throw 'Game workspace Cargo.lock is required for reproducible E2E execution.' }

$testFiles = @(Get-ChildItem -LiteralPath $root -Filter 'crai_e2e.rs' -File -Recurse -ErrorAction Stop |
    Where-Object { $_.FullName -notmatch '[\\/](target|\.git|node_modules)[\\/]' })
if ($testFiles.Count -eq 0) { throw 'No project-owned tests/crai_e2e.rs integration target was found.' }

Add-Type -AssemblyName System.Drawing
$imageDiffSource = @'
using System;
using System.Drawing;
public static class CraiImageDiff {
    public static double MeasureDifferenceRatio(string actualPath, string baselinePath, int channelThreshold) {
        using (var actual = new Bitmap(actualPath))
        using (var baseline = new Bitmap(baselinePath)) {
            if (actual.Width != baseline.Width || actual.Height != baseline.Height)
                throw new InvalidOperationException("Actual and baseline screenshots have different dimensions.");
            long different = 0;
            long total = (long)actual.Width * actual.Height;
            for (int y = 0; y < actual.Height; y++) {
                for (int x = 0; x < actual.Width; x++) {
                    Color a = actual.GetPixel(x, y);
                    Color b = baseline.GetPixel(x, y);
                    if (Math.Abs(a.R - b.R) > channelThreshold ||
                        Math.Abs(a.G - b.G) > channelThreshold ||
                        Math.Abs(a.B - b.B) > channelThreshold)
                        different++;
                }
            }
            return total == 0 ? 1.0 : (double)different / total;
        }
    }
}
'@
Add-Type -TypeDefinition $imageDiffSource -ReferencedAssemblies ([System.Drawing.Bitmap].Assembly.Location)

$required = @(
    'crai_e2e_startup',
    'crai_e2e_scene_spawn',
    'crai_e2e_player_input',
    'crai_e2e_gameplay_interaction',
    'crai_e2e_multiplayer_session',
    'crai_e2e_network_replication',
    'crai_e2e_disconnect_reconnect',
    'crai_e2e_deterministic_replay',
    'crai_e2e_visual_qa'
)

$git = Get-Command git.exe -ErrorAction SilentlyContinue
$head = $null
if ($git) {
    $headOutput = & $git.Source -C $root rev-parse HEAD 2>$null
    if ($LASTEXITCODE -eq 0) { $head = ($headOutput | Select-Object -First 1).Trim() }
}

$temp = Join-Path ([IO.Path]::GetTempPath()) ("crai-game-e2e-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $temp -Force | Out-Null
$stdout = Join-Path $temp 'stdout.log'
$stderr = Join-Path $temp 'stderr.log'
$runId = [Guid]::NewGuid().ToString('N')
if ($head -notmatch '^(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})$') {
    throw 'A valid Game Project Git HEAD is required for evidence provenance.'
}
$previousRunId = $env:CRAI_GAME_E2E_RUN_ID
$previousGameHead = $env:CRAI_GAME_E2E_GIT_HEAD
$started = (Get-Date).ToUniversalTime()
$watch = [Diagnostics.Stopwatch]::StartNew()
$exitCode = -1
$timedOut = $false
$log = @()

try {
    $env:CRAI_GAME_E2E_RUN_ID = $runId
    $env:CRAI_GAME_E2E_GIT_HEAD = $head
    Push-Location $root
    try {
        $process = Start-Process -FilePath 'cargo.exe' -ArgumentList @('test','--locked','--workspace','--test','crai_e2e','--','--nocapture') -WorkingDirectory $root -NoNewWindow -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
            $timedOut = $true
            & taskkill.exe /PID $process.Id /T /F 2>$null | Out-Null
            $process.WaitForExit()
        }
        $process.Refresh()
        if (-not $timedOut) { $exitCode = $process.ExitCode }
    } finally {
        Pop-Location
        if ($null -eq $previousRunId) {
            Remove-Item Env:CRAI_GAME_E2E_RUN_ID -ErrorAction SilentlyContinue
        } else {
            $env:CRAI_GAME_E2E_RUN_ID = $previousRunId
        }
        if ($null -eq $previousGameHead) {
            Remove-Item Env:CRAI_GAME_E2E_GIT_HEAD -ErrorAction SilentlyContinue
        } else {
            $env:CRAI_GAME_E2E_GIT_HEAD = $previousGameHead
        }
    }

    $outText = if (Test-Path -LiteralPath $stdout) { Get-Content -LiteralPath $stdout -Raw } else { '' }
    $errText = if (Test-Path -LiteralPath $stderr) { Get-Content -LiteralPath $stderr -Raw } else { '' }
    $combined = $outText + [Environment]::NewLine + $errText
    $log = @($combined -split '\r?\n')

    $passed = @{}
    foreach ($line in $log) {
        if ($line -match '^test\s+(?:.*::)?(crai_e2e_[A-Za-z0-9_]+)\s+\.\.\.\s+ok\s*$') {
            $passed[$Matches[1]] = $true
        }
    }
    $coverage = @()
    foreach ($category in $required) {
        $matching = @($passed.Keys | Where-Object { $_ -eq $category -or $_.StartsWith($category + '_') })
        $coverage += [pscustomobject]@{ category=$category; passed=($matching.Count -gt 0); tests=$matching }
    }
    $missing = @($coverage | Where-Object { -not $_.passed } | ForEach-Object { $_.category })

    $evidenceFull = if ([IO.Path]::IsPathRooted($EvidencePath)) {
        [IO.Path]::GetFullPath($EvidencePath)
    } else {
        [IO.Path]::GetFullPath((Join-Path $root $EvidencePath))
    }
    $evidence = $null
    $evidenceErrors = [Collections.Generic.List[string]]::new()
    $visualComparisons = [Collections.Generic.List[object]]::new()
    $hashA = ''
    $hashB = ''

    if (Test-Path -LiteralPath $evidenceFull -PathType Leaf) {
        try { $evidence = Get-Content -LiteralPath $evidenceFull -Raw | ConvertFrom-Json }
        catch { $evidenceErrors.Add('Evidence JSON is invalid: ' + $_.Exception.Message) }
    } else {
        $evidenceErrors.Add('Required game E2E evidence JSON is missing: ' + $evidenceFull)
    }

    if ($evidence) {
        if ($evidence.schema_version -ne 1) { $evidenceErrors.Add('schema_version must be 1') }
        if ([string]::IsNullOrWhiteSpace([string]$evidence.run_id)) { $evidenceErrors.Add('run_id is required for evidence provenance') }
        $evidenceHead = [string]$evidence.git_head
        if ($evidenceHead -notmatch '^(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})$') {
            $evidenceErrors.Add('git_head must be a 40- or 64-character hexadecimal commit ID')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current Game Project HEAD')
        }
        if ([string]$evidence.run_id -ne $runId) {
            $evidenceErrors.Add('Evidence run_id does not match CRAI_GAME_E2E_RUN_ID for this execution')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 3
        test = 'project_owned_game_e2e'
        result = $status
        run_id = $runId
        evidence_run_id_matches_current_run = ($evidence -and [string]$evidence.run_id -eq $runId)
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                run_id = $evidence.run_id
                evidence_git_head = $evidence.git_head
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character commit hash')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current game project HEAD')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character hexadecimal commit ID')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current Game Project HEAD')
        }
        if ([string]$evidence.run_id -ne $runId) {
            $evidenceErrors.Add('Evidence run_id does not match CRAI_GAME_E2E_RUN_ID for this execution')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                run_id = $evidence.run_id
                evidence_git_head = $evidence.git_head
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character commit hash')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current game project HEAD')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character hexadecimal commit ID')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current Game Project HEAD')
        }
        if ([string]$evidence.run_id -ne $runId) {
            $evidenceErrors.Add('Evidence run_id does not match CRAI_GAME_E2E_RUN_ID for this execution')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 3
        test = 'project_owned_game_e2e'
        result = $status
        run_id = $runId
        evidence_run_id_matches_current_run = ($evidence -and [string]$evidence.run_id -eq $runId)
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                run_id = $evidence.run_id
                evidence_git_head = $evidence.git_head
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character commit hash')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current game project HEAD')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character hexadecimal commit ID')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current Game Project HEAD')
        }
        if ([string]$evidence.run_id -ne $runId) {
            $evidenceErrors.Add('Evidence run_id does not match CRAI_GAME_E2E_RUN_ID for this execution')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                run_id = $evidence.run_id
                evidence_git_head = $evidence.git_head
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character commit hash')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current game project HEAD')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) { throw 'A valid Game Project Git HEAD is required for evidence provenance.' }
$previousRunId = $env:CRAI_GAME_E2E_RUN_ID
$previousGameHead = $env:CRAI_GAME_E2E_GIT_HEAD
$started = (Get-Date).ToUniversalTime()
$watch = [Diagnostics.Stopwatch]::StartNew()
$exitCode = -1
$timedOut = $false
$log = @()

try {
    $env:CRAI_GAME_E2E_RUN_ID = $runId
    Push-Location $root
    try {
        $process = Start-Process -FilePath 'cargo.exe' -ArgumentList @('test','--locked','--workspace','--test','crai_e2e','--','--nocapture') -WorkingDirectory $root -NoNewWindow -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
            $timedOut = $true
            & taskkill.exe /PID $process.Id /T /F 2>$null | Out-Null
            $process.WaitForExit()
        }
        $process.Refresh()
        if (-not $timedOut) { $exitCode = $process.ExitCode }
    } finally {
        Pop-Location
        if ($null -eq $previousRunId) {
            Remove-Item Env:CRAI_GAME_E2E_RUN_ID -ErrorAction SilentlyContinue
        } else {
            $env:CRAI_GAME_E2E_RUN_ID = $previousRunId
        }
        if ($null -eq $previousGameHead) {
            Remove-Item Env:CRAI_GAME_E2E_GIT_HEAD -ErrorAction SilentlyContinue
        } else {
            $env:CRAI_GAME_E2E_GIT_HEAD = $previousGameHead
        }
    }

    $outText = if (Test-Path -LiteralPath $stdout) { Get-Content -LiteralPath $stdout -Raw } else { '' }
    $errText = if (Test-Path -LiteralPath $stderr) { Get-Content -LiteralPath $stderr -Raw } else { '' }
    $combined = $outText + [Environment]::NewLine + $errText
    $log = @($combined -split '\r?\n')

    $passed = @{}
    foreach ($line in $log) {
        if ($line -match '^test\s+(?:.*::)?(crai_e2e_[A-Za-z0-9_]+)\s+\.\.\.\s+ok\s*$') {
            $passed[$Matches[1]] = $true
        }
    }
    $coverage = @()
    foreach ($category in $required) {
        $matching = @($passed.Keys | Where-Object { $_ -eq $category -or $_.StartsWith($category + '_') })
        $coverage += [pscustomobject]@{ category=$category; passed=($matching.Count -gt 0); tests=$matching }
    }
    $missing = @($coverage | Where-Object { -not $_.passed } | ForEach-Object { $_.category })

    $evidenceFull = if ([IO.Path]::IsPathRooted($EvidencePath)) {
        [IO.Path]::GetFullPath($EvidencePath)
    } else {
        [IO.Path]::GetFullPath((Join-Path $root $EvidencePath))
    }
    $evidence = $null
    $evidenceErrors = [Collections.Generic.List[string]]::new()
    $visualComparisons = [Collections.Generic.List[object]]::new()
    $hashA = ''
    $hashB = ''

    if (Test-Path -LiteralPath $evidenceFull -PathType Leaf) {
        try { $evidence = Get-Content -LiteralPath $evidenceFull -Raw | ConvertFrom-Json }
        catch { $evidenceErrors.Add('Evidence JSON is invalid: ' + $_.Exception.Message) }
    } else {
        $evidenceErrors.Add('Required game E2E evidence JSON is missing: ' + $evidenceFull)
    }

    if ($evidence) {
        if ($evidence.schema_version -ne 1) { $evidenceErrors.Add('schema_version must be 1') }
        if ([string]::IsNullOrWhiteSpace([string]$evidence.run_id)) { $evidenceErrors.Add('run_id is required for evidence provenance') }
        $evidenceHead = [string]$evidence.git_head
        if ($evidenceHead -notmatch '^(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})$') {
            $evidenceErrors.Add('git_head must be a 40- or 64-character hexadecimal commit ID')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current Game Project HEAD')
        }
        if ([string]$evidence.run_id -ne $runId) {
            $evidenceErrors.Add('Evidence run_id does not match CRAI_GAME_E2E_RUN_ID for this execution')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 3
        test = 'project_owned_game_e2e'
        result = $status
        run_id = $runId
        evidence_run_id_matches_current_run = ($evidence -and [string]$evidence.run_id -eq $runId)
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                run_id = $evidence.run_id
                evidence_git_head = $evidence.git_head
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character commit hash')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current game project HEAD')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character hexadecimal commit ID')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current Game Project HEAD')
        }
        if ([string]$evidence.run_id -ne $runId) {
            $evidenceErrors.Add('Evidence run_id does not match CRAI_GAME_E2E_RUN_ID for this execution')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                run_id = $evidence.run_id
                evidence_git_head = $evidence.git_head
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character commit hash')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current game project HEAD')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character hexadecimal commit ID')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current Game Project HEAD')
        }
        if ([string]$evidence.run_id -ne $runId) {
            $evidenceErrors.Add('Evidence run_id does not match CRAI_GAME_E2E_RUN_ID for this execution')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 3
        test = 'project_owned_game_e2e'
        result = $status
        run_id = $runId
        evidence_run_id_matches_current_run = ($evidence -and [string]$evidence.run_id -eq $runId)
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                run_id = $evidence.run_id
                evidence_git_head = $evidence.git_head
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character commit hash')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current game project HEAD')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character hexadecimal commit ID')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current Game Project HEAD')
        }
        if ([string]$evidence.run_id -ne $runId) {
            $evidenceErrors.Add('Evidence run_id does not match CRAI_GAME_E2E_RUN_ID for this execution')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                run_id = $evidence.run_id
                evidence_git_head = $evidence.git_head
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $evidenceErrors.Add('git_head must be a 40- or 64-character commit hash')
        } elseif ($head -and $evidenceHead -ne $head) {
            $evidenceErrors.Add('Evidence git_head does not match the current game project HEAD')
        }
        if ($evidence.startup.ready -ne $true) { $evidenceErrors.Add('startup.ready must be true') }
        if ([int]$evidence.scene.spawned_entities -lt 1) { $evidenceErrors.Add('scene.spawned_entities must be at least 1') }
        if ([int]$evidence.gameplay.assertions_passed -lt 1 -or [int]$evidence.gameplay.assertions_failed -ne 0) {
            $evidenceErrors.Add('gameplay assertions must have passed>0 and failed=0')
        }
        if ([int]$evidence.multiplayer.peer_count -lt 2) { $evidenceErrors.Add('multiplayer.peer_count must be at least 2') }
        if ($evidence.multiplayer.replication_converged -ne $true) { $evidenceErrors.Add('multiplayer.replication_converged must be true') }
        if ($evidence.multiplayer.disconnect_reconnect_success -ne $true) { $evidenceErrors.Add('multiplayer.disconnect_reconnect_success must be true') }
        if ($evidence.replay.deterministic -ne $true) { $evidenceErrors.Add('replay.deterministic must be true') }
        if ([int]$evidence.replay.input_event_count -lt 1) { $evidenceErrors.Add('replay.input_event_count must be positive') }

        $hashA = [string]$evidence.replay.initial_state_sha256
        $hashB = [string]$evidence.replay.replayed_state_sha256
        if ($hashA -notmatch '^[0-9a-fA-F]{64}$' -or $hashB -notmatch '^[0-9a-fA-F]{64}$' -or $hashA -ne $hashB) {
            $evidenceErrors.Add('Replay state SHA-256 values must be valid and identical')
        }
        if ([int]$evidence.physics.assertions_passed -lt 1 -or [int]$evidence.physics.assertions_failed -ne 0) {
            $evidenceErrors.Add('physics assertions must have passed>0 and failed=0')
        }

        $screens = @($evidence.visual_qa.screenshots)
        if ($screens.Count -eq 0) { $evidenceErrors.Add('visual_qa.screenshots must contain at least one screenshot comparison') }

        foreach ($shot in $screens) {
            $resolvedActual = $null
            $resolvedBaseline = $null
            foreach ($field in @('actual_path','baseline_path')) {
                $relative = [string]$shot.$field
                if (-not $relative -or [IO.Path]::IsPathRooted($relative) -or $relative.Contains('..')) {
                    $evidenceErrors.Add("visual QA $field must be a safe project-relative path")
                    continue
                }
                $resolved = [IO.Path]::GetFullPath((Join-Path $root $relative))
                $rootPrefix = $root.TrimEnd([char]92) + [IO.Path]::DirectorySeparatorChar
                if (-not $resolved.StartsWith($rootPrefix,[StringComparison]::OrdinalIgnoreCase)) {
                    $evidenceErrors.Add("visual QA $field escapes the game project root")
                    continue
                }
                if (-not (Test-Path -LiteralPath $resolved -PathType Leaf)) {
                    $evidenceErrors.Add("visual QA file is missing: $relative")
                } elseif ((Get-Item -LiteralPath $resolved).Length -le 0) {
                    $evidenceErrors.Add("visual QA file is empty: $relative")
                }
                if ($field -eq 'actual_path') { $resolvedActual = $resolved } else { $resolvedBaseline = $resolved }
            }

            if (-not $resolvedActual -or -not $resolvedBaseline) { continue }
            if (-not (Test-Path -LiteralPath $resolvedActual -PathType Leaf) -or -not (Test-Path -LiteralPath $resolvedBaseline -PathType Leaf)) { continue }
            if ($null -eq $shot.max_pixel_difference_ratio) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio is required')
                continue
            }
            $limit = [double]$shot.max_pixel_difference_ratio
            if ($limit -lt 0 -or $limit -gt 1) {
                $evidenceErrors.Add('visual QA max_pixel_difference_ratio must be between 0 and 1')
                continue
            }
            try {
                $diff = [CraiImageDiff]::MeasureDifferenceRatio($resolvedActual,$resolvedBaseline,8)
                $visualComparisons.Add([pscustomobject]@{
                    actual_path = $shot.actual_path
                    baseline_path = $shot.baseline_path
                    measured_pixel_difference_ratio = $diff
                    maximum_allowed_ratio = $limit
                    passed = ($diff -le $limit)
                })
                if ($diff -gt $limit) { $evidenceErrors.Add("visual QA screenshot difference $diff exceeds maximum $limit") }
            } catch {
                $evidenceErrors.Add('visual QA image comparison failed: ' + $_.Exception.Message)
            }
        }
    }

    $status = if ($timedOut) { 'TIMEOUT' } elseif ($exitCode -ne 0) { 'FAIL' } elseif ($missing.Count -gt 0) { 'FAIL_COVERAGE' } elseif ($evidenceErrors.Count -gt 0) { 'FAIL_EVIDENCE' } else { 'PASS' }
    $report = [ordered]@{
        schema_version = 2
        test = 'project_owned_game_e2e'
        result = $status
        project_path = $root
        git_head = $head
        started_at_utc = $started.ToString('o')
        finished_at_utc = (Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds = [Math]::Round($watch.Elapsed.TotalSeconds,2)
        command = 'cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code = $exitCode
        timed_out = $timedOut
        harness_files = @($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count = $required.Count
        passed_category_count = @($coverage | Where-Object passed).Count
        missing_categories = $missing
        coverage = $coverage
        evidence_path = $evidenceFull
        evidence_validation_errors = $evidenceErrors.ToArray()
        visual_qa_comparisons = $visualComparisons.ToArray()
        evidence_summary = if ($evidence) {
            @{
                peer_count = $evidence.multiplayer.peer_count
                replication_converged = $evidence.multiplayer.replication_converged
                reconnect_success = $evidence.multiplayer.disconnect_reconnect_success
                replay_hash_match = ($hashA -eq $hashB)
                screenshot_comparisons = @($evidence.visual_qa.screenshots).Count
                physics_assertions_passed = $evidence.physics.assertions_passed
            }
        } else { $null }
        output_tail = @($log | Select-Object -Last 160)
        limitations = @(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Screenshot difference is computed from actual PNG/image bytes, not trusted from the evidence JSON.',
            'This runner does not generate or modify the game test harness.'
        )
    }

    $full = [IO.Path]::GetFullPath($OutputPath)
    $parent = Split-Path -Parent $full
    if ($parent) { New-Item -ItemType Directory -Path $parent -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($status -ne 'PASS') { throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full" }
    Write-Host "PASS: all $($required.Count) Game E2E categories and evidence checks passed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
