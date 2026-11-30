[CmdletBinding()]
param(
    [switch]$SkipUpdate,
    [switch]$SkipFrontendInstall,
    [switch]$UpdateOnly,
    [switch]$ListTests,
    [Alias('Tests')]
    [string[]]$Test = @()
)

$ErrorActionPreference = 'Stop'
$RepoRoot = $PSScriptRoot
$LogDirectory = Join-Path $env:LOCALAPPDATA 'CRAI\logs'
New-Item -ItemType Directory -Path $LogDirectory -Force | Out-Null
$RunStamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
$LogPath = Join-Path $LogDirectory ("Update-CRAI-{0}.log" -f $RunStamp)
$DiagnosticsLogPath = [System.IO.Path]::ChangeExtension($LogPath, '.diagnostics.txt')
$Results = New-Object System.Collections.Generic.List[object]
$TranscriptStarted = $false
$RunStatus = 'STARTED'
$InitialScriptHash = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash

$AvailableTests = @(
    'BackendFormat',
    'BackendDependencyRefresh',
    'BackendUnit',
    'BackendRelease',
    'AssetPython',
    'AssetRustFormat',
    'AssetRustTest',
    'AssetRustCheck',
    'FrontendInstall',
    'FrontendLint',
    'FrontendBuild'
)

if ($ListTests) {
    Write-Host 'Available CRAI validation tests:'
    $AvailableTests | ForEach-Object { Write-Host ("  {0}" -f $_) }
    Write-Host ''
    Write-Host 'Examples:'
    Write-Host '  .\Update-CRAI.ps1 -Test BackendUnit'
    Write-Host '  .\Update-CRAI.ps1 -Test BackendUnit,FrontendBuild'
    Write-Host '  .\Update-CRAI.ps1 -Test All'
    Write-Host '  .\Update-CRAI.ps1 -UpdateOnly'
    exit 0
}

function Add-Diagnostic {
    param([string]$Message)
    Add-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value $Message
}

