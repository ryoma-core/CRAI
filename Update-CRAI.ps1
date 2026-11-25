[CmdletBinding()]
param(
    [switch]$SkipUpdate,
    [switch]$SkipFrontendInstall
)

$ErrorActionPreference = 'Stop'
$RepoRoot = $PSScriptRoot
$LogDirectory = Join-Path $env:LOCALAPPDATA 'CRAI\logs'
New-Item -ItemType Directory -Path $LogDirectory -Force | Out-Null
$LogPath = Join-Path $LogDirectory ("Update-CRAI-{0}.log" -f (Get-Date -Format 'yyyyMMdd-HHmmss'))
$Results = New-Object System.Collections.Generic.List[object]
$TranscriptStarted = $false

function Invoke-Check {
    param(
        [string]$Name,
        [string]$Command,
        [string[]]$Arguments,
        [string]$WorkingDirectory
    )

    Write-Host ""
    Write-Host ("========== {0} ==========" -f $Name) -ForegroundColor Cyan
    $exitCode = 1
    Push-Location $WorkingDirectory
    try {
        & $Command @Arguments
        if ($null -ne $LASTEXITCODE) { $exitCode = [int]$LASTEXITCODE }
    }
    catch {
        Write-Host ("ERROR: {0}" -f $_.Exception.Message) -ForegroundColor Red
        $exitCode = 1
    }
    finally {
        Pop-Location
    }

    $status = if ($exitCode -eq 0) { 'PASS' } else { 'FAIL' }
    $Results.Add([pscustomobject]@{ Name = $Name; Status = $status; ExitCode = $exitCode })
    Write-Host ("{0}: {1} (exit {2})" -f $Name, $status, $exitCode) -ForegroundColor $(if ($exitCode -eq 0) { 'Green' } else { 'Red' })
    return $exitCode
}

try {
    Start-Transcript -Path $LogPath -Force | Out-Null
    $TranscriptStarted = $true

    $Git = (Get-Command git -ErrorAction Stop).Source
    $Cargo = (Get-Command cargo -ErrorAction Stop).Source
    $Npm = (Get-Command npm -ErrorAction Stop).Source

    $root = (& $Git -C $RepoRoot rev-parse --show-toplevel 2>$null)
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($root)) {
        throw "스크립트 위치가 Git 저장소가 아닙니다: $RepoRoot"
    }
    if (([IO.Path]::GetFullPath($root.Trim())) -ne ([IO.Path]::GetFullPath($RepoRoot))) {
        throw "스크립트는 CRAI 저장소 루트에 있어야 합니다."
    }

    $currentBranch = (& $Git -C $RepoRoot branch --show-current).Trim()
    if ($LASTEXITCODE -ne 0 -or $currentBranch -ne 'master') {
        throw "현재 브랜치가 master가 아닙니다. 현재 브랜치: $currentBranch"
    }

    $dirty = @(& $Git -C $RepoRoot status --porcelain)
    if ($LASTEXITCODE -ne 0) { throw "Git working tree 상태를 확인하지 못했습니다." }
    if ($dirty.Count -gt 0) {
        throw "Working tree에 변경 사항이 있습니다. 먼저 커밋하거나 별도 보관한 뒤 다시 실행하세요. 자동으로 덮어쓰지 않습니다."
    }

    if (-not $SkipUpdate) {
        Write-Host "Fetching origin/master..."
        & $Git -C $RepoRoot fetch origin master
        if ($LASTEXITCODE -ne 0) { throw "git fetch 실패" }

        & $Git -C $RepoRoot merge-base --is-ancestor HEAD origin/master
        if ($LASTEXITCODE -ne 0) {
            throw "Local master가 origin/master의 조상이 아닙니다. Diverged/ahead 상태이므로 자동 병합하지 않습니다."
        }

        & $Git -C $RepoRoot merge --ff-only origin/master
        if ($LASTEXITCODE -ne 0) { throw "Fast-forward update 실패" }
    }

    Write-Host ("Repository: {0}" -f $RepoRoot)
    Write-Host ("HEAD: {0}" -f ((& $Git -C $RepoRoot rev-parse --short HEAD).Trim()))

    Invoke-Check 'Backend Rust format' $Cargo @('fmt', '--manifest-path', 'backend/Cargo.toml', '--', '--check') $RepoRoot | Out-Null
    Invoke-Check 'Backend unit tests' $Cargo @('test', '--manifest-path', 'backend/Cargo.toml', '--locked') $RepoRoot | Out-Null
    Invoke-Check 'Backend release build' $Cargo @('build', '--manifest-path', 'backend/Cargo.toml', '--release', '--locked') $RepoRoot | Out-Null

    $PythonCommand = $null
    $PythonPrefix = @()
    if (Get-Command py -ErrorAction SilentlyContinue) {
        $PythonCommand = (Get-Command py).Source
        $PythonPrefix = @('-3')
    }
    elseif (Get-Command python3 -ErrorAction SilentlyContinue) {
        $PythonCommand = (Get-Command python3).Source
    }
    elseif (Get-Command python -ErrorAction SilentlyContinue) {
        $PythonCommand = (Get-Command python).Source
    }

    if ($PythonCommand) {
        Invoke-Check 'Asset Agent Python tests' $PythonCommand ($PythonPrefix + @('-m', 'unittest', 'discover', '-s', 'asset-agent/tests', '-v')) $RepoRoot | Out-Null
    }
    else {
        $Results.Add([pscustomobject]@{ Name = 'Asset Agent Python tests'; Status = 'SKIP'; ExitCode = -1 })
        Write-Warning 'Python interpreter not found. Asset Agent Python tests skipped.'
    }

    Invoke-Check 'Asset Agent Rust format' $Cargo @('fmt', '--manifest-path', 'asset-agent/Cargo.toml', '--', '--check') $RepoRoot | Out-Null
    Invoke-Check 'Asset Agent Rust tests' $Cargo @('test', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot | Out-Null
    Invoke-Check 'Asset Agent Rust check' $Cargo @('check', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot | Out-Null

    if (-not $SkipFrontendInstall) {
        Invoke-Check 'Frontend npm ci' $Npm @('ci', '--prefix', 'frontend') $RepoRoot | Out-Null
    }
    Invoke-Check 'Frontend lint' $Npm @('run', 'lint', '--prefix', 'frontend') $RepoRoot | Out-Null
    Invoke-Check 'Frontend production build' $Npm @('run', 'build', '--prefix', 'frontend') $RepoRoot | Out-Null

    Write-Host ""
    Write-Host "========== VALIDATION SUMMARY ==========" -ForegroundColor Cyan
    $Results | Format-Table -AutoSize
    $failed = @($Results | Where-Object { $_.Status -eq 'FAIL' }).Count
    $skipped = @($Results | Where-Object { $_.Status -eq 'SKIP' }).Count
    Write-Host ("Log: {0}" -f $LogPath)
    Write-Host ("Failed: {0}; Skipped: {1}" -f $failed, $skipped)

    if ($failed -gt 0) { exit 1 }
}
catch {
    Write-Host ("FATAL: {0}" -f $_.Exception.Message) -ForegroundColor Red
    Write-Host ("Log: {0}" -f $LogPath)
    exit 1
}
finally {
    if ($TranscriptStarted) {
        Stop-Transcript | Out-Null
    }
}
