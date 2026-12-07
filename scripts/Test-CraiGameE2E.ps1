[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$GameProjectPath,
    [ValidateRange(60,7200)][int]$TimeoutSeconds = 1800,
    [string]$OutputPath = '.\\artifacts\\game-e2e-acceptance.json'
)

$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }
$root=[IO.Path]::GetFullPath($GameProjectPath)
if (-not (Test-Path -LiteralPath (Join-Path $root 'Cargo.toml') -PathType Leaf)) { throw "Game workspace Cargo.toml not found: $root" }
if (-not (Test-Path -LiteralPath (Join-Path $root 'Cargo.lock') -PathType Leaf)) { throw 'Game workspace Cargo.lock is required for reproducible E2E execution.' }
$testFiles=@(Get-ChildItem -LiteralPath $root -Filter 'crai_e2e.rs' -File -Recurse -ErrorAction Stop | Where-Object { $_.FullName -notmatch '[\\/](target|\.git|node_modules)[\\/]' })
if ($testFiles.Count -eq 0) { throw 'No project-owned tests/crai_e2e.rs integration target was found.' }

$required=@(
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
$git=Get-Command git.exe -ErrorAction SilentlyContinue
$head=$null
if ($git) {
    $headOutput=& $git.Source -C $root rev-parse HEAD 2>$null
    if ($LASTEXITCODE -eq 0) { $head=($headOutput | Select-Object -First 1).Trim() }
}
$temp=Join-Path ([IO.Path]::GetTempPath()) ("crai-game-e2e-"+[Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $temp -Force | Out-Null
$stdout=Join-Path $temp 'stdout.log'
$stderr=Join-Path $temp 'stderr.log'
$started=(Get-Date).ToUniversalTime()
$watch=[Diagnostics.Stopwatch]::StartNew()
$exitCode=-1
$timedOut=$false
$log=@()
try {
    Push-Location $root
    try {
        $process=Start-Process -FilePath 'cargo.exe' -ArgumentList @('test','--locked','--workspace','--test','crai_e2e','--','--nocapture') -WorkingDirectory $root -NoNewWindow -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        if (-not $process.WaitForExit($TimeoutSeconds*1000)) {
            $timedOut=$true
            & taskkill.exe /PID $process.Id /T /F 2>$null | Out-Null
            $process.WaitForExit()
        }
        $process.Refresh()
        if (-not $timedOut) { $exitCode=$process.ExitCode }
    } finally { Pop-Location }
    $outText=if(Test-Path -LiteralPath $stdout){Get-Content -LiteralPath $stdout -Raw}else{''}
    $errText=if(Test-Path -LiteralPath $stderr){Get-Content -LiteralPath $stderr -Raw}else{''}
    $combined=$outText+[Environment]::NewLine+$errText
    $log=@($combined -split '\r?\n')
    $passed=@{}
    foreach ($line in $log) {
        if ($line -match '^test\s+(?:.*::)?(crai_e2e_[A-Za-z0-9_]+)\s+\.\.\.\s+ok\s*$') {
            $passed[$Matches[1]]=$true
        }
    }
    $coverage=@()
    foreach ($category in $required) {
        $matching=@($passed.Keys | Where-Object { $_ -eq $category -or $_.StartsWith($category+'_') })
        $coverage += [pscustomobject]@{category=$category;passed=($matching.Count -gt 0);tests=$matching}
    }
    $missing=@($coverage | Where-Object { -not $_.passed } | ForEach-Object { $_.category })
    $status=if($timedOut){'TIMEOUT'}elseif($exitCode -ne 0){'FAIL'}elseif($missing.Count -gt 0){'FAIL_COVERAGE'}else{'PASS'}
    $report=[ordered]@{
        schema_version=1
        test='project_owned_game_e2e'
        result=$status
        project_path=$root
        git_head=$head
        started_at_utc=$started.ToString('o')
        finished_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds=[Math]::Round($watch.Elapsed.TotalSeconds,2)
        command='cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code=$exitCode
        timed_out=$timedOut
        harness_files=@($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count=$required.Count
        passed_category_count=@($coverage | Where-Object passed).Count
        missing_categories=$missing
        coverage=$coverage
        output_tail=@($log | Select-Object -Last 160)
        limitations=@(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Inspect replay state hashes, screenshot diffs, peer topology, replication evidence, and physics assertions before accepting their quality.',
            'This runner does not generate or modify the game test harness.'
        )
    }
    $full=[IO.Path]::GetFullPath($OutputPath)
    $parent=Split-Path -Parent $full
    if($parent){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
    $report|ConvertTo-Json -Depth 12|Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report|ConvertTo-Json -Depth 12)
    if($status -ne 'PASS'){throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full"}
    Write-Host "PASS: all $($required.Count) Game E2E categories executed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
) {
            $passed[$Matches[1]]=$true
        }
    }
    $coverage=@()
    foreach ($category in $required) {
        $matching=@($passed.Keys | Where-Object { $_ -eq $category -or $_.StartsWith($category+'_') })
        $coverage += [pscustomobject]@{category=$category;passed=($matching.Count -gt 0);tests=$matching}
    }
    $missing=@($coverage | Where-Object { -not $_.passed } | ForEach-Object { $_.category })
    $status=if($timedOut){'TIMEOUT'}elseif($exitCode -ne 0){'FAIL'}elseif($missing.Count -gt 0){'FAIL_COVERAGE'}else{'PASS'}
    $report=[ordered]@{
        schema_version=1
        test='project_owned_game_e2e'
        result=$status
        project_path=$root
        git_head=$head
        started_at_utc=$started.ToString('o')
        finished_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        elapsed_seconds=[Math]::Round($watch.Elapsed.TotalSeconds,2)
        command='cargo test --locked --workspace --test crai_e2e -- --nocapture'
        exit_code=$exitCode
        timed_out=$timedOut
        harness_files=@($testFiles | ForEach-Object { $_.FullName.Substring($root.TrimEnd([char]92).Length + 1) })
        required_category_count=$required.Count
        passed_category_count=@($coverage | Where-Object passed).Count
        missing_categories=$missing
        coverage=$coverage
        output_tail=@($log | Select-Object -Last 160)
        limitations=@(
            'A passing cargo test run proves only the assertions implemented by the project-owned harness.',
            'Inspect replay state hashes, screenshot diffs, peer topology, replication evidence, and physics assertions before accepting their quality.',
            'This runner does not generate or modify the game test harness.'
        )
    }
    $full=[IO.Path]::GetFullPath($OutputPath)
    $parent=Split-Path -Parent $full
    if($parent){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
    $report|ConvertTo-Json -Depth 12|Set-Content -LiteralPath $full -Encoding UTF8
    Write-Output ($report|ConvertTo-Json -Depth 12)
    if($status -ne 'PASS'){throw "Game E2E acceptance did not pass: $status. Missing categories: $($missing -join ', '). Report: $full"}
    Write-Host "PASS: all $($required.Count) Game E2E categories executed. Report: $full"
}
finally {
    $watch.Stop()
    Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue
}