function ConvertTo-ProcessArgument {
    param([AllowEmptyString()][string]$Argument)

    if ($null -eq $Argument) { return '""' }
    if ($Argument.Length -gt 0 -and $Argument -notmatch '[\s"]') { return $Argument }

    $builder = New-Object System.Text.StringBuilder
    [void]$builder.Append('"')
    $backslashes = 0
    foreach ($character in $Argument.ToCharArray()) {
        if ($character -eq '\') {
            $backslashes++
            continue
        }
        if ($character -eq '"') {
            if ($backslashes -gt 0) {
                [void]$builder.Append(('\' * ($backslashes * 2)))
            }
            [void]$builder.Append('\"')
            $backslashes = 0
            continue
        }
        if ($backslashes -gt 0) {
            [void]$builder.Append(('\' * $backslashes))
            $backslashes = 0
        }
        [void]$builder.Append($character)
    }
    if ($backslashes -gt 0) {
        [void]$builder.Append(('\' * ($backslashes * 2)))
    }
    [void]$builder.Append('"')
    return $builder.ToString()
}

function ConvertTo-SafeGitLabText {
    param([AllowNull()][string]$Text, [string]$Token)
    if ($null -eq $Text) { return '' }
    if (-not [string]::IsNullOrEmpty($Token)) {
        $Text = $Text.Replace($Token, '[REDACTED]')
    }
    return $Text
}

function Invoke-GitLabRequest {
    param(
        [string]$Uri,
        [string]$Method,
        [string]$Token,
        [string]$Body,
        [ValidateSet('PrivateToken', 'Bearer')]
        [string]$AuthMode = 'PrivateToken'
    )

    $result = [ordered]@{
        StatusCode = 0
        Content = ''
        Headers = $null
        Error = ''
    }

    try {
        $headers = @{ Accept = 'application/json' }
        if ($AuthMode -eq 'Bearer') {
            $headers.Authorization = 'Bearer ' + $Token
        }
        else {
            $headers['PRIVATE-TOKEN'] = $Token
        }

        $parameters = @{
            Uri = $Uri
            Method = $Method
            Headers = $headers
            UseBasicParsing = $true
            TimeoutSec = 120
            ErrorAction = 'Stop'
        }
        if (-not [string]::IsNullOrEmpty($Body)) {
            $parameters.ContentType = 'application/json; charset=utf-8'
            $parameters.Body = $Body
        }

        $response = Invoke-WebRequest @parameters
        $result.StatusCode = [int]$response.StatusCode
        $result.Content = [string]$response.Content
        $result.Headers = $response.Headers
    }
    catch {
        $result.Error = ConvertTo-SafeGitLabText -Text $_.Exception.Message -Token $Token
        $webResponse = $_.Exception.Response
        if ($null -ne $webResponse) {
            try {
                $result.StatusCode = [int]$webResponse.StatusCode
                $result.Headers = $webResponse.Headers
                if ($webResponse -is [System.Net.HttpWebResponse]) {
                    $stream = $webResponse.GetResponseStream()
                    if ($null -ne $stream) {
                        $reader = New-Object System.IO.StreamReader($stream)
                        try { $result.Content = $reader.ReadToEnd() }
                        finally {
                            $reader.Dispose()
                            $stream.Dispose()
                        }
                    }
                }
                elseif ($null -ne $webResponse.Content) {
                    $result.Content = $webResponse.Content.ReadAsStringAsync().GetAwaiter().GetResult()
                }
            }
            catch {
                $result.Error += '; response body read failed: ' + (ConvertTo-SafeGitLabText -Text $_.Exception.Message -Token $Token)
            }
        }
    }

    $result.Content = ConvertTo-SafeGitLabText -Text ([string]$result.Content) -Token $Token
    return [pscustomobject]$result
}

function Add-GitLabResponseHeadersToDiagnostics {
    param($Headers, [string]$Token)

    if ($null -eq $Headers) { return }
    foreach ($headerName in @('WWW-Authenticate', 'X-Request-Id', 'X-GitLab-Meta')) {
        try {
            $headerValue = [string]$Headers[$headerName]
            if (-not [string]::IsNullOrWhiteSpace($headerValue)) {
                $safeValue = ConvertTo-SafeGitLabText -Text $headerValue -Token $Token
                Add-Diagnostic ("[UPLOAD-HEADER] {0}: {1}" -f $headerName, $safeValue)
            }
        }
        catch { }
    }
}

function Test-GitLabLogUploadAccess {
    param(
        [string]$ApiBase,
        [string]$Project,
        [string]$Branch,
        [string]$Token
    )

    $userUri = $ApiBase.TrimEnd('/') + '/user'
    $authModes = @('PrivateToken', 'Bearer')
    $identity = $null
    $selectedAuthMode = $null
    $lastResponse = $null

    foreach ($mode in $authModes) {
        $candidate = Invoke-GitLabRequest -Uri $userUri -Method 'GET' -Token $Token -AuthMode $mode
        $lastResponse = $candidate
        if ($candidate.StatusCode -eq 200) {
            try { $identity = $candidate.Content | ConvertFrom-Json }
            catch { $identity = $null }
            if ($null -ne $identity -and $identity.id) {
                $selectedAuthMode = $mode
                break
            }
        }
        if ($candidate.StatusCode -ne 401) { break }
    }

    if ($null -eq $identity -or [string]::IsNullOrWhiteSpace($selectedAuthMode)) {
        $safeBody = [string]$lastResponse.Content
        if ($safeBody.Length -gt 1500) { $safeBody = $safeBody.Substring(0, 1500) }
        Add-Diagnostic ("[UPLOAD-PREFLIGHT-FAIL] Token identity validation failed. HTTP {0}." -f $lastResponse.StatusCode)
        Add-GitLabResponseHeadersToDiagnostics -Headers $lastResponse.Headers -Token $Token
        if (-not [string]::IsNullOrWhiteSpace($safeBody)) {
            Add-Diagnostic ("[UPLOAD-PREFLIGHT-RESPONSE] " + $safeBody)
        }
        if ($lastResponse.StatusCode -eq 401) {
            Add-Diagnostic '[UPLOAD-PREFLIGHT-HINT] Token is invalid/expired or is not accepted in either supported auth header.'
        }
        elseif ($lastResponse.StatusCode -eq 403) {
            Add-Diagnostic '[UPLOAD-PREFLIGHT-HINT] Token authenticated but cannot read the current-user API. Verify token type and API scopes; a Personal Access Token with api scope is recommended.'
        }
        else {
            Add-Diagnostic '[UPLOAD-PREFLIGHT-HINT] Check API URL, network access, token type, and GitLab API permissions.'
        }
        return [pscustomobject]@{ Allowed = $false; AuthMode = $null; Username = $null; UserId = $null }
    }

    $encodedProject = [Uri]::EscapeDataString($Project)
    $encodedBranch = [Uri]::EscapeDataString($Branch)
    $branchUri = $ApiBase.TrimEnd('/') + '/projects/' + $encodedProject + '/repository/branches/' + $encodedBranch
    $branchResponse = Invoke-GitLabRequest -Uri $branchUri -Method 'GET' -Token $Token -AuthMode $selectedAuthMode

    if ($branchResponse.StatusCode -ne 200) {
        $safeBody = [string]$branchResponse.Content
        if ($safeBody.Length -gt 1500) { $safeBody = $safeBody.Substring(0, 1500) }
        Add-Diagnostic ("[UPLOAD-PREFLIGHT-FAIL] Could not inspect target branch permissions. HTTP {0}." -f $branchResponse.StatusCode)
        Add-GitLabResponseHeadersToDiagnostics -Headers $branchResponse.Headers -Token $Token
        if (-not [string]::IsNullOrWhiteSpace($safeBody)) {
            Add-Diagnostic ("[UPLOAD-PREFLIGHT-RESPONSE] " + $safeBody)
        }
        Add-Diagnostic '[UPLOAD-PREFLIGHT-HINT] Confirm the project path, token read_api/api permission, and access to the target repository.'
        return [pscustomobject]@{ Allowed = $false; AuthMode = $selectedAuthMode; Username = $identity.username; UserId = $identity.id }
    }

    try { $branchInfo = $branchResponse.Content | ConvertFrom-Json }
    catch { $branchInfo = $null }

    if ($null -eq $branchInfo -or $branchInfo.can_push -ne $true) {
        Add-Diagnostic ("[UPLOAD-PREFLIGHT-FAIL] Token identity '{0}' (id {1}) cannot push to protected branch '{2}'." -f $identity.username, $identity.id, $Branch)
        Add-Diagnostic '[UPLOAD-PREFLIGHT-HINT] Update the GitLab protected-branch Allowed to push policy or use a token owned by a user permitted to push. The updater will not bypass branch protection.'
        return [pscustomobject]@{ Allowed = $false; AuthMode = $selectedAuthMode; Username = $identity.username; UserId = $identity.id }
    }

    $authLabel = if ($selectedAuthMode -eq 'Bearer') { 'Bearer' } else { 'PRIVATE-TOKEN' }
    Add-Diagnostic ("[UPLOAD-PREFLIGHT] Token identity: {0} (id {1}); branch: {2}; can_push=true; auth={3}" -f $identity.username, $identity.id, $Branch, $authLabel)
    return [pscustomobject]@{ Allowed = $true; AuthMode = $selectedAuthMode; Username = $identity.username; UserId = $identity.id }
}

function Publish-RunLogs {
    param([string[]]$Paths, [string]$Status)

    $token = [Environment]::GetEnvironmentVariable('CRAI_GITLAB_TOKEN')
    if ([string]::IsNullOrWhiteSpace($token)) {
        $message = '[UPLOAD-SKIP] CRAI_GITLAB_TOKEN is not configured. Local logs were preserved.'
        Write-Warning $message
        Add-Diagnostic $message
        return $false
    }

    $project = [Environment]::GetEnvironmentVariable('CRAI_GITLAB_PROJECT')
    $branch = [Environment]::GetEnvironmentVariable('CRAI_GITLAB_BRANCH')
    $apiBase = [Environment]::GetEnvironmentVariable('CRAI_GITLAB_API_URL')
    if ([string]::IsNullOrWhiteSpace($project)) { $project = 'jim186918/CRAI' }
    if ([string]::IsNullOrWhiteSpace($branch)) { $branch = 'master' }
    if ([string]::IsNullOrWhiteSpace($apiBase)) { $apiBase = 'https://gitlab.com/api/v4' }

    if ($branch -ne 'master') {
        $message = "[UPLOAD-FAIL] Refusing to publish logs to non-master branch '$branch'."
        Write-Warning $message
        Add-Diagnostic $message
        return $false
    }

    $preflight = Test-GitLabLogUploadAccess -ApiBase $apiBase -Project $project -Branch $branch -Token $token
    if (-not $preflight.Allowed) {
        Write-Warning '[UPLOAD-FAIL] GitLab preflight rejected log publishing. Local logs were preserved.'
        return $false
    }

    $actions = @()
    $maxBytes = 8MB
    foreach ($path in $Paths) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "Log file is missing: $path"
        }

        $bytes = [System.IO.File]::ReadAllBytes($path)
        if ($bytes.Length -gt $maxBytes) {
            $offset = $bytes.Length - [int]$maxBytes
            $tail = [System.Text.Encoding]::UTF8.GetString($bytes, $offset, [int]$maxBytes)
            $content = '[NOTICE] Uploaded tail only. Full log remains local: ' + $path + [Environment]::NewLine + $tail
        }
        else {
            $content = [System.Text.Encoding]::UTF8.GetString($bytes)
        }

        $actions += @{
            action = 'create'
            file_path = 'update-logs/' + (Split-Path -Leaf $path)
            content = $content
            encoding = 'text'
        }
    }

    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $encodedProject = [Uri]::EscapeDataString($project)
    $uri = $apiBase.TrimEnd('/') + '/projects/' + $encodedProject + '/repository/commits'
    $payload = @{
        branch = $branch
        commit_message = "chore(update): upload Windows updater logs ($Status) [skip ci]"
        actions = $actions
    }
    $json = $payload | ConvertTo-Json -Depth 8 -Compress
    $response = Invoke-GitLabRequest -Uri $uri -Method 'POST' -Token $token -Body $json -AuthMode $preflight.AuthMode

    if ($response.StatusCode -in @(200, 201)) {
        $commit = 'created'
        try {
            $parsed = $response.Content | ConvertFrom-Json
            if ($parsed.short_id) { $commit = $parsed.short_id }
            elseif ($parsed.id) { $commit = $parsed.id.Substring(0, 8) }
        }
        catch { }
        $message = "[UPLOAD-SUCCESS] Uploaded $($actions.Count) log files to $branch. Commit: $commit"
        Write-Host $message -ForegroundColor Green
        Add-Diagnostic $message
        return $true
    }

    $bodyText = [string]$response.Content
    if ($bodyText.Length -gt 3000) { $bodyText = $bodyText.Substring(0, 3000) }
    $message = "[UPLOAD-FAIL] GitLab commit API returned HTTP $($response.StatusCode)."
    Write-Warning $message
    Add-Diagnostic $message
    if (-not [string]::IsNullOrWhiteSpace($bodyText)) {
        Add-Diagnostic ("[UPLOAD-RESPONSE] " + $bodyText)
    }
    if (-not [string]::IsNullOrWhiteSpace($response.Error)) {
        Add-Diagnostic ("[UPLOAD-TRANSPORT] " + $response.Error)
    }
    Add-GitLabResponseHeadersToDiagnostics -Headers $response.Headers -Token $token

    if ($response.StatusCode -eq 401) {
        Add-Diagnostic '[UPLOAD-HINT] Token is invalid, expired, or not accepted. Recreate/refresh the GitLab token.'
    }
    elseif ($response.StatusCode -eq 403) {
        if ($bodyText -match '(?i)protected branch|not allowed to push') {
            Add-Diagnostic '[UPLOAD-HINT] GitLab rejected the commit because the token identity cannot push to the protected target branch. Check master protected-branch Allowed to push settings and the token owner role.'
        }
        elseif ($bodyText -match '(?i)scope|insufficient_scope|not enough permissions') {
            Add-Diagnostic '[UPLOAD-HINT] Token permissions are insufficient. The Repository Commits API requires a Personal Access Token with api write scope.'
        }
        else {
            Add-Diagnostic ("[UPLOAD-HINT] Preflight confirmed identity '{0}' (id {1}) and branch can_push=true. A Commit API 403 therefore points to API write scope/policy enforcement or a server-side restriction. Verify that the Personal Access Token has api scope and inspect the response body above." -f $preflight.Username, $preflight.UserId)
        }
    }
    return $false
}

function Invoke-Check {
    param(
        [string]$Name,
        [string]$Command,
        [string[]]$Arguments,
        [string]$WorkingDirectory
    )

    Write-Host ''
    Write-Host ("========== {0} ==========" -f $Name) -ForegroundColor Cyan

    $exitCode = 1
    $checkId = [Guid]::NewGuid().ToString('N')
    $stdoutPath = Join-Path $LogDirectory ("check-{0}.stdout.tmp" -f $checkId)
    $stderrPath = Join-Path $LogDirectory ("check-{0}.stderr.tmp" -f $checkId)

    $processCommand = $Command
    $processArguments = @($Arguments)
    if ([IO.Path]::GetExtension($Command) -ieq '.ps1') {
        $processCommand = Join-Path $PSHOME 'powershell.exe'
        $processArguments = @(
            '-NoLogo', '-NoProfile', '-NonInteractive',
            '-ExecutionPolicy', 'Bypass', '-File', $Command
        ) + $Arguments
    }

    $argumentText = (($processArguments | ForEach-Object {
        ConvertTo-ProcessArgument -Argument ([string]$_)
    }) -join ' ')

    Add-Diagnostic @(
        ''
        ("[{0}] {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $Name)
        ("Working directory: {0}" -f $WorkingDirectory)
        ("Command: {0} {1}" -f $processCommand, $argumentText)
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
            Add-Diagnostic ("--- {0} ---" -f $stream.Name)
            if (-not [string]::IsNullOrEmpty($streamOutput)) {
                Add-Diagnostic $streamOutput
            }
            Remove-Item -LiteralPath $stream.Path -Force
        }
    }

    $status = if ($exitCode -eq 0) { 'PASS' } else { 'FAIL' }
    $Results.Add([pscustomobject]@{ Name = $Name; Status = $status; ExitCode = $exitCode })
    Add-Diagnostic ("Result: {0} (exit {1})" -f $status, $exitCode)
    Write-Host ("{0}: {1} (exit {2})" -f $Name, $status, $exitCode) -ForegroundColor $(if ($exitCode -eq 0) { 'Green' } else { 'Red' })
    return ($exitCode -eq 0)
}

function Select-ValidationTests {
    param([string[]]$Requested)

    if ($Requested.Count -gt 0) {
        if ($Requested.Count -eq 1 -and $Requested[0] -ieq 'All') {
            return @($AvailableTests)
        }
        $selected = @()
        foreach ($name in $Requested) {
            $normalized = $name.Trim()
            if ($normalized -ieq 'All') { return @($AvailableTests) }
            $match = @($AvailableTests | Where-Object { $_ -ieq $normalized })
            if ($match.Count -eq 0) {
                throw "Unknown test '$normalized'. Use -ListTests to see valid names."
            }
            if ($selected -notcontains $match[0]) { $selected += $match[0] }
        }
        return $selected
    }

    if ($UpdateOnly) { return @() }

    $interactive = $false
    try { $interactive = [Environment]::UserInteractive -and -not [Console]::IsInputRedirected }
    catch { $interactive = $false }

    if (-not $interactive) {
        Write-Host '[INFO] Non-interactive execution: selecting all validation tests.'
        return @($AvailableTests)
    }

    # Parallel arrays avoid inline hashtable parsing edge cases in Windows PowerShell 5.1.
    $menuNumbers = @('1', '2', '3', '4', '5', '6', '7', '8', '9', '10', '11', '12')
    $menuNames = @(
        'All',
        'BackendFormat',
        'BackendDependencyRefresh',
        'BackendUnit',
        'BackendRelease',
        'AssetPython',
        'AssetRustFormat',
        'AssetRustTest',
        'AssetRustCheck',
        'FrontendInstall',
        'FrontendLint',
        'FrontendBuild'
    )
    $menuDescriptions = @(
        'All validation tests',
        'Backend Rust format check',
        'Backend dependency refresh / cargo check',
        'Backend unit tests',
        'Backend release build',
        'Asset Agent Python tests',
        'Asset Agent Rust format check',
        'Asset Agent Rust tests',
        'Asset Agent Rust check',
        'Frontend npm ci',
        'Frontend lint',
        'Frontend production build'
    )

    Write-Host ''
    Write-Host '========== CRAI Validation Menu =========='
    for ($index = 0; $index -lt $menuNumbers.Count; $index++) {
        Write-Host ("  {0,2}) {1}" -f $menuNumbers[$index], $menuDescriptions[$index])
    }
    Write-Host '  0) Update only (skip validation)'
    Write-Host ''
    $choice = Read-Host 'Select one or more numbers separated by commas (example: 4,11), or A for all'
    if ([string]::IsNullOrWhiteSpace($choice) -or $choice.Trim() -eq '0') { return @() }
    if ($choice.Trim() -match '^(?i:a|all)$') { return @($AvailableTests) }

    $selected = @()
    foreach ($number in ($choice -split ',' | ForEach-Object { $_.Trim() })) {
        $menuIndex = [array]::IndexOf($menuNumbers, $number)
        if ($menuIndex -lt 0) { throw "Invalid menu selection '$number'." }
        $selectedName = $menuNames[$menuIndex]
        if ($selectedName -eq 'All') { return @($AvailableTests) }
        if ($selected -notcontains $selectedName) { $selected += $selectedName }
    }
    return $selected
}

try {
    Start-Transcript -Path $LogPath -Force
    $TranscriptStarted = $true
    Set-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value ("CRAI validation diagnostics | {0}" -f (Get-Date -Format o))

    $Git = (Get-Command git -ErrorAction Stop).Source
    $root = (& $Git -C $RepoRoot rev-parse --show-toplevel 2>$null)
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($root)) {
        throw "Script directory is not a Git repository: $RepoRoot"
    }
    if (([IO.Path]::GetFullPath($root.Trim())) -ne ([IO.Path]::GetFullPath($RepoRoot))) {
        throw 'Run this script from the CRAI repository root.'
    }

    $currentBranch = (& $Git -C $RepoRoot branch --show-current).Trim()
    if ($LASTEXITCODE -ne 0 -or $currentBranch -ne 'master') {
        throw "Current branch must be master. Current branch: $currentBranch"
    }

    if (-not $SkipUpdate) {
        Write-Host 'Fetching origin/master...'
        & $Git -C $RepoRoot fetch origin master
        if ($LASTEXITCODE -ne 0) { throw 'git fetch failed.' }
    }

    $dirty = @(& $Git -C $RepoRoot status --porcelain)
    if ($LASTEXITCODE -ne 0) { throw 'Could not inspect Git working tree.' }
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
        throw ("Uncommitted source changes detected. Preserve or commit them before updating:" + [Environment]::NewLine + $details)
    }
    if ($dirty.Count -gt 0) {
        Write-Warning 'Cargo.lock changes detected. They will be preserved; the updater will not reset or clean them.'
    }

    if (-not $SkipUpdate) {
        & $Git -C $RepoRoot merge-base --is-ancestor HEAD origin/master
        if ($LASTEXITCODE -ne 0) {
            throw 'Local master is not an ancestor of origin/master. Refusing to merge divergent history.'
        }
        & $Git -C $RepoRoot merge --ff-only origin/master
        if ($LASTEXITCODE -ne 0) { throw 'Fast-forward update failed. Local changes were not discarded.' }
    }

    Write-Host ("Repository: {0}" -f $RepoRoot)
    Write-Host ("HEAD: {0}" -f ((& $Git -C $RepoRoot rev-parse --short HEAD).Trim()))

    $updatedScriptHash = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash
    if ($updatedScriptHash -ne $InitialScriptHash) {
        Write-Host '[INFO] Update-CRAI.ps1 changed during update. Restarting with the new version.'
        if ($TranscriptStarted) {
            Stop-Transcript | Out-Null
            $TranscriptStarted = $false
        }
        $restartArgs = @('-NoLogo', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $PSCommandPath)
        if ($SkipUpdate) { $restartArgs += '-SkipUpdate' }
        if ($SkipFrontendInstall) { $restartArgs += '-SkipFrontendInstall' }
        if ($UpdateOnly) { $restartArgs += '-UpdateOnly' }
        if ($ListTests) { $restartArgs += '-ListTests' }
        if (@($Test).Count -gt 0) {
            $restartArgs += '-Test'
            $restartArgs += @($Test)
        }
        $restartText = ($restartArgs | ForEach-Object { ConvertTo-ProcessArgument -Argument ([string]$_) }) -join ' '
        $restartProcess = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList $restartText -NoNewWindow -Wait -PassThru
        $RunStatus = 'RESTARTED'
        exit [int]$restartProcess.ExitCode
    }

    $selectedTests = @(Select-ValidationTests -Requested @($Test))
    if ($SkipFrontendInstall) {
        $selectedTests = @($selectedTests | Where-Object { $_ -ne 'FrontendInstall' })
    }

    Write-Host ''
    if ($selectedTests.Count -eq 0) {
        Write-Host '[INFO] Update completed. No validation tests selected.'
    }
    else {
        Write-Host ("[INFO] Selected tests: {0}" -f ($selectedTests -join ', '))
    }

    $needsCargo = @($selectedTests | Where-Object { $_ -match '^(Backend|AssetRust)' }).Count -gt 0
    $needsNpm = @($selectedTests | Where-Object { $_ -match '^Frontend' }).Count -gt 0
    $needsPython = $selectedTests -contains 'AssetPython'

    if ($needsCargo) { $Cargo = (Get-Command cargo -ErrorAction Stop).Source }
    if ($needsNpm) {
        $npmCommand = Get-Command npm.cmd -ErrorAction SilentlyContinue
        if (-not $npmCommand) { $npmCommand = Get-Command npm -ErrorAction Stop }
        $Npm = $npmCommand.Source
    }
    if ($needsPython) {
        $pythonPrefix = @()
        if (Get-Command py -ErrorAction SilentlyContinue) {
            $Python = (Get-Command py).Source
            $pythonPrefix = @('-3')
        }
        elseif (Get-Command python3 -ErrorAction SilentlyContinue) {
            $Python = (Get-Command python3).Source
        }
        elseif (Get-Command python -ErrorAction SilentlyContinue) {
            $Python = (Get-Command python).Source
        }
        else {
            throw 'AssetPython was selected, but no Python interpreter (py, python3, python) was found.'
        }
    }

    foreach ($testName in $selectedTests) {
        switch ($testName) {
            'BackendFormat' {
                [void](Invoke-Check 'Backend Rust format' $Cargo @('fmt', '--manifest-path', 'backend/Cargo.toml', '--', '--check') $RepoRoot)
            }
            'BackendDependencyRefresh' {
                [void](Invoke-Check 'Backend dependency lockfile refresh' $Cargo @('check', '--manifest-path', 'backend/Cargo.toml') $RepoRoot)
            }
            'BackendUnit' {
                [void](Invoke-Check 'Backend unit tests' $Cargo @('test', '--manifest-path', 'backend/Cargo.toml', '--locked') $RepoRoot)
            }
            'BackendRelease' {
                [void](Invoke-Check 'Backend release build' $Cargo @('build', '--manifest-path', 'backend/Cargo.toml', '--release', '--locked') $RepoRoot)
            }
            'AssetPython' {
                [void](Invoke-Check 'Asset Agent Python tests' $Python ($pythonPrefix + @('-m', 'unittest', 'discover', '-s', 'asset-agent/tests', '-v')) $RepoRoot)
            }
            'AssetRustFormat' {
                [void](Invoke-Check 'Asset Agent Rust format' $Cargo @('fmt', '--manifest-path', 'asset-agent/Cargo.toml', '--', '--check') $RepoRoot)
            }
            'AssetRustTest' {
                [void](Invoke-Check 'Asset Agent Rust tests' $Cargo @('test', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot)
            }
            'AssetRustCheck' {
                [void](Invoke-Check 'Asset Agent Rust check' $Cargo @('check', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot)
            }
            'FrontendInstall' {
                [void](Invoke-Check 'Frontend npm ci' $Npm @('ci', '--prefix', 'frontend') $RepoRoot)
            }
            'FrontendLint' {
                [void](Invoke-Check 'Frontend lint' $Npm @('run', 'lint', '--prefix', 'frontend') $RepoRoot)
            }
            'FrontendBuild' {
                [void](Invoke-Check 'Frontend production build' $Npm @('run', 'build', '--prefix', 'frontend') $RepoRoot)
            }
        }
    }

    Write-Host ''
    Write-Host '========== VALIDATION SUMMARY ==========' -ForegroundColor Cyan
    if ($Results.Count -gt 0) { $Results | Format-Table -AutoSize }
    $failed = @($Results | Where-Object { $_.Status -eq 'FAIL' }).Count
    $passed = @($Results | Where-Object { $_.Status -eq 'PASS' }).Count
    Write-Host ("Passed: {0}; Failed: {1}" -f $passed, $failed)
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)

    if ($failed -gt 0) {
        $RunStatus = 'FAILED'
        exit 1
    }
    $RunStatus = 'SUCCEEDED'
}
catch {
    $RunStatus = 'FAILED'
    Write-Host ("FATAL: {0}" -f $_.Exception.Message) -ForegroundColor Red
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)
    exit 1
}
finally {
    if ($TranscriptStarted) {
        try { Stop-Transcript | Out-Null }
        catch { Write-Warning ("Could not stop transcript cleanly: {0}" -f $_.Exception.Message) }
        $TranscriptStarted = $false
    }
    try {
        if (-not (Test-Path -LiteralPath $LogPath)) {
            Set-Content -LiteralPath $LogPath -Encoding UTF8 -Value 'CRAI updater transcript could not be started.'
        }
        if (-not (Test-Path -LiteralPath $DiagnosticsLogPath)) {
            Set-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value 'CRAI updater diagnostics'
        }
        Add-Diagnostic ("Run status: {0}" -f $RunStatus)
        Add-Diagnostic ("Finished: {0}" -f (Get-Date -Format o))
        [void](Publish-RunLogs -Paths @($LogPath, $DiagnosticsLogPath) -Status $RunStatus)
    }
    catch {
        Write-Warning ("[UPLOAD-FAIL] Log publishing error. Local logs were preserved: {0}" -f $_.Exception.Message)
    }
}
) { return @($AvailableTests) }

    $selected = @()
    foreach ($number in ($choice -split ',' | ForEach-Object { $_.Trim() })) {
        $menuIndex = [array]::IndexOf($menuNumbers, $number)
        if ($menuIndex -lt 0) { throw "Invalid menu selection '$number'." }
        $selectedName = $menuNames[$menuIndex]
        if ($selectedName -eq 'All') { return @($AvailableTests) }
        if ($selected -notcontains $selectedName) { $selected += $selectedName }
    }
    return $selected
}

