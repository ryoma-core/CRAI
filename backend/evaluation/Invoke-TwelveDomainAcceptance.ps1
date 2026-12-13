[CmdletBinding()]
param(
    [string]$RepositoryRoot = (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)),
    [ValidateRange(30,7200)][int]$CommandTimeoutSeconds = 1800,
    [string]$OutputPath = ".\artifacts\twelve-domain-acceptance.json",
    [switch]$InstallFrontendDependencies,
    [switch]$Full,
    [string]$GameProjectPath,
    [switch]$RunAppContainerProbe,
    [switch]$RunAppContainerSupervisorLifecycle,
    [switch]$RunAssetAgentLifecycle,
    [switch]$RunAssetPipelineE2E,
    [switch]$ConfirmAssetPipelineExecution,
    [switch]$RunBrowserE2E,
    [switch]$RunWorkspaceWriteBrowserE2E,
    [switch]$ConfirmDisposableWorkspace,
    [string]$WorkspaceProjectId,
    [string]$WorkspaceTestFilePath,
    [string]$TraceProjectId,
    [switch]$RunAssetStudioE2E,
    [switch]$RunCrossSystemLedgerE2E,
    [string]$AssetProjectId,
    [string]$BackendBaseUrl = 'http://127.0.0.1:1869',
    [ValidateRange(1,65535)][int]$BrowserDevToolsPort = 9222,
    [switch]$RunRuntimeSoak,
    [switch]$RunRuntimeTelemetry,
    [switch]$RunRuntimeFailoverContinuity,
    [switch]$RunRuntimeMemoryPressure,
    [string]$RuntimeQueriesFile,
    [string]$RuntimeModelId,
    [string]$RuntimeBaseUrl = 'http://127.0.0.1:8081',
    [string]$RuntimeCacheTypeK,
    [string]$RuntimeCacheTypeV,
    [switch]$RunKnowledgeRetrievalEvaluation,
    [string]$KnowledgeEvaluationCasesFile,
    [ValidateRange(1,10)][int]$KnowledgeEvaluationRepeatCount = 3,
    [switch]$RunCognitiveMemorySnapshotEvaluation,
    [string]$CognitiveMemoryBaselineSnapshot,
    [switch]$RunAgentArbitrationEvaluation,
    [string]$ArbitrationProjectId,
    [ValidateRange(0.0,1.0)][double]$CognitiveMemoryMinimumRetentionRatio = 0.95,
    [ValidateRange(0,1048576)][int]$RuntimeExpectedContextTokens = 0,
    [ValidateRange(-1,1000)][int]$RuntimeExpectedGpuLayers = -1,
    [ValidateRange(16,2048)][int]$RuntimeMemoryPressureMiB = 256,
    [string]$RuntimeBackendBaseUrl = 'http://127.0.0.1:1869',
    [ValidateRange(1,16)][int]$RuntimeSoakConcurrency = 4,
    [ValidateRange(10,3600)][int]$RuntimeSoakDurationSeconds = 300,
    [int]$RuntimeProcessId = 0
)
$ErrorActionPreference = 'Stop'
$ControlToken = $env:CRAI_CONTROL_TOKEN
if ($Full) {
    if (-not $RunRuntimeMemoryPressure) {
        throw '-Full also requires explicit -RunRuntimeMemoryPressure because it allocates bounded host RAM while exercising live inference.'
    }
    if (-not $RunAssetPipelineE2E -or -not $ConfirmAssetPipelineExecution) {
        throw '-Full requires -RunAssetPipelineE2E -ConfirmAssetPipelineExecution to run a real Blender-to-Bevy job in a disposable Asset Project.'
    }
    if (-not $RunWorkspaceWriteBrowserE2E -or -not $ConfirmDisposableWorkspace) {
        throw '-Full requires -RunWorkspaceWriteBrowserE2E -ConfirmDisposableWorkspace for the disposable workspace write probe.'
    }
    $RunAppContainerProbe = $true
    $RunAppContainerSupervisorLifecycle = $true
    $RunAssetAgentLifecycle = $true
    $RunBrowserE2E = $true
    $RunAssetStudioE2E = $true
    $RunCrossSystemLedgerE2E = $true
    if (-not $TraceProjectId) { $TraceProjectId = $WorkspaceProjectId }
    $RunRuntimeSoak = $true
    $RunRuntimeTelemetry = $true
    $RunRuntimeFailoverContinuity = $true
}
$RepositoryRoot = [IO.Path]::GetFullPath($RepositoryRoot)
$backendManifest = Join-Path $RepositoryRoot 'backend\Cargo.toml'
$assetManifest = Join-Path $RepositoryRoot 'asset-agent\Cargo.toml'
$gameSdkManifest = Join-Path $RepositoryRoot 'game-e2e-sdk\Cargo.toml'
$frontendRoot = Join-Path $RepositoryRoot 'frontend'
foreach ($required in @($backendManifest,$assetManifest,$gameSdkManifest,(Join-Path $frontendRoot 'package.json'))) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) { throw "Required project file missing: $required" }
}
if ($GameProjectPath) {
    $GameProjectPath = [IO.Path]::GetFullPath($GameProjectPath)
    if (-not (Test-Path -LiteralPath (Join-Path $GameProjectPath 'Cargo.toml') -PathType Leaf)) { throw "Game workspace Cargo.toml missing: $GameProjectPath" }
}
if (($RunAssetAgentLifecycle -or $RunAssetPipelineE2E -or $RunAssetStudioE2E) -and -not $AssetProjectId) {
    throw '-RunAssetAgentLifecycle, -RunAssetPipelineE2E, and -RunAssetStudioE2E require -AssetProjectId.'
}
if (($RunAssetAgentLifecycle -or $RunAssetPipelineE2E) -and -not $ControlToken) {
    throw 'Asset Agent lifecycle and Asset Pipeline E2E require CRAI_CONTROL_TOKEN in the process environment.'
}
if ($RunAssetPipelineE2E -and -not $ConfirmAssetPipelineExecution) {
    throw '-RunAssetPipelineE2E is state-changing; supply -ConfirmAssetPipelineExecution only for a disposable Asset Project.'
}
if ($RunWorkspaceWriteBrowserE2E) {
    if (-not $ConfirmDisposableWorkspace) { throw '-RunWorkspaceWriteBrowserE2E requires -ConfirmDisposableWorkspace.' }
    if (-not $WorkspaceProjectId -or -not $WorkspaceTestFilePath) { throw '-RunWorkspaceWriteBrowserE2E requires -WorkspaceProjectId and -WorkspaceTestFilePath.' }
}
if ($RunBrowserE2E -and -not $TraceProjectId) {
    throw '-RunBrowserE2E requires -TraceProjectId so the browser test verifies a real project trace rather than only the React mount.'
}
if ($RunCrossSystemLedgerE2E) {
    if (-not $ConfirmDisposableWorkspace -or -not $WorkspaceProjectId) {
        throw '-RunCrossSystemLedgerE2E requires -ConfirmDisposableWorkspace and -WorkspaceProjectId because it appends immutable events.'
    }
    if (-not $ControlToken) { throw '-RunCrossSystemLedgerE2E requires CRAI_CONTROL_TOKEN.' }
}
if ($RunKnowledgeRetrievalEvaluation) {
    if (-not $KnowledgeEvaluationCasesFile) { throw '-RunKnowledgeRetrievalEvaluation requires -KnowledgeEvaluationCasesFile.' }
    $KnowledgeEvaluationCasesFile = [IO.Path]::GetFullPath($KnowledgeEvaluationCasesFile)
    if (-not (Test-Path -LiteralPath $KnowledgeEvaluationCasesFile -PathType Leaf)) {
        throw "Knowledge evaluation cases file not found: $KnowledgeEvaluationCasesFile"
    }
}
if ($RunCognitiveMemorySnapshotEvaluation) {
    if (-not $ControlToken) { throw '-RunCognitiveMemorySnapshotEvaluation requires CRAI_CONTROL_TOKEN.' }
    if (-not $CognitiveMemoryBaselineSnapshot) {
        throw '-RunCognitiveMemorySnapshotEvaluation requires -CognitiveMemoryBaselineSnapshot from an earlier operator-created baseline.'
    }
    $CognitiveMemoryBaselineSnapshot = [IO.Path]::GetFullPath($CognitiveMemoryBaselineSnapshot)
    if (-not (Test-Path -LiteralPath $CognitiveMemoryBaselineSnapshot -PathType Leaf)) {
        throw "Cognitive Memory baseline snapshot not found: $CognitiveMemoryBaselineSnapshot"
    }
}
if ($RunAgentArbitrationEvaluation) {
    if (-not $ControlToken) { throw '-RunAgentArbitrationEvaluation requires CRAI_CONTROL_TOKEN.' }
    if (-not $ArbitrationProjectId) { throw '-RunAgentArbitrationEvaluation requires -ArbitrationProjectId with existing Developer arbitration runs.' }
    if (-not $ArbitrationProjectId) { throw '-RunAgentArbitrationEvaluation requires -ArbitrationProjectId with existing Developer arbitration runs.' }
}
if ($RunAssetPipelineE2E -and $CommandTimeoutSeconds -lt 180) {
    throw '-RunAssetPipelineE2E requires -CommandTimeoutSeconds of at least 180 so the child script can cancel its job before the runner timeout.'
}
if ($Full -and (-not $AssetProjectId -or -not $ControlToken -or -not $RuntimeModelId -or -not $RuntimeQueriesFile)) {
    throw '-Full requires -AssetProjectId, CRAI_CONTROL_TOKEN, -RuntimeModelId, and -RuntimeQueriesFile.'
}
if ($RunRuntimeSoak -and -not $RuntimeModelId) { throw '-RunRuntimeSoak requires -RuntimeModelId.' }
if (($RunRuntimeSoak -or $RunRuntimeFailoverContinuity -or $RunRuntimeMemoryPressure) -and -not $RuntimeQueriesFile) {
    throw 'Runtime soak, failover continuity, and memory pressure tests require -RuntimeQueriesFile.'
}
if ($RuntimeQueriesFile) {
    $RuntimeQueriesFile = [IO.Path]::GetFullPath($RuntimeQueriesFile)
    if (-not (Test-Path -LiteralPath $RuntimeQueriesFile -PathType Leaf)) { throw "Runtime queries file missing: $RuntimeQueriesFile" }
}
$cargo = Get-Command cargo.exe -ErrorAction Stop
$results = [Collections.Generic.List[object]]::new()
$started = (Get-Date).ToUniversalTime()
$runId = [Guid]::NewGuid().ToString('N')
$temp = Join-Path ([IO.Path]::GetTempPath()) "crai-12-domain-$runId"
New-Item -ItemType Directory -Path $temp -Force | Out-Null

