[CmdletBinding()]
param(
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

function Get-CurrentPowerShellExecutable {
    # Preserve the active engine: PowerShell 7 uses pwsh.exe, while
    # Windows PowerShell 5.1 uses powershell.exe.
    foreach ($name in @('pwsh.exe', 'powershell.exe')) {
        $candidate = Join-Path $PSHOME $name
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return $candidate
        }
    }
    throw "현재 PowerShell 실행 파일을 PSHOME에서 찾을 수 없습니다: $PSHOME"
}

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
        ResponseType = ''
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
        $result.ResponseType = $response.GetType().FullName
    }
    catch {
        $result.Error = ConvertTo-SafeGitLabText -Text $_.Exception.Message -Token $Token
        $webResponse = $_.Exception.Response

        if ($null -ne $webResponse) {
            $result.ResponseType = $webResponse.GetType().FullName
            try {
                if ($null -ne $webResponse.StatusCode) {
                    $result.StatusCode = [int]$webResponse.StatusCode
                }
            }
            catch { }
            try { $result.Headers = $webResponse.Headers }
            catch { }

            # Windows PowerShell 5.1 exposes HttpWebResponse; PowerShell 7 may
            # expose HttpResponseMessage or a BasicHtmlWebResponseObject whose
            # Content property is already a string. Handle each shape explicitly.
            try {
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
                else {
                    $contentProperty = $webResponse.PSObject.Properties['Content']
                    if ($null -ne $contentProperty -and $null -ne $contentProperty.Value) {
                        $responseContent = $contentProperty.Value
                        if ($responseContent -is [string]) {
                            $result.Content = $responseContent
                        }
                        elseif ($null -ne $responseContent.PSObject.Methods['ReadAsStringAsync']) {
                            $result.Content = $responseContent.ReadAsStringAsync().GetAwaiter().GetResult()
                        }
                    }

                    if ([string]::IsNullOrEmpty([string]$result.Content)) {
                        $streamProperty = $webResponse.PSObject.Properties['RawContentStream']
                        if ($null -ne $streamProperty -and $null -ne $streamProperty.Value) {
                            $stream = $streamProperty.Value
                            if ($stream.CanSeek) { $stream.Position = 0 }
                            $reader = New-Object System.IO.StreamReader($stream)
                            try { $result.Content = $reader.ReadToEnd() }
                            finally { $reader.Dispose() }
                        }
                    }
                }
            }
            catch {
                $result.Error += '; response body read failed: ' + (ConvertTo-SafeGitLabText -Text $_.Exception.Message -Token $Token)
            }
        }

        # Some PowerShell HTTP handlers put the server response body on ErrorDetails
        # instead of Exception.Response. Keep it as a final fallback.
        if ([string]::IsNullOrWhiteSpace([string]$result.Content) -and
            $null -ne $_.ErrorDetails -and
            -not [string]::IsNullOrWhiteSpace($_.ErrorDetails.Message)) {
            $result.Content = [string]$_.ErrorDetails.Message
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

function Publish-RunLogs {
    param([string[]]$Paths, [string]$Status)

    $token = [Environment]::GetEnvironmentVariable('CRAI_GITLAB_TOKEN')
    if ([string]::IsNullOrWhiteSpace($token)) {
        $message = '[로그 업로드 건너뜀] CRAI_GITLAB_TOKEN이 설정되지 않았습니다. 로컬 로그는 보존했습니다.'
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
        $message = "[로그 업로드 거부] 대상 Branch가 master가 아닙니다: '$branch'. 로컬 로그는 보존했습니다."
        Write-Warning $message
        Add-Diagnostic $message
        return $false
    }

    # The Windows workstation workflow maintains one rolling Windows test log at repository root.
    # Combine this run's transcript and diagnostics, then replace that file
    # in-place with one Repository Files API PUT and one commit.
    $sections = @()
    foreach ($path in $Paths) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "로그 파일을 찾을 수 없습니다: $path"
        }

        $bytes = [System.IO.File]::ReadAllBytes($path)
        $content = [System.Text.Encoding]::UTF8.GetString($bytes)
        $section = @(
            "========== $([System.IO.Path]::GetFileName($path)) =========="
            $content.TrimEnd()
        ) -join [Environment]::NewLine
        $sections += $section
    }

    $fullContent = @(
        "CRAI Windows Updater"
        "Run status: $Status"
        "Updated: $(Get-Date -Format o)"
        ''
        ($sections -join ([Environment]::NewLine + [Environment]::NewLine))
    ) -join [Environment]::NewLine

    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $encodedProject = [Uri]::EscapeDataString($project)
    $filePath = 'WINDOWS-TEST-LATEST.log'
    $encodedFilePath = [Uri]::EscapeDataString($filePath)
    $uri = $apiBase.TrimEnd('/') + '/projects/' + $encodedProject + '/repository/files/' + $encodedFilePath
    $payload = @{
        branch = $branch
        content = $fullContent
        commit_message = "chore(update): overwrite WINDOWS-TEST-LATEST.log ($Status) [skip ci]"
        encoding = 'text'
    }
    $json = $payload | ConvertTo-Json -Depth 5 -Compress
    $bodyBytes = [System.Text.Encoding]::UTF8.GetByteCount($json)
    Add-Diagnostic ("[UPLOAD-REQUEST] Method=PUT; Project={0}; Branch={1}; File={2}; JsonBytes={3}; ContentChars={4}; ContentType=application/json; charset=utf-8" -f $project, $branch, $filePath, $bodyBytes, $fullContent.Length)
    $response = $null

    # PUT replaces an existing rolling log; POST creates it on the first run. Each successful update is one file and one commit.
    foreach ($mode in @('PrivateToken', 'Bearer')) {
        $candidate = Invoke-GitLabRequest -Uri $uri -Method 'PUT' -Token $token -Body $json -AuthMode $mode
        Add-Diagnostic ("[UPLOAD-AUTH-ATTEMPT] {0} 인증 방식, {1} 전체 덮어쓰기: HTTP {2}" -f $mode, $filePath, $candidate.StatusCode)
        if ($candidate.StatusCode -eq 404) {
            $candidate = Invoke-GitLabRequest -Uri $uri -Method 'POST' -Token $token -Body $json -AuthMode $mode
            Add-Diagnostic ("[UPLOAD-CREATE] {0} 신규 파일 생성: HTTP {1}" -f $filePath, $candidate.StatusCode)
        }
        $response = $candidate
        if ($candidate.StatusCode -in @(200, 201)) { break }
        if ($candidate.StatusCode -notin @(401, 403)) { break }
    }

    if ($response.StatusCode -in @(200, 201)) {
        $commit = 'created'
        try {
            $parsed = $response.Content | ConvertFrom-Json
            if ($parsed.commit_id) { $commit = $parsed.commit_id.Substring(0, 8) }
        }
        catch { }
        $message = "[로그 업로드 성공] '$filePath' 파일 전체 내용을 덮어썼습니다. Commit: $commit"
        Write-Host $message -ForegroundColor Green
        Add-Diagnostic $message
        return $true
    }

    $bodyText = [string]$response.Content
    if ($bodyText.Length -gt 3000) { $bodyText = $bodyText.Substring(0, 3000) }
    $message = "[로그 업로드 실패] '$filePath' 전체 덮어쓰기가 HTTP $($response.StatusCode)를 반환했습니다. 로컬 로그는 보존했습니다."
    Write-Warning $message
    Add-Diagnostic $message
    if (-not [string]::IsNullOrWhiteSpace($bodyText)) {
        Add-Diagnostic ("[GitLab 응답 본문] " + $bodyText)
    }
    if (-not [string]::IsNullOrWhiteSpace($response.Error)) {
        Add-Diagnostic ("[네트워크 오류] " + $response.Error)
    }
    if (-not [string]::IsNullOrWhiteSpace($response.ResponseType)) {
        Add-Diagnostic ("[UPLOAD-RESPONSE-TYPE] " + $response.ResponseType)
    }
    Add-GitLabResponseHeadersToDiagnostics -Headers $response.Headers -Token $token

    if ($response.StatusCode -eq 403) {
        Add-Diagnostic '[확인 항목] 기존 WINDOWS-TEST-LATEST.log 파일에 대한 Repository Update 권한 또는 master Branch 정책을 확인하세요.'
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
    Write-Host ("========== 검증: {0} ==========" -f $Name) -ForegroundColor Cyan

    $exitCode = 1
    $checkId = [Guid]::NewGuid().ToString('N')
    $stdoutPath = Join-Path $LogDirectory ("check-{0}.stdout.tmp" -f $checkId)
    $stderrPath = Join-Path $LogDirectory ("check-{0}.stderr.tmp" -f $checkId)

    $processCommand = $Command
    $processArguments = @($Arguments)
    if ([IO.Path]::GetExtension($Command) -ieq '.ps1') {
        $processCommand = (Get-CurrentPowerShellExecutable)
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
    Write-Host ("{0}: {1} (종료 코드 {2})" -f $Name, $(if ($exitCode -eq 0) { '성공' } else { '실패' }), $exitCode) -ForegroundColor $(if ($exitCode -eq 0) { 'Green' } else { 'Red' })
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
        Write-Host '[안내] 대화형 입력이 없어 전체 검증 테스트를 선택합니다.'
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
        '전체 검증 테스트',
        'Backend Rust 형식 검사',
        'Backend 의존성 갱신 및 cargo check',
        'Backend 단위 테스트',
        'Backend Release 빌드',
        'Asset Agent Python 테스트',
        'Asset Agent Rust 형식 검사',
        'Asset Agent Rust 테스트',
        'Asset Agent Rust 검사',
        'Frontend npm ci 설치',
        'Frontend Lint 검사',
        'Frontend 배포용 빌드'
    )

    Write-Host ''
    Write-Host '========== CRAI 검증 메뉴 =========='
    for ($index = 0; $index -lt $menuNumbers.Count; $index++) {
        Write-Host ("  {0,2}) {1}" -f $menuNumbers[$index], $menuDescriptions[$index])
    }
    Write-Host '  0) 업데이트만 실행 (검증 생략)'
    Write-Host ''
    $choice = Read-Host '실행할 번호를 입력하세요 (여러 개는 쉼표로 구분, 전체는 A)'
    if ([string]::IsNullOrWhiteSpace($choice) -or $choice.Trim() -eq '0') { return @() }
    if ($choice.Trim() -match '^(?i:a|all)$') { return @($AvailableTests) }

    $selected = @()
    foreach ($number in ($choice -split ',' | ForEach-Object { $_.Trim() })) {
        $menuIndex = [array]::IndexOf($menuNumbers, $number)
        if ($menuIndex -lt 0) { throw "잘못된 메뉴 번호입니다: '$number'." }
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
        throw "스크립트 디렉터리가 Git Repository가 아닙니다: $RepoRoot"
    }
    if (([IO.Path]::GetFullPath($root.Trim())) -ne ([IO.Path]::GetFullPath($RepoRoot))) {
        throw 'CRAI Repository 루트 디렉터리에서 실행하세요.'
    }

    $currentBranch = (& $Git -C $RepoRoot branch --show-current).Trim()
    if ($LASTEXITCODE -ne 0 -or $currentBranch -ne 'master') {
        throw "현재 Branch는 master여야 합니다. 현재 Branch: $currentBranch"
    }

    Write-Host '[업데이트] GitLab master에서 최신 변경 사항을 가져옵니다...'
    & $Git -C $RepoRoot fetch origin master
    if ($LASTEXITCODE -ne 0) { throw 'GitLab master 업데이트 정보를 가져오지 못했습니다(git fetch 실패).' }

    $dirty = @(& $Git -C $RepoRoot status --porcelain)
    if ($LASTEXITCODE -ne 0) { throw 'Git 작업 디렉터리 상태를 확인하지 못했습니다.' }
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
        throw ("커밋되지 않은 소스 변경 사항이 있어 업데이트를 중단했습니다. 변경 사항을 보존하거나 Commit한 뒤 다시 실행하세요:" + [Environment]::NewLine + $details)
    }
    if ($dirty.Count -gt 0) {
        Write-Warning 'Cargo.lock 변경 사항을 발견했습니다. 업데이트 전 로컬 사본을 백업하고 원격 기준 파일로 정리합니다.'
    }

    # Cargo commands may regenerate these allowlisted lockfiles. Preserve their exact
    # local bytes outside the repository before allowing fast-forward to replace them.
    # Never reset or clean unrelated files, and never silently discard a staged lockfile edit.
    $cargoLockBackupDirectory = Join-Path $LogDirectory ("cargo-lock-backup-{0}" -f $RunStamp)
    $preservedCargoLocks = @()
    $headFiles = @(& $Git -C $RepoRoot ls-tree -r --name-only HEAD)
    $headLookupExitCode = $LASTEXITCODE
    if ($headLookupExitCode -ne 0) {
        throw 'HEAD 파일 목록을 확인하지 못해 Cargo.lock 상태를 안전하게 판별할 수 없습니다.'
    }
    $indexFiles = @(& $Git -C $RepoRoot ls-files --cached)
    $indexLookupExitCode = $LASTEXITCODE
    if ($indexLookupExitCode -ne 0) {
        throw 'Git Index 파일 목록을 확인하지 못해 Cargo.lock 상태를 안전하게 판별할 수 없습니다.'
    }

    # Check the entire index, never pass a possibly absent Cargo.lock pathspec.
    # The allowlist above guarantees that restoring the tracked worktree is scoped
    # to the only permitted local changes; staged changes are rejected first.
    & $Git -C $RepoRoot diff --cached --quiet HEAD
    $stagedDiffExitCode = $LASTEXITCODE
    Add-Diagnostic ("[CARGO-LOCK-INSPECT] Whole-index staged diff exit={0}" -f $stagedDiffExitCode)
    if ($stagedDiffExitCode -eq 1) {
        throw 'Git Index에 Staged 변경 사항이 있습니다. 변경 내용을 보존하기 위해 자동 업데이트를 중단합니다.'
    }
    if ($stagedDiffExitCode -ne 0) {
        throw "Git Index 변경 상태를 확인하지 못했습니다(exit=$stagedDiffExitCode)."
    }

    $hasTrackedCargoLock = $false
    foreach ($entry in $dirty) {
        if ($entry.Length -lt 4) { continue }
        $changedPath = $entry.Substring(3).Trim('"')
        if ($changedPath -notin @('backend/Cargo.lock', 'asset-agent/Cargo.lock')) { continue }

        Add-Diagnostic ("[CARGO-LOCK-INSPECT] Begin: {0}" -f $changedPath)
        $isInHead = @($headFiles | Where-Object { $_ -ceq $changedPath }).Count -gt 0
        $isInIndex = @($indexFiles | Where-Object { $_ -ceq $changedPath }).Count -gt 0
        Add-Diagnostic ("[CARGO-LOCK-INSPECT] Result: path={0}; inHEAD={1}; inIndex={2}" -f $changedPath, $isInHead, $isInIndex)

        $fullPath = Join-Path $RepoRoot $changedPath
        if (-not (Test-Path -LiteralPath $fullPath -PathType Leaf)) {
            throw "Cargo.lock 변경 파일을 찾을 수 없어 백업할 수 없습니다: $changedPath"
        }

        $backupPath = Join-Path $cargoLockBackupDirectory $changedPath
        $backupParent = Split-Path -Parent $backupPath
        New-Item -ItemType Directory -Path $backupParent -Force | Out-Null
        Copy-Item -LiteralPath $fullPath -Destination $backupPath -Force
        if (-not (Test-Path -LiteralPath $backupPath -PathType Leaf)) {
            throw "Cargo.lock 백업을 확인하지 못했습니다: $backupPath"
        }
        Add-Diagnostic ("[CARGO-LOCK-BACKUP] Verified: {0}" -f $backupPath)

        if ($isInHead) {
            $hasTrackedCargoLock = $true
        }
        else {
            Add-Diagnostic ("[CARGO-LOCK-CLEAN] Remove untracked generated file: {0}" -f $changedPath)
            Remove-Item -LiteralPath $fullPath -Force
            if (Test-Path -LiteralPath $fullPath) {
                throw "생성된 Cargo.lock을 작업 디렉터리에서 분리하지 못했습니다: $changedPath"
            }
        }

        $preservedCargoLocks += [pscustomobject]@{
            RelativePath = $changedPath
            FullPath = $fullPath
            BackupPath = $backupPath
            WasTracked = $isInHead
        }
        Add-Diagnostic ("[CARGO-LOCK-BACKUP] {0} -> {1}; tracked={2}" -f $changedPath, $backupPath, $isInHead)
    }

    if ($hasTrackedCargoLock) {
        # Restore only paths proven to exist in HEAD. A pathspec is mandatory
        # for git restore; never use a whole-worktree restore here.
        foreach ($savedLock in $preservedCargoLocks) {
            if (-not $savedLock.WasTracked) { continue }
            if (-not ($headFiles | Where-Object { $_ -ceq $savedLock.RelativePath })) {
                throw "HEAD 추적 여부가 재확인되지 않은 Cargo.lock 경로입니다: $($savedLock.RelativePath)"
            }

            Add-Diagnostic ("[CARGO-LOCK-CLEAN] Restore tracked path: {0}" -f $savedLock.RelativePath)
            & $Git -C $RepoRoot restore --source=HEAD --staged --worktree -- $savedLock.RelativePath
            $restoreExitCode = $LASTEXITCODE
            Add-Diagnostic ("[CARGO-LOCK-CLEAN] Path restore exit={0}; path={1}" -f $restoreExitCode, $savedLock.RelativePath)
            if ($restoreExitCode -ne 0) {
                throw "추적 중인 Cargo.lock 경로를 안전하게 정리하지 못했습니다(exit=$restoreExitCode): $($savedLock.RelativePath). 백업은 보존했습니다."
            }
        }
    }

    Write-Host '[업데이트] 로컬 master를 origin/master까지 안전하게 Fast-forward 합니다...'
    & $Git -C $RepoRoot merge-base --is-ancestor HEAD origin/master
    if ($LASTEXITCODE -ne 0) {
        throw '로컬 master와 원격 master의 이력이 갈라져 있어 자동 업데이트를 중단했습니다. 수동으로 이력을 확인해야 합니다.'
    }
    & $Git -C $RepoRoot merge --ff-only origin/master
    $mergeExitCode = $LASTEXITCODE
    if ($mergeExitCode -ne 0) {
        foreach ($savedLock in $preservedCargoLocks) {
            $restoreParent = Split-Path -Parent $savedLock.FullPath
            New-Item -ItemType Directory -Path $restoreParent -Force | Out-Null
            Copy-Item -LiteralPath $savedLock.BackupPath -Destination $savedLock.FullPath -Force
            Add-Diagnostic ("[CARGO-LOCK-RESTORE] 업데이트 실패로 로컬 사본 복원: {0}" -f $savedLock.RelativePath)
        }
        throw 'Fast-forward 업데이트에 실패했습니다. Cargo.lock 로컬 사본은 원래 위치로 복원했습니다.'
    }
    if ($preservedCargoLocks.Count -gt 0) {
        Write-Host ("[Cargo.lock 백업] 로컬 사본을 보존했습니다: {0}" -f $cargoLockBackupDirectory) -ForegroundColor Yellow
        Add-Diagnostic ("[CARGO-LOCK-BACKUP-COMPLETE] {0}" -f $cargoLockBackupDirectory)
    }

    Write-Host ("[업데이트 완료] Repository: {0}" -f $RepoRoot) -ForegroundColor Green
    Write-Host ("[현재 버전] HEAD: {0}" -f ((& $Git -C $RepoRoot rev-parse --short HEAD).Trim()))

    $updatedScriptHash = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash
    if ($updatedScriptHash -ne $InitialScriptHash) {
        Write-Host '[Updater 덮어쓰기 확인] GitLab master의 새 Update-CRAI.ps1을 적용했습니다.' -ForegroundColor Green
        Add-Diagnostic '[Updater 덮어쓰기 확인] Update-CRAI.ps1 SHA-256이 변경되어 새 스크립트로 재실행합니다.'
        Write-Host '[안내] Updater 스크립트가 갱신되어 새 버전으로 다시 실행합니다.'
        if ($TranscriptStarted) {
            Stop-Transcript | Out-Null
            $TranscriptStarted = $false
        }
        $restartArgs = @('-NoLogo', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $PSCommandPath)
        if ($SkipFrontendInstall) { $restartArgs += '-SkipFrontendInstall' }
        if ($UpdateOnly) { $restartArgs += '-UpdateOnly' }
        if ($ListTests) { $restartArgs += '-ListTests' }
        if (@($Test).Count -gt 0) {
            $restartArgs += '-Test'
            $restartArgs += @($Test)
        }
        $restartText = ($restartArgs | ForEach-Object { ConvertTo-ProcessArgument -Argument ([string]$_) }) -join ' '
        $restartProcess = Start-Process -FilePath (Get-CurrentPowerShellExecutable) -ArgumentList $restartText -NoNewWindow -Wait -PassThru
        $RunStatus = 'RESTARTED'
        exit [int]$restartProcess.ExitCode
    }

    if ($ListTests) {
        Write-Host 'CRAI 검증 테스트 식별자:'
        $AvailableTests | ForEach-Object { Write-Host ("  {0}" -f $_) }
        Write-Host ''
        Write-Host '실행 예시:'
        Write-Host '  .\Update-CRAI.ps1 -Test BackendUnit'
        Write-Host '  .\Update-CRAI.ps1 -Test BackendUnit,FrontendBuild'
        Write-Host '  .\Update-CRAI.ps1 -Test All'
        Write-Host '  .\Update-CRAI.ps1 -UpdateOnly'
        $selectedTests = @()
    }
    else {
        $selectedTests = @(Select-ValidationTests -Requested @($Test))
    }
    if ($SkipFrontendInstall) {
        $selectedTests = @($selectedTests | Where-Object { $_ -ne 'FrontendInstall' })
    }

    Write-Host ''
    if ($selectedTests.Count -eq 0) {
        Write-Host '[완료] Repository 업데이트를 마쳤습니다. 검증 테스트는 실행하지 않았습니다.' -ForegroundColor Green
    }
    else {
        Write-Host ("[검증 대상] {0}" -f ($selectedTests -join ', '))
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
            throw 'AssetPython 테스트를 선택했지만 Python 인터프리터(py, python3, python)를 찾지 못했습니다.'
        }
    }

    foreach ($testName in $selectedTests) {
        switch ($testName) {
            'BackendFormat' {
                [void](Invoke-Check 'Backend Rust 형식 검사' $Cargo @('fmt', '--manifest-path', 'backend/Cargo.toml', '--', '--check') $RepoRoot)
            }
            'BackendDependencyRefresh' {
                [void](Invoke-Check 'Backend 의존성 확인 및 cargo check' $Cargo @('check', '--manifest-path', 'backend/Cargo.toml') $RepoRoot)
            }
            'BackendUnit' {
                [void](Invoke-Check 'Backend 단위 테스트' $Cargo @('test', '--manifest-path', 'backend/Cargo.toml', '--locked') $RepoRoot)
            }
            'BackendRelease' {
                [void](Invoke-Check 'Backend Release 빌드' $Cargo @('build', '--manifest-path', 'backend/Cargo.toml', '--release', '--locked') $RepoRoot)
            }
            'AssetPython' {
                [void](Invoke-Check 'Asset Agent Python 테스트' $Python ($pythonPrefix + @('-m', 'unittest', 'discover', '-s', 'asset-agent/tests', '-v')) $RepoRoot)
            }
            'AssetRustFormat' {
                [void](Invoke-Check 'Asset Agent Rust 형식 검사' $Cargo @('fmt', '--manifest-path', 'asset-agent/Cargo.toml', '--', '--check') $RepoRoot)
            }
            'AssetRustTest' {
                [void](Invoke-Check 'Asset Agent Rust 테스트' $Cargo @('test', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot)
            }
            'AssetRustCheck' {
                [void](Invoke-Check 'Asset Agent Rust 검사' $Cargo @('check', '--manifest-path', 'asset-agent/Cargo.toml') $RepoRoot)
            }
            'FrontendInstall' {
                [void](Invoke-Check 'Frontend npm ci 설치' $Npm @('ci', '--prefix', 'frontend') $RepoRoot)
            }
            'FrontendLint' {
                [void](Invoke-Check 'Frontend Lint 검사' $Npm @('run', 'lint', '--prefix', 'frontend') $RepoRoot)
            }
            'FrontendBuild' {
                [void](Invoke-Check 'Frontend 배포용 빌드' $Npm @('run', 'build', '--prefix', 'frontend') $RepoRoot)
            }
        }
    }

    Write-Host ''
    Write-Host '========== 검증 결과 요약 ==========' -ForegroundColor Cyan
    if ($Results.Count -gt 0) { $Results | Format-Table -AutoSize }
    $failed = @($Results | Where-Object { $_.Status -eq 'FAIL' }).Count
    $passed = @($Results | Where-Object { $_.Status -eq 'PASS' }).Count
    Write-Host ("성공: {0}; 실패: {1}" -f $passed, $failed)
    Write-Host ("요약 로그: {0}" -f $LogPath)
    Write-Host ("상세 진단 로그: {0}" -f $DiagnosticsLogPath)

    if ($failed -gt 0) {
        $RunStatus = 'FAILED'
        exit 1
    }
    $RunStatus = 'SUCCEEDED'
}
catch {
    $RunStatus = 'FAILED'
    Write-Host ("[오류] {0}" -f $_.Exception.Message) -ForegroundColor Red
    Write-Host ("요약 로그: {0}" -f $LogPath)
    Write-Host ("상세 진단 로그: {0}" -f $DiagnosticsLogPath)
    exit 1
}
finally {
    if ($TranscriptStarted) {
        try { Stop-Transcript | Out-Null }
        catch { Write-Warning ("Transcript를 정상 종료하지 못했습니다: {0}" -f $_.Exception.Message) }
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
        Write-Warning ("[로그 업로드 오류] Repository 업데이트 결과에는 영향을 주지 않았습니다. 로컬 로그 보존 위치: {0}. 원인: {1}" -f $LogDirectory, $_.Exception.Message)
    }
}