try {
    Start-Transcript -Path $LogPath -Force
    $TranscriptStarted = $true
    Set-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value ("CRAI validation diagnostics | {0}" -f (Get-Date -Format o))

    $Git = (Get-Command git -ErrorAction Stop).Source
    $root = (& $Git -C $RepoRoot rev-parse --show-toplevel 2>$null)
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($root)) {
        throw "Script directory is not a Git repository: $RepoRoot"
    }
    if (([IO.Path]::GetFullPath($root.Trim())) -ne ([IO.Path]::GetFullPath($RepoRoot))) {
        throw 'Run this script from the CRAI repository root.'
    }

    $currentBranch = (& $Git -C $RepoRoot branch --show-current).Trim()
    if ($LASTEXITCODE -ne 0 -or $currentBranch -ne 'master') {
        throw "Current branch must be master. Current branch: $currentBranch"
    }

    if (-not $SkipUpdate) {
        Write-Host 'Fetching origin/master...'
        & $Git -C $RepoRoot fetch origin master
        if ($LASTEXITCODE -ne 0) { throw 'git fetch failed.' }
    }

    $dirty = @(& $Git -C $RepoRoot status --porcelain)
    if ($LASTEXITCODE -ne 0) { throw 'Could not inspect Git working tree.' }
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
        throw ("Uncommitted source changes detected. Preserve or commit them before updating:" + [Environment]::NewLine + $details)
    }
    if ($dirty.Count -gt 0) {
        Write-Warning 'Cargo.lock changes detected. They will be preserved; the updater will not reset or clean them.'
    }

    if (-not $SkipUpdate) {
        & $Git -C $RepoRoot merge-base --is-ancestor HEAD origin/master
        if ($LASTEXITCODE -ne 0) {
            throw 'Local master is not an ancestor of origin/master. Refusing to merge divergent history.'
        }
        & $Git -C $RepoRoot merge --ff-only origin/master
        if ($LASTEXITCODE -ne 0) { throw 'Fast-forward update failed. Local changes were not discarded.' }
    }

    Write-Host ("Repository: {0}" -f $RepoRoot)
    Write-Host ("HEAD: {0}" -f ((& $Git -C $RepoRoot rev-parse --short HEAD).Trim()))

    $updatedScriptHash = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash
    if ($updatedScriptHash -ne $InitialScriptHash) {
        Write-Host '[INFO] Update-CRAI.ps1 changed during update. Restarting with the new version.'
        if ($TranscriptStarted) {
            Stop-Transcript | Out-Null
            $TranscriptStarted = $false
        }
        $restartArgs = @('-NoLogo', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $PSCommandPath)
        if ($SkipUpdate) { $restartArgs += '-SkipUpdate' }
        if ($SkipFrontendInstall) { $restartArgs += '-SkipFrontendInstall' }
        if ($UpdateOnly) { $restartArgs += '-UpdateOnly' }
        if ($ListTests) { $restartArgs += '-ListTests' }
        if (@($Test).Count -gt 0) {
            $restartArgs += '-Test'
            $restartArgs += @($Test)
        }
        $restartText = ($restartArgs | ForEach-Object { ConvertTo-ProcessArgument -Argument ([string]$_) }) -join ' '
        $restartProcess = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList $restartText -NoNewWindow -Wait -PassThru
        $RunStatus = 'RESTARTED'
        exit [int]$restartProcess.ExitCode
    }

    $selectedTests = @(Select-ValidationTests -Requested @($Test))
    if ($SkipFrontendInstall) {
        $selectedTests = @($selectedTests | Where-Object { $_ -ne 'FrontendInstall' })
    }

    Write-Host ''
    if ($selectedTests.Count -eq 0) {
        Write-Host '[INFO] Update completed. No validation tests selected.'
    }
    else {
        Write-Host ("[INFO] Selected tests: {0}" -f ($selectedTests -join ', '))
    }

    $needsCargo = @($selectedTests | Where-Object { $_ -match '^(Backend|AssetRust)' }).Count -gt 0
    $needsNpm = @($selectedTests | Where-Object { $_ -match '^Frontend' }).Count -gt 0
    $needsPython = $selectedTests -contains 'AssetPython'

    if ($needsCargo) { $Cargo = (Get-Command cargo -ErrorAction Stop).Source }
    if ($needsNpm) {
        $npmCommand = Get-Command npm.cmd -ErrorAction SilentlyContinue
        if (-not $npmCommand) { $npmCommand = Get-Command npm -ErrorAction Stop }
        $Npm = $npmCommand.Source
    }
    if ($needsPython) {
        $pythonPrefix = @()
        if (Get-Command py -ErrorAction SilentlyContinue) {
            $Python = (Get-Command py).Source
            $pythonPrefix = @('-3')
        }
        elseif (Get-Command python3 -ErrorAction SilentlyContinue) {
            $Python = (Get-Command python3).Source
        }
        elseif (Get-Command python -ErrorAction SilentlyContinue) {
            $Python = (Get-Command python).Source
        }
        else {
            throw 'AssetPython was selected, but no Python interpreter (py, python3, python) was found.'
        }
    }

    foreach ($testName in $selectedTests) {
        switch ($testName) {
            'BackendFormat' {
                [void](Invoke-Check 'Backend Rust format' $Cargo @('fmt', '--manifest-path', 'backend/Cargo.toml', '--', '--check') $RepoRoot)
            }
            'BackendDependencyRefresh' {
                [void](Invoke-Check 'Backend dependency lockfile refresh' $Cargo @('check', '--manifest-path', 'backend/Cargo.toml') $RepoRoot)
            }
            'BackendUnit' {
                [void](Invoke-Check 'Backend unit tests' $Cargo @('test', '--manifest-path', 'backend/Cargo.toml', '--locked') $RepoRoot)
            }
            'BackendRelease' {
                [void](Invoke-Check 'Backend release build' $Cargo @('build', '--manifest-path', 'backend/Cargo.toml', '--release', '--locked') $RepoRoot)
            }
            'AssetPython' {
                [void](Invoke-Check 'Asset Agent Python tests' $Python ($pythonPrefix + @('-m', 'unittest', 'discover', '-s', 'asset-agent/tests', '-v')) $RepoRoot)
            }
            'AssetRustFormat' {
                [void](Invoke-Check 'Asset Agent Rust format' $Cargo @('fmt', '--manifest-path', 'asset-agent/Cargo.toml', '--', '--check') $RepoRoot)
            }
            'AssetRustTest' {
                [void](Invoke-Check 'Asset Agent Rust tests' $Cargo @('test', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot)
            }
            'AssetRustCheck' {
                [void](Invoke-Check 'Asset Agent Rust check' $Cargo @('check', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot)
            }
            'FrontendInstall' {
                [void](Invoke-Check 'Frontend npm ci' $Npm @('ci', '--prefix', 'frontend') $RepoRoot)
            }
            'FrontendLint' {
                [void](Invoke-Check 'Frontend lint' $Npm @('run', 'lint', '--prefix', 'frontend') $RepoRoot)
            }
            'FrontendBuild' {
                [void](Invoke-Check 'Frontend production build' $Npm @('run', 'build', '--prefix', 'frontend') $RepoRoot)
            }
        }
    }

    Write-Host ''
    Write-Host '========== VALIDATION SUMMARY ==========' -ForegroundColor Cyan
    if ($Results.Count -gt 0) { $Results | Format-Table -AutoSize }
    $failed = @($Results | Where-Object { $_.Status -eq 'FAIL' }).Count
    $passed = @($Results | Where-Object { $_.Status -eq 'PASS' }).Count
    Write-Host ("Passed: {0}; Failed: {1}" -f $passed, $failed)
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)

    if ($failed -gt 0) {
        $RunStatus = 'FAILED'
        exit 1
    }
    $RunStatus = 'SUCCEEDED'
}
catch {
    $RunStatus = 'FAILED'
    Write-Host ("FATAL: {0}" -f $_.Exception.Message) -ForegroundColor Red
    Write-Host ("Summary log: {0}" -f $LogPath)
    Write-Host ("Detailed command output: {0}" -f $DiagnosticsLogPath)
    exit 1
}
finally {
    if ($TranscriptStarted) {
        try { Stop-Transcript | Out-Null }
        catch { Write-Warning ("Could not stop transcript cleanly: {0}" -f $_.Exception.Message) }
        $TranscriptStarted = $false
    }
    try {
        if (-not (Test-Path -LiteralPath $LogPath)) {
            Set-Content -LiteralPath $LogPath -Encoding UTF8 -Value 'CRAI updater transcript could not be started.'
        }
        if (-not (Test-Path -LiteralPath $DiagnosticsLogPath)) {
            Set-Content -LiteralPath $DiagnosticsLogPath -Encoding UTF8 -Value 'CRAI updater diagnostics'
        }
        Add-Diagnostic ("Run status: {0}" -f $RunStatus)
        Add-Diagnostic ("Finished: {0}" -f (Get-Date -Format o))
        [void](Publish-RunLogs -Paths @($LogPath, $DiagnosticsLogPath) -Status $RunStatus)
    }
    catch {
        Write-Warning ("[UPLOAD-FAIL] Log publishing error. Local logs were preserved: {0}" -f $_.Exception.Message)
    }
}