function ConvertTo-WindowsArgument([string]$Value) {
    $builder = [Text.StringBuilder]::new()
    [void]$builder.Append('"')
    $slashes = 0
    foreach ($character in $Value.ToCharArray()) {
        if ($character -eq '\') { $slashes++; continue }
        if ($character -eq '"') {
            if ($slashes -gt 0) { [void]$builder.Append(('\' * (2 * $slashes))) }
            [void]$builder.Append('\"')
            $slashes = 0
            continue
        }
        if ($slashes -gt 0) { [void]$builder.Append(('\' * $slashes)); $slashes = 0 }
        [void]$builder.Append($character)
    }
    if ($slashes -gt 0) { [void]$builder.Append(('\' * (2 * $slashes))) }
    [void]$builder.Append('"')
    return $builder.ToString()
}

function Invoke-CraiCommand {
    param([string]$Name,[string]$Executable,[string[]]$Arguments,[string]$WorkingDirectory)
    $index = $results.Count
    $outFile = Join-Path $temp "$index-out.txt"
    $errFile = Join-Path $temp "$index-err.txt"
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $exitCode = -1
    $timedOut = $false
    $terminationConfirmed = $true
    $errorText = $null
    $processId = $null
    try {
        $argumentLine = (@($Arguments | ForEach-Object { ConvertTo-WindowsArgument $_ }) -join ' ')
        $launchExecutable = $Executable
        if ([IO.Path]::GetExtension($Executable) -in @('.cmd','.bat')) {
            $commandInterpreter = Join-Path $env:WINDIR 'System32\cmd.exe'
            if (-not (Test-Path -LiteralPath $commandInterpreter -PathType Leaf)) {
                throw "Windows command interpreter not found: $commandInterpreter"
            }
            $commandText = (ConvertTo-WindowsArgument $Executable) + ' ' + $argumentLine
            $argumentLine = '/d /s /c "' + $commandText + '"'
            $launchExecutable = $commandInterpreter
        }
        $process = Start-Process -FilePath $launchExecutable -ArgumentList $argumentLine -WorkingDirectory $WorkingDirectory -PassThru -WindowStyle Hidden -RedirectStandardOutput $outFile -RedirectStandardError $errFile
        $processId = $process.Id
        if (-not $process.WaitForExit($CommandTimeoutSeconds * 1000)) {
            $timedOut = $true
            & taskkill.exe /PID $process.Id /T /F 2>$null | Out-Null
            $terminationConfirmed = $process.WaitForExit(10000)
            if (-not $terminationConfirmed) {
                try { Stop-Process -Id $process.Id -Force -ErrorAction Stop } catch { }
                $terminationConfirmed = $process.WaitForExit(5000)
            }            if (-not $terminationConfirmed) {
                $errorText = 'Timed-out process did not exit after taskkill and Stop-Process fallback.'
            }
        } else { $exitCode = $process.ExitCode }
    } catch { $errorText = $_.Exception.Message }
    $watch.Stop()
    $stdout = if (Test-Path $outFile) { Get-Content -LiteralPath $outFile -Raw -ErrorAction SilentlyContinue } else { '' }
    $stderr = if (Test-Path $errFile) { Get-Content -LiteralPath $errFile -Raw -ErrorAction SilentlyContinue } else { '' }
    $status = if ($timedOut) { 'TIMEOUT' } elseif ($errorText) { 'ERROR' } elseif ($exitCode -eq 0) { 'PASS' } else { 'FAIL' }
    $item = [pscustomobject]@{
        name=$Name; status=$status; executable=$Executable; arguments=@($Arguments)
        working_directory=$WorkingDirectory; process_id=$processId; exit_code=$exitCode
        timed_out=$timedOut; process_termination_confirmed=$terminationConfirmed; elapsed_seconds=[Math]::Round($watch.Elapsed.TotalSeconds,3)
        stdout_tail=(($stdout -split '\r?\n' | Select-Object -Last 60) -join [Environment]::NewLine)
        stderr_tail=(($stderr -split '\r?\n' | Select-Object -Last 60) -join [Environment]::NewLine)
        error=$errorText
    }
    $results.Add($item)
    Write-Host ("[{0}] {1} ({2:N1}s)" -f $status,$Name,$watch.Elapsed.TotalSeconds)
    return $item
}
function Add-SkippedCommand([string]$Name,[string]$Reason) {
    $results.Add([pscustomobject]@{name=$Name;status='SKIPPED';executable=$null;arguments=@();working_directory=$null;process_id=$null;exit_code=$null;timed_out=$false;elapsed_seconds=0;stdout_tail='';stderr_tail='';error=$Reason})
    Write-Host "[SKIPPED] $Name : $Reason"
}
function Get-CommandStatus([string]$Name) {
    $item = @($results | Where-Object { $_.name -eq $Name } | Select-Object -Last 1)
    if ($item.Count -eq 0) { return 'NOT_RUN' }
    return [string]$item[0].status
}

try {
    $head = (& git -C $RepositoryRoot rev-parse HEAD 2>$null | Out-String).Trim()
    if ($LASTEXITCODE -ne 0) { $head = $null }
    $gitStatus = (& git -C $RepositoryRoot status --porcelain --untracked-files=normal 2>$null | Out-String)
    $dirty = -not [string]::IsNullOrWhiteSpace($gitStatus)
    Write-Host "CRAI twelve-domain acceptance: $runId"
    Write-Host "Git HEAD: $head"

    $powerShell = Get-Command pwsh.exe -ErrorAction SilentlyContinue
    if (-not $powerShell) { $powerShell = Get-Command powershell.exe -ErrorAction SilentlyContinue }
    $syntaxValidator = Join-Path $RepositoryRoot 'scripts\Test-CraiPowerShellSyntax.ps1'
    if ($powerShell -and (Test-Path -LiteralPath $syntaxValidator -PathType Leaf)) {
        [void](Invoke-CraiCommand 'PowerShell syntax validation' $powerShell.Source @('-NoProfile','-ExecutionPolicy','Bypass','-File',$syntaxValidator,'-RepositoryRoot',$RepositoryRoot) $RepositoryRoot)
    } else {
        Add-SkippedCommand 'PowerShell syntax validation' 'PowerShell executable or syntax validator script was not found.'
    }

    [void](Invoke-CraiCommand 'Backend Rust format' $cargo.Source @('fmt','--manifest-path',$backendManifest,'--all','--','--check') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Backend cargo check' $cargo.Source @('check','--manifest-path',$backendManifest,'--locked') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Backend Clippy diagnostics' $cargo.Source @('clippy','--manifest-path',$backendManifest,'--all-targets','--locked','--message-format=short','--','-W','clippy::all') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Backend workspace tests' $cargo.Source @('test','--manifest-path',$backendManifest,'--locked','--all-targets','--','--nocapture') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Backend release build' $cargo.Source @('build','--manifest-path',$backendManifest,'--release','--locked') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Asset Agent Rust format' $cargo.Source @('fmt','--manifest-path',$assetManifest,'--all','--','--check') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Asset Agent cargo check' $cargo.Source @('check','--manifest-path',$assetManifest) $RepositoryRoot)
    [void](Invoke-CraiCommand 'Asset Agent Clippy diagnostics' $cargo.Source @('clippy','--manifest-path',$assetManifest,'--all-targets','--message-format=short','--','-W','clippy::all') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Asset Agent workspace tests' $cargo.Source @('test','--manifest-path',$assetManifest,'--all-targets','--','--nocapture') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Asset Agent release build' $cargo.Source @('build','--manifest-path',$assetManifest,'--release') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Game E2E SDK Rust format' $cargo.Source @('fmt','--manifest-path',$gameSdkManifest,'--all','--','--check') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Game E2E SDK cargo check' $cargo.Source @('check','--manifest-path',$gameSdkManifest) $RepositoryRoot)
    [void](Invoke-CraiCommand 'Game E2E SDK Clippy diagnostics' $cargo.Source @('clippy','--manifest-path',$gameSdkManifest,'--all-targets','--message-format=short','--','-W','clippy::all') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Game E2E SDK conformance tests' $cargo.Source @('test','--manifest-path',$gameSdkManifest,'--all-targets','--','--nocapture') $RepositoryRoot)
    [void](Invoke-CraiCommand 'Game E2E SDK release build' $cargo.Source @('build','--manifest-path',$gameSdkManifest,'--release') $RepositoryRoot)

    $npm = Get-Command npm.cmd -ErrorAction SilentlyContinue
    if (-not $npm) { $npm = Get-Command npm -ErrorAction SilentlyContinue }
    $nodeModules = Join-Path $frontendRoot 'node_modules'
    if (-not $npm) {
        Add-SkippedCommand 'Frontend lint' 'npm was not found on PATH.'
        Add-SkippedCommand 'Frontend production build' 'npm was not found on PATH.'
    } else {
        if ($InstallFrontendDependencies) { [void](Invoke-CraiCommand 'Frontend dependency install' $npm.Source @('ci') $frontendRoot) }
        if (-not (Test-Path -LiteralPath $nodeModules -PathType Container)) {
            Add-SkippedCommand 'Frontend lint' 'node_modules is absent; rerun with -InstallFrontendDependencies.'
            Add-SkippedCommand 'Frontend production build' 'node_modules is absent; rerun with -InstallFrontendDependencies.'
        } else {
            [void](Invoke-CraiCommand 'Frontend lint' $npm.Source @('run','lint') $frontendRoot)
            [void](Invoke-CraiCommand 'Frontend production build' $npm.Source @('run','build') $frontendRoot)
        }
    }


    $assetAgentLifecycleStatus = 'NOT_REQUESTED'
    $assetPipelineE2EStatus = 'NOT_REQUESTED'
    $browserE2EStatus = 'NOT_REQUESTED'
    $workspaceWriteBrowserE2EStatus = 'NOT_REQUESTED'
    $assetStudioE2EStatus = 'NOT_REQUESTED'
    $crossSystemLedgerE2EStatus = 'NOT_REQUESTED'
    $knowledgeRetrievalEvaluationStatus = 'NOT_REQUESTED'
    $cognitiveMemorySnapshotStatus = 'NOT_REQUESTED'
    $agentArbitrationEvaluationStatus = 'NOT_REQUESTED'

    $appContainerProbeStatus = 'NOT_REQUESTED'
    if ($RunAppContainerProbe) {
        if (-not $powerShell) { Add-SkippedCommand 'AppContainer boundary probe' 'PowerShell executable was not found.'; $appContainerProbeStatus = 'SKIPPED' }
        else {
            $probeScript = Join-Path $RepositoryRoot 'asset-agent\scripts\Test-AppContainerBoundary.ps1'
            if (-not (Test-Path -LiteralPath $probeScript -PathType Leaf)) { throw "AppContainer probe script missing: $probeScript" }
            $probeOutput = Join-Path $temp 'appcontainer-probe.json'
            $probeRun = Invoke-CraiCommand 'AppContainer boundary probe' $powerShell.Source @('-NoProfile','-ExecutionPolicy','Bypass','-File',$probeScript,'-OutputPath',$probeOutput) $RepositoryRoot
            $appContainerProbeStatus = $probeRun.status
        }
    }

    $appContainerSupervisorLifecycleStatus = 'NOT_REQUESTED'
    if ($RunAppContainerSupervisorLifecycle) {
        if (-not $powerShell) {
            Add-SkippedCommand 'AppContainer supervisor lifecycle acceptance' 'PowerShell executable was not found.'
            $appContainerSupervisorLifecycleStatus = 'SKIPPED'
        } else {
            $lifecycleScript = Join-Path $RepositoryRoot 'asset-agent\scripts\Test-AppContainerSupervisorLifecycle.ps1'
            if (-not (Test-Path -LiteralPath $lifecycleScript -PathType Leaf)) { throw "AppContainer supervisor lifecycle script missing: $lifecycleScript" }
            $lifecycleRun = Invoke-CraiCommand 'AppContainer supervisor lifecycle acceptance' $powerShell.Source @('-NoProfile','-ExecutionPolicy','Bypass','-File',$lifecycleScript) $RepositoryRoot
            $appContainerSupervisorLifecycleStatus = $lifecycleRun.status
        }
    }

    if ($RunAssetAgentLifecycle) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Asset Agent pairing lifecycle' 'PowerShell executable was not found.'
            $assetAgentLifecycleStatus = 'SKIPPED'
        } else {
            $assetLifecycleScript = Join-Path $RepositoryRoot 'scripts\Test-CraiAssetAgentLifecycle.ps1'
            if (-not (Test-Path -LiteralPath $assetLifecycleScript -PathType Leaf)) { throw "Asset Agent lifecycle script missing: $assetLifecycleScript" }
            $assetLifecycleOutput = Join-Path $temp 'asset-agent-lifecycle.json'
            $assetLifecycleArgs = @(
                '-NoProfile','-ExecutionPolicy','Bypass','-File',$assetLifecycleScript,
                '-AssetProjectId',$AssetProjectId,'-BackendBaseUrl',$BackendBaseUrl,
                '-ConfirmDisposableTestAgent','-OutputPath',$assetLifecycleOutput
            )
            $assetLifecycleRun = Invoke-CraiCommand 'Asset Agent pairing lifecycle' $powerShell.Source $assetLifecycleArgs $RepositoryRoot
            $assetAgentLifecycleStatus = $assetLifecycleRun.status
        }
    }

    if ($RunAssetPipelineE2E) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Asset Pipeline Blender GLB Bevy E2E' 'PowerShell executable was not found.'
            $assetPipelineE2EStatus = 'SKIPPED'
        } else {
            $pipelineScript = Join-Path $RepositoryRoot 'scripts\Test-CraiAssetPipelineE2E.ps1'
            if (-not (Test-Path -LiteralPath $pipelineScript -PathType Leaf)) { throw "Asset Pipeline E2E script missing: $pipelineScript" }
            $pipelineOutput = Join-Path $temp 'asset-pipeline-e2e.json'
            $pipelineArgs = @(
                '-NoProfile','-ExecutionPolicy','Bypass','-File',$pipelineScript,
                '-AssetProjectId',$AssetProjectId,'-BackendBaseUrl',$BackendBaseUrl,
                '-ConfirmAssetPipelineExecution','-TimeoutSeconds',[string]([Math]::Min(3600,$CommandTimeoutSeconds - 60)),'-OutputPath',$pipelineOutput
            )
            $pipelineRun = Invoke-CraiCommand 'Asset Pipeline Blender GLB Bevy E2E' $powerShell.Source $pipelineArgs $RepositoryRoot
            $assetPipelineE2EStatus = $pipelineRun.status
        }
    }

    if ($RunCrossSystemLedgerE2E) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Cross-System Ledger producer reconciliation E2E' 'PowerShell executable was not found.'
            $crossSystemLedgerE2EStatus = 'SKIPPED'
        } else {
            $ledgerScript = Join-Path $RepositoryRoot 'scripts\Test-CraiCrossSystemLedgerE2E.ps1'
            if (-not (Test-Path -LiteralPath $ledgerScript -PathType Leaf)) { throw "Cross-System Ledger E2E script missing: $ledgerScript" }
            $ledgerOutput = Join-Path $temp 'cross-system-ledger-e2e.json'
            $ledgerArgs = @(
                '-NoProfile','-ExecutionPolicy','Bypass','-File',$ledgerScript,
                '-ProjectId',$WorkspaceProjectId,'-BackendBaseUrl',$BackendBaseUrl,
                '-ConfirmDisposableProject','-OutputPath',$ledgerOutput
            )
            $previousControlToken = $env:CRAI_CONTROL_TOKEN
            try {
                $env:CRAI_CONTROL_TOKEN = $ControlToken
                $ledgerRun = Invoke-CraiCommand 'Cross-System Ledger producer reconciliation E2E' $powerShell.Source $ledgerArgs $RepositoryRoot
                $crossSystemLedgerE2EStatus = $ledgerRun.status
            } finally {
                $env:CRAI_CONTROL_TOKEN = $previousControlToken
            }
        }
    }

    if ($RunKnowledgeRetrievalEvaluation) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Knowledge retrieval repeatability evaluation' 'PowerShell executable was not found.'
            $knowledgeRetrievalEvaluationStatus = 'SKIPPED'
        } else {
            $knowledgeEvaluationScript = Join-Path $RepositoryRoot 'backend\evaluation\Invoke-KnowledgeRetrievalEvaluation.ps1'
            if (-not (Test-Path -LiteralPath $knowledgeEvaluationScript -PathType Leaf)) { throw "Knowledge retrieval evaluation script missing: $knowledgeEvaluationScript" }
            $knowledgeEvaluationOutput = Join-Path $temp 'knowledge-retrieval-evaluation.json'
            $knowledgeEvaluationArgs = @(
                '-NoProfile','-ExecutionPolicy','Bypass','-File',$knowledgeEvaluationScript,
                '-CasesFile',$KnowledgeEvaluationCasesFile,'-BackendBaseUrl',$BackendBaseUrl,
                '-RepeatCount',[string]$KnowledgeEvaluationRepeatCount,
                '-OutputPath',$knowledgeEvaluationOutput
            )
            $knowledgeEvaluationRun = Invoke-CraiCommand 'Knowledge retrieval repeatability evaluation' $powerShell.Source $knowledgeEvaluationArgs $RepositoryRoot
            $knowledgeRetrievalEvaluationStatus = $knowledgeEvaluationRun.status
        }
    }

    if ($RunCognitiveMemorySnapshotEvaluation) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Cognitive Memory longitudinal snapshot evaluation' 'PowerShell executable was not found.'
            $cognitiveMemorySnapshotStatus = 'SKIPPED'        } else {
            $memorySnapshotScript = Join-Path $RepositoryRoot 'backend\evaluation\Invoke-CognitiveMemorySnapshotEvaluation.ps1'
            if (-not (Test-Path -LiteralPath $memorySnapshotScript -PathType Leaf)) { throw "Cognitive Memory snapshot script missing: $memorySnapshotScript" }
            $acceptanceOutputDirectory = Split-Path -Parent ([IO.Path]::GetFullPath($OutputPath))
            $memorySnapshotOutput = Join-Path $acceptanceOutputDirectory 'cognitive-memory-snapshot.json'
            $memorySnapshotArgs = @(
                '-NoProfile','-ExecutionPolicy','Bypass','-File',$memorySnapshotScript,
                '-BackendBaseUrl',$BackendBaseUrl,
                '-BaselineSnapshot',$CognitiveMemoryBaselineSnapshot,
                '-MinimumRetentionRatio',[string]$CognitiveMemoryMinimumRetentionRatio,
                '-OutputPath',$memorySnapshotOutput
            )
            $previousControlToken = $env:CRAI_CONTROL_TOKEN
            try {
                $env:CRAI_CONTROL_TOKEN = $ControlToken
                $memorySnapshotRun = Invoke-CraiCommand 'Cognitive Memory longitudinal snapshot evaluation' $powerShell.Source $memorySnapshotArgs $RepositoryRoot
                $cognitiveMemorySnapshotStatus = $memorySnapshotRun.status
            } finally {
                $env:CRAI_CONTROL_TOKEN = $previousControlToken
            }
        }
    }

    if ($RunAgentArbitrationEvaluation) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Human-adjudicated Agent arbitration evaluation' 'PowerShell executable was not found.'
            $agentArbitrationEvaluationStatus = 'SKIPPED'
        } else {
            $arbitrationScript = Join-Path $RepositoryRoot 'backend\evaluation\Invoke-AgentArbitrationEvaluation.ps1'
            if (-not (Test-Path -LiteralPath $arbitrationScript -PathType Leaf)) { throw "Agent arbitration evaluation script missing: $arbitrationScript" }
            $arbitrationOutput = Join-Path (Split-Path -Parent ([IO.Path]::GetFullPath($OutputPath))) 'agent-arbitration-evaluation.json'
            $arbitrationArgs = @(
                '-NoProfile','-ExecutionPolicy','Bypass','-File',$arbitrationScript,
                '-ProjectId',$ArbitrationProjectId,'-BackendBaseUrl',$BackendBaseUrl,
                '-MinimumLabelCount','10','-OutputPath',$arbitrationOutput
            )
            $previousControlToken = $env:CRAI_CONTROL_TOKEN
            try {
                $env:CRAI_CONTROL_TOKEN = $ControlToken
                $arbitrationRun = Invoke-CraiCommand 'Human-adjudicated Agent arbitration evaluation' $powerShell.Source $arbitrationArgs $RepositoryRoot
                $agentArbitrationEvaluationStatus = $arbitrationRun.status
                if ($agentArbitrationEvaluationStatus -ne 'PASS' -and (Test-Path -LiteralPath $arbitrationOutput -PathType Leaf)) {
                    $arbitrationReport = Get-Content -LiteralPath $arbitrationOutput -Raw | ConvertFrom-Json
                    if ($arbitrationReport.status -eq 'INSUFFICIENT_LABELS') {
                        $agentArbitrationEvaluationStatus = 'SKIPPED'
                    }
                }
            } finally {
                $env:CRAI_CONTROL_TOKEN = $previousControlToken
            }
        }
    }

    if ($RunBrowserE2E) {
        if (-not $powerShell) {
            Add-SkippedCommand 'CRAI browser E2E' 'PowerShell executable was not found.'
            $browserE2EStatus = 'SKIPPED'
        } else {
            $browserScript = Join-Path $RepositoryRoot 'scripts\Test-CraiBrowserE2E.ps1'
            if (-not (Test-Path -LiteralPath $browserScript -PathType Leaf)) { throw "Browser E2E script missing: $browserScript" }
            $browserOutput = Join-Path $temp 'browser-e2e.json'
            $browserArgs = @('-NoProfile','-ExecutionPolicy','Bypass','-File',$browserScript,'-DevToolsPort',[string]$BrowserDevToolsPort,'-ProjectId',$TraceProjectId,'-OutputPath',$browserOutput)
            $browserRun = Invoke-CraiCommand 'CRAI browser E2E' $powerShell.Source $browserArgs $RepositoryRoot
            $browserE2EStatus = $browserRun.status
        }
    }

    if ($RunWorkspaceWriteBrowserE2E) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Workspace write browser E2E' 'PowerShell executable was not found.'
            $workspaceWriteBrowserE2EStatus = 'SKIPPED'
        } else {
            $workspaceWriteScript = Join-Path $RepositoryRoot 'scripts\Test-CraiWorkspaceWriteBrowserE2E.ps1'
            if (-not (Test-Path -LiteralPath $workspaceWriteScript -PathType Leaf)) { throw "Workspace write browser E2E script missing: $workspaceWriteScript" }
            $workspaceWriteOutput = Join-Path $temp 'workspace-write-browser-e2e.json'
            $workspaceWriteArgs = @(
                '-NoProfile','-ExecutionPolicy','Bypass','-File',$workspaceWriteScript,
                '-DevToolsPort',[string]$BrowserDevToolsPort,
                '-ProjectId',$WorkspaceProjectId,
                '-WorkspaceTestFilePath',$WorkspaceTestFilePath,
                '-ConfirmDisposableWorkspace',
                '-OutputPath',$workspaceWriteOutput
            )
            $workspaceWriteRun = Invoke-CraiCommand 'Workspace write browser E2E' $powerShell.Source $workspaceWriteArgs $RepositoryRoot
            $workspaceWriteBrowserE2EStatus = $workspaceWriteRun.status
        }
    }

    if ($RunAssetStudioE2E) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Asset Studio browser E2E' 'PowerShell executable was not found.'
            $assetStudioE2EStatus = 'SKIPPED'
        } else {
            $assetStudioScript = Join-Path $RepositoryRoot 'scripts\Test-CraiAssetStudioE2E.ps1'
            if (-not (Test-Path -LiteralPath $assetStudioScript -PathType Leaf)) { throw "Asset Studio E2E script missing: $assetStudioScript" }
            $assetStudioOutput = Join-Path $temp 'asset-studio-e2e.json'
            $assetStudioArgs = @('-NoProfile','-ExecutionPolicy','Bypass','-File',$assetStudioScript,'-DevToolsPort',[string]$BrowserDevToolsPort,'-AssetProjectId',$AssetProjectId,'-OutputPath',$assetStudioOutput)
            $assetStudioRun = Invoke-CraiCommand 'Asset Studio browser E2E' $powerShell.Source $assetStudioArgs $RepositoryRoot
            $assetStudioE2EStatus = $assetStudioRun.status
        }
    }


    $runtimeSoakStatus = 'NOT_REQUESTED'
    $runtimeTelemetryStatus = 'NOT_REQUESTED'
    $runtimeFailoverContinuityStatus = 'NOT_REQUESTED'
    $runtimeMemoryPressureStatus = 'NOT_REQUESTED'
    if ($RunRuntimeSoak) {
        if (-not $powerShell) { Add-SkippedCommand 'Runtime concurrent soak' 'PowerShell executable was not found.'; $runtimeSoakStatus = 'SKIPPED' }
        else {
            $soakScript = Join-Path $RepositoryRoot 'scripts\Measure-CraiRuntimeSoak.ps1'
            if (-not (Test-Path -LiteralPath $soakScript -PathType Leaf)) { throw "Runtime soak script missing: $soakScript" }
            $soakOutput = Join-Path $temp 'runtime-soak.json'
            $soakArgs = @('-NoProfile','-ExecutionPolicy','Bypass','-File',$soakScript,'-RuntimeBaseUrl',$RuntimeBaseUrl,'-ModelId',$RuntimeModelId,'-QueriesFile',$RuntimeQueriesFile,'-Concurrency',[string]$RuntimeSoakConcurrency,'-DurationSeconds',[string]$RuntimeSoakDurationSeconds,'-OutputPath',$soakOutput)
            if ($RuntimeProcessId -gt 0) { $soakArgs += @('-RuntimeProcessId',[string]$RuntimeProcessId) }
            $soakRun = Invoke-CraiCommand 'Runtime concurrent soak' $powerShell.Source $soakArgs $RepositoryRoot
            $runtimeSoakStatus = $soakRun.status
        }
    }

    if ($RunRuntimeTelemetry) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Runtime telemetry verification' 'PowerShell executable was not found.'
            $runtimeTelemetryStatus = 'SKIPPED'
        } else {
            $telemetryScript = Join-Path $RepositoryRoot 'scripts\Measure-CraiRuntimeTelemetry.ps1'
            if (-not (Test-Path -LiteralPath $telemetryScript -PathType Leaf)) { throw "Runtime telemetry script missing: $telemetryScript" }
            $telemetryOutput = Join-Path $temp 'runtime-telemetry.json'
            $telemetryArgs = @('-NoProfile','-ExecutionPolicy','Bypass','-File',$telemetryScript,'-RuntimeBaseUrl',$RuntimeBaseUrl,'-OutputPath',$telemetryOutput)
            if ($RuntimeModelId) { $telemetryArgs += @('-ExpectedModelId',$RuntimeModelId) }
            if ($RuntimeExpectedContextTokens -gt 0) { $telemetryArgs += @('-ExpectedContextTokens',[string]$RuntimeExpectedContextTokens) }
            if ($RuntimeCacheTypeK) { $telemetryArgs += @('-ExpectedCacheTypeK',$RuntimeCacheTypeK) }
            if ($RuntimeCacheTypeV) { $telemetryArgs += @('-ExpectedCacheTypeV',$RuntimeCacheTypeV) }
            if ($RuntimeExpectedGpuLayers -ge 0) { $telemetryArgs += @('-ExpectedGpuLayers',[string]$RuntimeExpectedGpuLayers) }
            if ($RuntimeProcessId -gt 0) { $telemetryArgs += @('-RuntimeProcessId',[string]$RuntimeProcessId) }
            $telemetryRun = Invoke-CraiCommand 'Runtime telemetry verification' $powerShell.Source $telemetryArgs $RepositoryRoot
            $runtimeTelemetryStatus = $telemetryRun.status
        }
    }

    if ($RunRuntimeFailoverContinuity) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Runtime failover continuity' 'PowerShell executable was not found.'
            $runtimeFailoverContinuityStatus = 'SKIPPED'
        } else {
            $continuityScript = Join-Path $RepositoryRoot 'scripts\Test-CraiRuntimeFailoverContinuity.ps1'
            if (-not (Test-Path -LiteralPath $continuityScript -PathType Leaf)) { throw "Runtime failover continuity script missing: $continuityScript" }
            $continuityOutput = Join-Path $temp 'runtime-failover-continuity.json'
            $continuityArgs = @('-NoProfile','-ExecutionPolicy','Bypass','-File',$continuityScript,'-BackendBaseUrl',$RuntimeBackendBaseUrl,'-QueriesFile',$RuntimeQueriesFile,'-Concurrency',[string]([Math]::Min(8,$RuntimeSoakConcurrency)),'-DurationSeconds',[string]([Math]::Max(60,$RuntimeSoakDurationSeconds)),'-OutputPath',$continuityOutput)
            if ($RuntimeModelId) { $continuityArgs += @('-Model',$RuntimeModelId) }
            $continuityRun = Invoke-CraiCommand 'Runtime failover continuity' $powerShell.Source $continuityArgs $RepositoryRoot
            $runtimeFailoverContinuityStatus = $continuityRun.status
        }
    }

    if ($RunRuntimeMemoryPressure) {
        if (-not $powerShell) {
            Add-SkippedCommand 'Runtime bounded memory pressure' 'PowerShell executable was not found.'
            $runtimeMemoryPressureStatus = 'SKIPPED'
        } else {
            $memoryScript = Join-Path $RepositoryRoot 'scripts\Test-CraiRuntimeMemoryPressure.ps1'
            if (-not (Test-Path -LiteralPath $memoryScript -PathType Leaf)) { throw "Runtime memory pressure script missing: $memoryScript" }
            $memoryOutput = Join-Path $temp 'runtime-memory-pressure.json'
            $memoryArgs = @('-NoProfile','-ExecutionPolicy','Bypass','-File',$memoryScript,'-BackendBaseUrl',$RuntimeBackendBaseUrl,'-QueriesFile',$RuntimeQueriesFile,'-MemoryPressureMiB',[string]$RuntimeMemoryPressureMiB,'-DurationSeconds',[string]([Math]::Max(30,$RuntimeSoakDurationSeconds)),'-OutputPath',$memoryOutput,'-Confirm:$false')
            if ($RuntimeModelId) { $memoryArgs += @('-Model',$RuntimeModelId) }
            $memoryRun = Invoke-CraiCommand 'Runtime bounded memory pressure' $powerShell.Source $memoryArgs $RepositoryRoot
            $runtimeMemoryPressureStatus = $memoryRun.status
        }
    }

    $sdkPass = (Get-CommandStatus 'Game E2E SDK Rust format') -eq 'PASS' -and
        (Get-CommandStatus 'Game E2E SDK cargo check') -eq 'PASS' -and
        (Get-CommandStatus 'Game E2E SDK Clippy diagnostics') -eq 'PASS' -and
        (Get-CommandStatus 'Game E2E SDK conformance tests') -eq 'PASS' -and
        (Get-CommandStatus 'Game E2E SDK release build') -eq 'PASS'
    $game = [ordered]@{status=$(if ($sdkPass) {'SDK_CONFORMANCE_PASS_REUSABLE_PLATFORM'} else {'SDK_NOT_VERIFIED'});sdk_manifest=$gameSdkManifest;project_path=$GameProjectPath;test_files=@();missing_categories=@()}
    if ($GameProjectPath) {
        $files = @(Get-ChildItem -LiteralPath $GameProjectPath -Filter 'crai_e2e.rs' -File -Recurse -ErrorAction SilentlyContinue | Where-Object { $_.FullName -notmatch '[\\/](target|\.git|node_modules)[\\/]' })
        $required = @('crai_e2e_startup','crai_e2e_scene_spawn','crai_e2e_player_input','crai_e2e_gameplay_interaction','crai_e2e_multiplayer_session','crai_e2e_network_replication','crai_e2e_disconnect_reconnect','crai_e2e_deterministic_replay','crai_e2e_visual_qa')
        $source = ($files | ForEach-Object { Get-Content -LiteralPath $_.FullName -Raw }) -join [Environment]::NewLine
        $missing = @()
        foreach ($testName in $required) {
            $pattern = '(?ms)#\s*\[(?:tokio::)?test\](?:\s*#\[[^\]]+\])*\s*(?:pub\s+)?(?:async\s+)?fn\s+' + [Regex]::Escape($testName) + '\b'
            if (-not [Regex]::IsMatch($source,$pattern)) { $missing += $testName }
        }
        $game.status = if ($files.Count -eq 0) {'MISSING_TEST_TARGET'} elseif ($missing.Count -gt 0) {'MISSING_COVERAGE'} else {'STRUCTURE_PASS_PENDING_EXECUTION'}
        $game.test_files = @($files | ForEach-Object { $_.FullName })
        $game.missing_categories = $missing
        if ($game.status -eq 'STRUCTURE_PASS_PENDING_EXECUTION') {
            $gameRun = Invoke-CraiCommand 'Project-owned Game E2E' $cargo.Source @('test','--locked','--workspace','--test','crai_e2e','--','--nocapture') $GameProjectPath
            $game.status = $gameRun.status
        }
        Write-Host "[GAME E2E] $($game.status)"
    }

    $requiredNames = @(
        'PowerShell syntax validation',
        'Backend Rust format','Backend cargo check','Backend Clippy diagnostics','Backend workspace tests','Backend release build',
        'Asset Agent Rust format','Asset Agent cargo check','Asset Agent Clippy diagnostics','Asset Agent workspace tests','Asset Agent release build',
        'Game E2E SDK Rust format','Game E2E SDK cargo check','Game E2E SDK Clippy diagnostics','Game E2E SDK conformance tests','Game E2E SDK release build'    )
    $requiredFailures = @($results | Where-Object { $_.name -in $requiredNames -and $_.status -ne 'PASS' })
    $optionalFailures = @($results | Where-Object { ($_.name -like 'Frontend *' -or $_.name -in @('AppContainer boundary probe','AppContainer supervisor lifecycle acceptance','Asset Agent pairing lifecycle','Asset Pipeline Blender GLB Bevy E2E','CRAI browser E2E','Workspace write browser E2E','Asset Studio browser E2E','Runtime concurrent soak','Runtime telemetry verification','Runtime failover continuity','Runtime bounded memory pressure','Cross-System Ledger producer reconciliation E2E','Knowledge retrieval repeatability evaluation','Cognitive Memory longitudinal snapshot evaluation','Human-adjudicated Agent arbitration evaluation')) -and $_.status -in @('FAIL','ERROR','TIMEOUT') })
    $gameFailure = $GameProjectPath -and $game.status -ne 'PASS'
    $anyFailure = $requiredFailures.Count -gt 0 -or $optionalFailures.Count -gt 0 -or $gameFailure
    $hasSkipped = @($results | Where-Object { $_.status -eq 'SKIPPED' }).Count -gt 0
    $backendPass = (Get-CommandStatus 'Backend Rust format') -eq 'PASS' -and
        (Get-CommandStatus 'Backend cargo check') -eq 'PASS' -and
        (Get-CommandStatus 'Backend Clippy diagnostics') -eq 'PASS' -and
        (Get-CommandStatus 'Backend workspace tests') -eq 'PASS' -and
        (Get-CommandStatus 'Backend release build') -eq 'PASS'
    $assetPass = (Get-CommandStatus 'Asset Agent Rust format') -eq 'PASS' -and
        (Get-CommandStatus 'Asset Agent cargo check') -eq 'PASS' -and
        (Get-CommandStatus 'Asset Agent Clippy diagnostics') -eq 'PASS' -and
        (Get-CommandStatus 'Asset Agent workspace tests') -eq 'PASS' -and
        (Get-CommandStatus 'Asset Agent release build') -eq 'PASS'
    $frontendPass = (Get-CommandStatus 'Frontend lint') -eq 'PASS' -and (Get-CommandStatus 'Frontend production build') -eq 'PASS'
    $fullAcceptanceGaps = [Collections.Generic.List[string]]::new()
    if (-not $backendPass) { $fullAcceptanceGaps.Add('Backend domain test/build suite has not passed.') }
    if (-not $assetPass) { $fullAcceptanceGaps.Add('Asset Agent test/build suite has not passed.') }
    if ($assetAgentLifecycleStatus -ne 'PASS') { $fullAcceptanceGaps.Add('Asset Agent pairing/heartbeat/revocation lifecycle has not passed.') }
    if ($appContainerSupervisorLifecycleStatus -ne 'PASS') { $fullAcceptanceGaps.Add('Windows AppContainer Supervisor lifecycle acceptance has not passed.') }
    if ($runtimeSoakStatus -ne 'PASS') { $fullAcceptanceGaps.Add('Live runtime concurrent soak has not passed.') }
    if ($runtimeTelemetryStatus -ne 'PASS') { $fullAcceptanceGaps.Add('Runtime telemetry and model/cache metadata verification has not passed.') }
    if ($runtimeFailoverContinuityStatus -ne 'PASS') { $fullAcceptanceGaps.Add('Backend API failover continuity has not passed.') }
    if ($runtimeMemoryPressureStatus -ne 'PASS') { $fullAcceptanceGaps.Add('Bounded runtime memory-pressure continuity has not passed.') }
    if ($game.status -notin @('PASS','SDK_CONFORMANCE_PASS_REUSABLE_PLATFORM')) { $fullAcceptanceGaps.Add('Game E2E SDK conformance or requested project adapter E2E has not passed.') }
    if ($browserE2EStatus -ne 'PASS' -or $workspaceWriteBrowserE2EStatus -ne 'PASS' -or $assetStudioE2EStatus -ne 'PASS' -or -not $frontendPass) { $fullAcceptanceGaps.Add('Frontend, browser, Asset Studio, and disposable workspace-write E2E suites have not passed.') }
    if ($assetPipelineE2EStatus -ne 'PASS') { $fullAcceptanceGaps.Add('Live Blender generation, independent GLB validation, and exact linked Bevy re-import have not passed.') }
        $fullAcceptanceGaps.Add('Local Windows Agent process reconnect/desktop-session recovery E2E has not passed.')
    if ($browserE2EStatus -ne 'PASS' -or $workspaceWriteBrowserE2EStatus -ne 'PASS' -or $assetStudioE2EStatus -ne 'PASS') {
        $fullAcceptanceGaps.Add('Unified UI approval, replay, and artifact-navigation workflows have not passed.')
    }
    if ($crossSystemLedgerE2EStatus -ne 'PASS') {
        $fullAcceptanceGaps.Add('Cross-System Ledger producer reconciliation and end-to-end causation verification have not passed.')
    }
    if ($knowledgeRetrievalEvaluationStatus -ne 'PASS') {
        $fullAcceptanceGaps.Add('Evidence-grounded retrieval precision/recall/MRR and repeatability evaluation has not passed with operator-supplied cases.')
    }
    if ($cognitiveMemorySnapshotStatus -ne 'PASS') {
        $fullAcceptanceGaps.Add('Cognitive Memory snapshot retention/projection comparison has not passed against an earlier operator baseline.')
    }
    if ($agentArbitrationEvaluationStatus -ne 'PASS') {
        $fullAcceptanceGaps.Add('Multi-Agent human-adjudicated disagreement report has not passed with at least ten persisted labels.')
    }
    $fullAcceptanceGaps.Add('Cognitive Memory still requires controlled Sync interruption/resume, contradiction-safe merge, deletion/rebuild, and repeated-session longitudinal evaluation.')
    $fullAcceptanceComplete = ($fullAcceptanceGaps.Count -eq 0)
    $overall = if ($anyFailure) {'FAIL'} elseif ($hasSkipped -or -not $fullAcceptanceComplete) {'PARTIAL'} else {'PASS'}

    $report = [ordered]@{
        schema_version=1;run_id=$runId;started_at_utc=$started.ToString('o');finished_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        repository_root=$RepositoryRoot;git_head=$head;working_tree_dirty=$dirty;overall_status=$overall
        workspace_project_id=$WorkspaceProjectId;trace_project_id=$TraceProjectId
        full_acceptance_complete=$fullAcceptanceComplete;full_acceptance_gaps=@($fullAcceptanceGaps);game_e2e=$game
        appcontainer_probe_status=$appContainerProbeStatus;appcontainer_supervisor_lifecycle_status=$appContainerSupervisorLifecycleStatus
        asset_agent_lifecycle_status=$assetAgentLifecycleStatus;asset_pipeline_e2e_status=$assetPipelineE2EStatus
        browser_e2e_status=$browserE2EStatus;workspace_write_browser_e2e_status=$workspaceWriteBrowserE2EStatus
        asset_studio_e2e_status=$assetStudioE2EStatus
        cross_system_ledger_e2e_status=$crossSystemLedgerE2EStatus
        knowledge_retrieval_evaluation_status=$knowledgeRetrievalEvaluationStatus
        knowledge_evaluation_cases_file=$KnowledgeEvaluationCasesFile
        cognitive_memory_snapshot_status=$cognitiveMemorySnapshotStatus
        cognitive_memory_baseline_snapshot=$CognitiveMemoryBaselineSnapshot
        agent_arbitration_evaluation_status=$agentArbitrationEvaluationStatus
        arbitration_project_id=$ArbitrationProjectId
        runtime_soak_status=$runtimeSoakStatus;runtime_telemetry_status=$runtimeTelemetryStatus
        runtime_failover_continuity_status=$runtimeFailoverContinuityStatus;runtime_memory_pressure_status=$runtimeMemoryPressureStatus
        domain_status=[ordered]@{
            knowledge_intelligence=if ($backendPass) {'BACKEND_SUITE_PASS_NOT_INDEPENDENTLY_CERTIFIED'} else {'NOT_VERIFIED'}
            query_reasoning=if ($backendPass) {'BACKEND_SUITE_PASS_NOT_INDEPENDENTLY_CERTIFIED'} else {'NOT_VERIFIED'}
            project_engineering=if ($backendPass) {'BACKEND_SUITE_PASS_NOT_INDEPENDENTLY_CERTIFIED'} else {'NOT_VERIFIED'}
            dag_scheduler=if ($backendPass) {'BACKEND_SUITE_PASS_NOT_INDEPENDENTLY_CERTIFIED'} else {'NOT_VERIFIED'}
            multi_agent=if ($backendPass -and $agentArbitrationEvaluationStatus -eq 'PASS') {'BACKEND_SUITE_OS_PROCESS_CAPACITY_RECOVERY_AND_HUMAN_ADJUDICATION_REPORT_PASS'} elseif ($backendPass) {'BACKEND_SUITE_AND_OS_PROCESS_CAPACITY_RECOVERY_TEST_PASS_HUMAN_ADJUDICATION_PENDING'} else {'NOT_VERIFIED'}
            cognitive_memory=if ($backendPass -and $knowledgeRetrievalEvaluationStatus -eq 'PASS' -and $cognitiveMemorySnapshotStatus -eq 'PASS') {'RETRIEVAL_QUALITY_AND_SNAPSHOT_RETENTION_PASS_SYNC_RESUME_CONTRADICTION_EVALUATION_PENDING'} elseif ($backendPass -and $cognitiveMemorySnapshotStatus -eq 'PASS') {'SNAPSHOT_RETENTION_PASS_RETRIEVAL_QUALITY_AND_SYNC_RESUME_EVALUATION_PENDING'} elseif ($backendPass -and $knowledgeRetrievalEvaluationStatus -eq 'PASS') {'RETRIEVAL_QUALITY_REPEATABILITY_PASS_LONGITUDINAL_MEMORY_RETENTION_PENDING'} elseif ($backendPass) {'BACKEND_SUITE_PASS_NOT_INDEPENDENTLY_CERTIFIED'} else {'NOT_VERIFIED'}
            asset_mcp=if ($assetAgentLifecycleStatus -eq 'PASS' -and $assetPass) {'PAIRING_HEARTBEAT_REPLAY_DENIAL_AND_REVOCATION_API_PASS_LOCAL_AGENT_RECONNECT_PENDING'} elseif ($assetPass) {'AGENT_SUITE_PASS_PAIRING_LIFECYCLE_PENDING'} else {'NOT_VERIFIED'}
            asset_production=if ($appContainerSupervisorLifecycleStatus -eq 'PASS' -and $assetPipelineE2EStatus -eq 'PASS') {'APPCONTAINER_TOKEN_NETWORK_CAPABILITIES_AND_PRIVATE_INTERFACE_LOOPBACK_PROBES_PLUS_LIVE_BLENDER_GLB_BEVY_E2E_PASS'} elseif ($appContainerSupervisorLifecycleStatus -eq 'PASS') {'APPCONTAINER_SUPERVISOR_TOKEN_JOB_AND_ACL_RECOVERY_ACCEPTANCE_PASS_LIVE_BLENDER_E2E_PENDING'} elseif ($appContainerProbeStatus -eq 'PASS') {'APP_CONTAINER_TOKEN_AND_PRIVATE_FILE_PROBE_PASS_PRODUCTION_WORKER_INTEGRATION_PENDING'} elseif ($assetPass) {'AGENT_SUITE_PASS_OS_SANDBOX_AND_REIMPORT_E2E_PENDING'} else {'NOT_VERIFIED'}
            runtime_optimization=if ($runtimeSoakStatus -eq 'PASS' -and $runtimeTelemetryStatus -eq 'PASS' -and $runtimeFailoverContinuityStatus -eq 'PASS' -and $runtimeMemoryPressureStatus -eq 'PASS') {'RUNTIME_SOAK_TELEMETRY_FAILOVER_AND_MEMORY_PRESSURE_PASS_PRIORITY_CLASS_SCHEDULING_PENDING'} else {'NOT_FULLY_MEASURED_REQUIRES_RUNTIME_SOAK_TELEMETRY_FAILOVER_AND_MEMORY_PRESSURE'}
            game_e2e=$game.status
            unified_ui=if ($browserE2EStatus -eq 'PASS' -and $workspaceWriteBrowserE2EStatus -eq 'PASS' -and $assetStudioE2EStatus -eq 'PASS' -and $frontendPass) {'FRONTEND_TRACE_REPLAY_WORKSPACE_APPROVAL_ROLLBACK_AND_ARTIFACT_READBACK_PASS'} elseif ($frontendPass) {'FRONTEND_LINT_BUILD_PASS_BROWSER_E2E_PENDING'} else {'NOT_VERIFIED_OR_SKIPPED'}
            cross_system_intelligence=if ($backendPass -and $crossSystemLedgerE2EStatus -eq 'PASS') {'BACKEND_SUITE_AND_DISPOSABLE_PRODUCER_LEDGER_RECONCILIATION_E2E_PASS_LONGITUDINAL_PRODUCER_COVERAGE_PENDING'} elseif ($backendPass) {'BACKEND_SUITE_PASS_LEDGER_INTEGRATION_E2E_PENDING'} else {'NOT_VERIFIED'}
        }
        commands=@($results)
        limitations=@(
            'Backend and Asset Agent suites are not independent certification of every domain.',
            'Frontend lint/build do not prove browser workflow behavior; opt-in browser E2E checks remain separate.',
            'The Asset Agent pairing lifecycle probe exercises the backend API contract with a temporary revoked Agent; it does not launch the real local Agent process or prove desktop-session reconnect.',
            'Cross-System Ledger E2E appends exactly two immutable UI namespace events to the explicitly confirmed disposable Workspace Project; preserve their IDs and report.',
            'Asset Agent tests do not prove Blender generation, OS sandboxing, or GLB re-import behavior.',
            'Runtime VRAM, KV cache, latency percentiles, throughput, failover soak, and memory-pressure behavior require the optional runtime soak and additional Backend-level tests.',
            'The AppContainer boundary probe is diagnostic only. The supervisor lifecycle acceptance exercises actual worker creation, Job Object containment, normal/abnormal exit, and crash ACL recovery, but a live Blender job and broader network-boundary certification remain separate gates.',
            'The direct runtime soak does not exercise the Backend SQLite admission path or primary/failover transitions.',
            'The CRAI-owned Game E2E SDK validates the evidence contract; engine-specific adapter execution and real project evidence remain separate gates. A real game project is optional and does not downgrade reusable platform acceptance to PARTIAL.',
            'Game test-name coverage is structural only; project-owned assertions determine actual coverage.'
        )
    }
    $destination = if ([IO.Path]::IsPathRooted($OutputPath)) {[IO.Path]::GetFullPath($OutputPath)} else {[IO.Path]::GetFullPath((Join-Path $RepositoryRoot $OutputPath))}
    $destinationDirectory = Split-Path -Parent $destination
    if (-not (Test-Path -LiteralPath $destinationDirectory)) { New-Item -ItemType Directory -Path $destinationDirectory -Force | Out-Null }
    $report | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $destination -Encoding UTF8
    Write-Host "Overall: $overall"
    Write-Host "Report: $destination"
    if ($overall -eq 'FAIL') { exit 2 }
    if ($overall -eq 'PARTIAL') { exit 3 }
}
finally {
    if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue }
}