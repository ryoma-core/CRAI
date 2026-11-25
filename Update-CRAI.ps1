[CmdletBinding()]
param(
    [switch]$SkipUpdate,
    [switch]$SkipFrontendInstall
)

$InitialScriptHash = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash
$ErrorActionPreference = 'Stop'
$RepoRoot = $PSScriptRoot
$LogDirectory = Join-Path $env:LOCALAPPDATA 'CRAI\logs'
New-Item -ItemType Directory -Path $LogDirectory -Force 
$LogPath = Join-Path $LogDirectory ("Update-CRAI-{0}.log" -f (Get-Date -Format 'yyyyMMdd-HHmmss'))
$DiagnosticsLogPath = [System.IO.Path]::ChangeExtension($LogPath, '.diagnostics.txt')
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
    $checkId = [Guid]::NewGuid().ToString('N')
    $stdoutPath = Join-Path $LogDirectory ("check-{0}.stdout.tmp" -f $checkId)
    $stderrPath = Join-Path $LogDirectory ("check-{0}.stderr.tmp" -f $checkId)

    # Start-Process accepts native executables, not PowerShell script shims such as
    # npm.ps1. Run those through the current Windows PowerShell host while keeping
    # stdout/stderr redirected to files outside the PowerShell error pipeline.
    $processCommand = $Command
    $processArguments = @($Arguments)
    if ([IO.Path]::GetExtension($Command) -ieq '.ps1') {
        $processCommand = Join-Path $PSHOME 'powershell.exe'
        $quotedScriptPath = '"' + $Command.Replace('"', '\"') + '"'
        $processArguments = @(
            '-NoLogo',
            '-NoProfile',
            '-NonInteractive',
            '-ExecutionPolicy',
            'Bypass',
            '-File',
            $quotedScriptPath
        ) + $Arguments
    }
    $argumentText = $processArguments -join ' '

    Add-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value @(
        ""
        ("[{0}] {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Name)
        ("Working directory: {0}" -f $WorkingDirectory)
        ("Command: {0} {1}" -f $processCommand, $argumentText)
        ("Original command: {0} {1}" -f $Command, ($Arguments -join ' '))
        ("stdout: {0}" -f $stdoutPath)
        ("stderr: {0}" -f $stderrPath)
    )

    try {
        $process = Start-Process -FilePath $processCommand -ArgumentList $argumentText -WorkingDirectory $WorkingDirectory -NoNewWindow -Wait -PassThru -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath
        $exitCode = [int]$process.ExitCode
    }
    catch {
        $_ | Out-String | Add-Content -LiteralPath $stderrPath -Encoding UTF8
        $exitCode = 1
    }

    foreach ($stream in @(
        @{ Name = 'STDOUT'; Path = $stdoutPath },
        @{ Name = 'STDERR'; Path = $stderrPath }
    )) {
        if (Test-Path -LiteralPath $stream.Path) {
            $streamOutput = Get-Content -LiteralPath $stream.Path -Raw
            Add-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value ("--- {0} ---" -f $stream.Name)
            if (-not [string]::IsNullOrEmpty($streamOutput)) {
                Add-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value $streamOutput
            }
            Remove-Item -LiteralPath $stream.Path -Force
        }
    }

    $status = if ($exitCode -eq 0) { 'PASS' } else { 'FAIL' }
    $Results.Add([pscustomobject]@{ Name = $Name; Status = $status; ExitCode = $exitCode })
    Add-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value ("Result: {0} (exit {1})" -f $status, $exitCode)
    Write-Host ("{0}: {1} (exit {2})" -f $Name, $status, $exitCode) -ForegroundColor $(if ($exitCode -eq 0) { 'Green' } else { 'Red' })
}
try {
    Start-Transcript -Path $LogPath -Force
    $TranscriptStarted = $true
    Set-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value ("CRAI validation diagnostics | {0}" -f (Get-Date -Format o))

    $Git = (Get-Command git -ErrorAction Stop).Source
    $Cargo = (Get-Command cargo -ErrorAction Stop).Source
    $Npm = (Get-Command npm -ErrorAction Stop).Source

    $root = (& $Git -C $RepoRoot rev-parse --show-toplevel 2>$null)
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($root)) {
        throw "Script directory is not a Git repository: $RepoRoot"
    }
    if (([IO.Path]::GetFullPath($root.Trim())) -ne ([IO.Path]::GetFullPath($RepoRoot))) {
        throw "Run this script from the CRAI repository root."
    }

    $currentBranch = (& $Git -C $RepoRoot branch --show-current).Trim()
    if ($LASTEXITCODE -ne 0 -or $currentBranch -ne 'master') {
        throw "Current branch must be master. Current branch: $currentBranch"
    }

    if (-not $SkipUpdate) {
        Write-Host "Fetching origin/master..."
        & $Git -C $RepoRoot fetch origin master
        if ($LASTEXITCODE -ne 0) { throw "git fetch failed" }
    }

    $dirty = @(& $Git -C $RepoRoot status --porcelain)
    if ($LASTEXITCODE -ne 0) { throw "Could not inspect Git working tree." }
    $unexpectedChanges = @()
    foreach ($entry in $dirty) {
        if ($entry.Length -lt 4) {
            $unexpectedChanges += $entry
            continue
        }
        $changedPath = $entry.Substring(3).Trim('"')
        if ($changedPath -notin @('backend/Cargo.lock', 'asset-agent/Cargo.lock')) {
            $unexpectedChanges += $entry
        }
    }
    if ($unexpectedChanges.Count -gt 0) {
        $details = $unexpectedChanges -join [Environment]::NewLine
        throw ("Uncommitted source changes detected. Preserve or commit them before running validation:" + [Environment]::NewLine + $details)
    }
    if ($dirty.Count -gt 0) {
        Write-Warning "Cargo.lock changes detected. They will be preserved; the updater will not reset or clean them."
    }

    if (-not $SkipUpdate) {
        & $Git -C $RepoRoot merge-base --is-ancestor HEAD origin/master
        if ($LASTEXITCODE -ne 0) {
            throw "Local master is not an ancestor of origin/master. Refusing to merge divergent history."
        }

        & $Git -C $RepoRoot merge --ff-only origin/master
        if ($LASTEXITCODE -ne 0) { throw "Fast-forward update failed. Local changes were not discarded." }

        # The running PowerShell process has already loaded this script. If the
        # updater itself changed during the fast-forward, restart it so validation
        # uses the newly checked-out implementation rather than stale in-memory code.
        $UpdatedScriptHash = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash
        if ($UpdatedScriptHash -ne $InitialScriptHash) {
            Write-Host "Updater changed during self-update. Restarting with the updated script..." -ForegroundColor Yellow
            if ($TranscriptStarted) {
                Stop-Transcript | Out-Null
                $TranscriptStarted = $false
            }

            $restartArguments = '-NoLogo -NoProfile -ExecutionPolicy Bypass -File "' + $PSCommandPath + '"'
            if ($SkipUpdate) { $restartArguments += ' -SkipUpdate' }
            if ($SkipFrontendInstall) { $restartArguments += ' -SkipFrontendInstall' }
            $restartProcess = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList $restartArguments -NoNewWindow -Wait -PassThru
            exit [int]$restartProcess.ExitCode
        }
    }

    Write-Host ("Repository: {0}" -f $RepoRoot)
    Write-Host ("HEAD: {0}" -f ((& $Git -C $RepoRoot rev-parse --short HEAD).Trim()))

    # Normalize Rust formatting before validation. Only formatter-produced .rs
    # changes are staged, committed, and pushed; pre-existing source changes were
    # rejected by the clean-tree guard above.
    Invoke-Check 'Backend Rust format apply' $Cargo @('fmt', '--manifest-path', 'backend/Cargo.toml') $RepoRoot
    Invoke-Check 'Asset Agent Rust format apply' $Cargo @('fmt', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot

    $formatPaths = @(& $Git -C $RepoRoot diff --name-only -- backend asset-agent 2>$null | Where-Object { $_ -match '\.rs
    # Ask Cargo to resolve the existing cache offline before enforcing --locked.
    # This never deletes the lockfile; if the local registry cache is incomplete,
    # the refresh fails explicitly and the original lockfile remains available.
    Invoke-Check 'Backend dependency lockfile refresh' $Cargo @('check', '--manifest-path', 'backend/Cargo.toml', '--offline') $RepoRoot
    Invoke-Check 'Backend unit tests' $Cargo @('test', '--manifest-path', 'backend/Cargo.toml', '--locked') $RepoRoot
    Invoke-Check 'Backend release build' $Cargo @('build', '--manifest-path', 'backend/Cargo.toml', '--release', '--locked') $RepoRoot 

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
        Invoke-Check 'Asset Agent Python tests' $PythonCommand ($PythonPrefix + @('-m', 'unittest', 'discover', '-s', 'asset-agent/tests', '-v')) $RepoRoot 
    }
    else {
        $Results.Add([pscustomobject]@{ Name = 'Asset Agent Python tests'; Status = 'SKIP'; ExitCode = -1 })
        Write-Warning 'Python interpreter not found. Asset Agent Python tests skipped.'
    }

    Invoke-Check 'Asset Agent Rust format' $Cargo @('fmt', '--manifest-path', 'asset-agent/Cargo.toml', '--', '--check') $RepoRoot 
    Invoke-Check 'Asset Agent Rust tests' $Cargo @('test', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot 
    Invoke-Check 'Asset Agent Rust check' $Cargo @('check', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot 

    if (-not $SkipFrontendInstall) {
        Invoke-Check 'Frontend npm ci' $Npm @('ci', '--prefix', 'frontend') $RepoRoot 
    }
    Invoke-Check 'Frontend lint' $Npm @('run', 'lint', '--prefix', 'frontend') $RepoRoot 
    Invoke-Check 'Frontend production build' $Npm @('run', 'build', '--prefix', 'frontend') $RepoRoot 

    Write-Host ""
    Write-Host "========== VALIDATION SUMMARY ==========" -ForegroundColor Cyan
    $Results | Format-Table -AutoSize
    $failed = @($Results | Where-Object { $_.Status -eq 'FAIL' }).Count
    $skipped = @($Results | Where-Object { $_.Status -eq 'SKIP' }).Count
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)
    Write-Host ("Failed: {0}; Skipped: {1}" -f $failed, $skipped)

    if ($failed -gt 0) { exit 1 }
}
catch {
    Write-Host ("FATAL: {0}" -f $_.Exception.Message) -ForegroundColor Red
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)
    exit 1
}
finally {
    if ($TranscriptStarted) {
        Stop-Transcript 
    }
}
 })
    if ($formatPaths.Count -gt 0) {
        & $Git -C $RepoRoot add -- $formatPaths
        if ($LASTEXITCODE -ne 0) { throw "Could not stage Rust formatter output." }

        $stagedPaths = @(& $Git -C $RepoRoot diff --cached --name-only)
        $invalidStagedPaths = @($stagedPaths | Where-Object { $_ -notmatch '^(backend|asset-agent)/.*\.rs
    # Ask Cargo to resolve the existing cache offline before enforcing --locked.
    # This never deletes the lockfile; if the local registry cache is incomplete,
    # the refresh fails explicitly and the original lockfile remains available.
    Invoke-Check 'Backend dependency lockfile refresh' $Cargo @('check', '--manifest-path', 'backend/Cargo.toml', '--offline') $RepoRoot
    Invoke-Check 'Backend unit tests' $Cargo @('test', '--manifest-path', 'backend/Cargo.toml', '--locked') $RepoRoot
    Invoke-Check 'Backend release build' $Cargo @('build', '--manifest-path', 'backend/Cargo.toml', '--release', '--locked') $RepoRoot 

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
        Invoke-Check 'Asset Agent Python tests' $PythonCommand ($PythonPrefix + @('-m', 'unittest', 'discover', '-s', 'asset-agent/tests', '-v')) $RepoRoot 
    }
    else {
        $Results.Add([pscustomobject]@{ Name = 'Asset Agent Python tests'; Status = 'SKIP'; ExitCode = -1 })
        Write-Warning 'Python interpreter not found. Asset Agent Python tests skipped.'
    }

    Invoke-Check 'Asset Agent Rust format' $Cargo @('fmt', '--manifest-path', 'asset-agent/Cargo.toml', '--', '--check') $RepoRoot 
    Invoke-Check 'Asset Agent Rust tests' $Cargo @('test', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot 
    Invoke-Check 'Asset Agent Rust check' $Cargo @('check', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot 

    if (-not $SkipFrontendInstall) {
        Invoke-Check 'Frontend npm ci' $Npm @('ci', '--prefix', 'frontend') $RepoRoot 
    }
    Invoke-Check 'Frontend lint' $Npm @('run', 'lint', '--prefix', 'frontend') $RepoRoot 
    Invoke-Check 'Frontend production build' $Npm @('run', 'build', '--prefix', 'frontend') $RepoRoot 

    Write-Host ""
    Write-Host "========== VALIDATION SUMMARY ==========" -ForegroundColor Cyan
    $Results | Format-Table -AutoSize
    $failed = @($Results | Where-Object { $_.Status -eq 'FAIL' }).Count
    $skipped = @($Results | Where-Object { $_.Status -eq 'SKIP' }).Count
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)
    Write-Host ("Failed: {0}; Skipped: {1}" -f $failed, $skipped)

    if ($failed -gt 0) { exit 1 }
}
catch {
    Write-Host ("FATAL: {0}" -f $_.Exception.Message) -ForegroundColor Red
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)
    exit 1
}
finally {
    if ($TranscriptStarted) {
        Stop-Transcript 
    }
}
 })
        if ($invalidStagedPaths.Count -gt 0) {
            throw ("Refusing to commit non-format files: " + ($invalidStagedPaths -join ', '))
        }

        Invoke-Check 'Commit Rust formatting' $Git @('commit', '-m', 'style: format Rust sources [skip ci]') $RepoRoot
        Invoke-Check 'Push Rust formatting commit' $Git @('push', 'origin', 'master') $RepoRoot
    }
    else {
        Write-Host "Rust sources are already formatted."
    }

    Invoke-Check 'Backend Rust format' $Cargo @('fmt', '--manifest-path', 'backend/Cargo.toml', '--', '--check') $RepoRoot

    # Cargo.lock may legitimately lag behind Cargo.toml after dependency changes.
    # Ask Cargo to resolve the existing cache offline before enforcing --locked.
    # This never deletes the lockfile; if the local registry cache is incomplete,
    # the refresh fails explicitly and the original lockfile remains available.
    Invoke-Check 'Backend dependency lockfile refresh' $Cargo @('check', '--manifest-path', 'backend/Cargo.toml', '--offline') $RepoRoot
    Invoke-Check 'Backend unit tests' $Cargo @('test', '--manifest-path', 'backend/Cargo.toml', '--locked') $RepoRoot
    Invoke-Check 'Backend release build' $Cargo @('build', '--manifest-path', 'backend/Cargo.toml', '--release', '--locked') $RepoRoot 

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
        Invoke-Check 'Asset Agent Python tests' $PythonCommand ($PythonPrefix + @('-m', 'unittest', 'discover', '-s', 'asset-agent/tests', '-v')) $RepoRoot 
    }
    else {
        $Results.Add([pscustomobject]@{ Name = 'Asset Agent Python tests'; Status = 'SKIP'; ExitCode = -1 })
        Write-Warning 'Python interpreter not found. Asset Agent Python tests skipped.'
    }

    Invoke-Check 'Asset Agent Rust format' $Cargo @('fmt', '--manifest-path', 'asset-agent/Cargo.toml', '--', '--check') $RepoRoot 
    Invoke-Check 'Asset Agent Rust tests' $Cargo @('test', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot 
    Invoke-Check 'Asset Agent Rust check' $Cargo @('check', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot 

    if (-not $SkipFrontendInstall) {
        Invoke-Check 'Frontend npm ci' $Npm @('ci', '--prefix', 'frontend') $RepoRoot 
    }
    Invoke-Check 'Frontend lint' $Npm @('run', 'lint', '--prefix', 'frontend') $RepoRoot 
    Invoke-Check 'Frontend production build' $Npm @('run', 'build', '--prefix', 'frontend') $RepoRoot 

    Write-Host ""
    Write-Host "========== VALIDATION SUMMARY ==========" -ForegroundColor Cyan
    $Results | Format-Table -AutoSize
    $failed = @($Results | Where-Object { $_.Status -eq 'FAIL' }).Count
    $skipped = @($Results | Where-Object { $_.Status -eq 'SKIP' }).Count
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)
    Write-Host ("Failed: {0}; Skipped: {1}" -f $failed, $skipped)

    if ($failed -gt 0) { exit 1 }
}
catch {
    Write-Host ("FATAL: {0}" -f $_.Exception.Message) -ForegroundColor Red
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)
    exit 1
}
finally {
    if ($TranscriptStarted) {
        Stop-Transcript 
    }
}
