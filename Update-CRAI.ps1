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
        Add-Diagnostic ("[UPLOAD-AUTH-ATTEMPT] {0} 인증 방식: HTTP {1}" -f $mode, $candidate.StatusCode)
        $lastResponse = $candidate
        if ($candidate.StatusCode -eq 200) {
            try { $identity = $candidate.Content | ConvertFrom-Json }
            catch { $identity = $null }
            if ($null -ne $identity -and $identity.id) {
                $selectedAuthMode = $mode
                break
            }
        }
        # GitLab 환경/Token 종류에 따라 PRIVATE-TOKEN과 Bearer 처리 결과가 다를 수 있으므로
        # 401뿐 아니라 403 등 실패 응답에서도 두 인증 헤더 방식을 모두 시험합니다.
    }

    if ($null -eq $identity -or [string]::IsNullOrWhiteSpace($selectedAuthMode)) {
        $safeBody = [string]$lastResponse.Content
        if ($safeBody.Length -gt 1500) { $safeBody = $safeBody.Substring(0, 1500) }
        Add-Diagnostic ("[로그 업로드 사전 검사 실패] GitLab 사용자 인증에 실패했습니다. HTTP {0}." -f $lastResponse.StatusCode)
        Add-GitLabResponseHeadersToDiagnostics -Headers $lastResponse.Headers -Token $Token
        if (-not [string]::IsNullOrWhiteSpace($safeBody)) {
            Add-Diagnostic ("[GitLab 응답 본문] " + $safeBody)
        }
        if ($lastResponse.StatusCode -eq 401) {
            Add-Diagnostic '[원인 추정] Token이 잘못되었거나 만료되었거나 지원하는 인증 헤더 형식으로 승인되지 않았습니다.'
        }
        elseif ($lastResponse.StatusCode -eq 403) {
            Add-Diagnostic '[원인 추정] Token 인증은 되었지만 사용자 API 조회가 거부되었습니다. Token 종류와 API 권한을 확인하세요. Personal Access Token의 api scope를 권장합니다.'
        }
        else {
            Add-Diagnostic '[확인 항목] API URL, 네트워크 연결, Token 종류 및 GitLab API 권한을 확인하세요.'
        }
        return [pscustomobject]@{ Allowed = $false; AuthMode = $null; Username = $null; UserId = $null; FailureReason = ("사용자 인증 실패(HTTP {0})" -f $lastResponse.StatusCode) }
    }

    $encodedProject = [Uri]::EscapeDataString($Project)
    $encodedBranch = [Uri]::EscapeDataString($Branch)
    $branchUri = $ApiBase.TrimEnd('/') + '/projects/' + $encodedProject + '/repository/branches/' + $encodedBranch
    $branchResponse = Invoke-GitLabRequest -Uri $branchUri -Method 'GET' -Token $Token -AuthMode $selectedAuthMode

    if ($branchResponse.StatusCode -ne 200) {
        $safeBody = [string]$branchResponse.Content
        if ($safeBody.Length -gt 1500) { $safeBody = $safeBody.Substring(0, 1500) }
        Add-Diagnostic ("[로그 업로드 사전 검사 실패] 대상 Branch 권한을 조회하지 못했습니다. HTTP {0}." -f $branchResponse.StatusCode)
        Add-GitLabResponseHeadersToDiagnostics -Headers $branchResponse.Headers -Token $Token
        if (-not [string]::IsNullOrWhiteSpace($safeBody)) {
            Add-Diagnostic ("[GitLab 응답 본문] " + $safeBody)
        }
        Add-Diagnostic '[확인 항목] Project 경로, Token의 read_api/api 권한 및 Repository 접근 권한을 확인하세요.'
        return [pscustomobject]@{ Allowed = $false; AuthMode = $selectedAuthMode; Username = $identity.username; UserId = $identity.id; FailureReason = ("대상 Branch 권한 조회 실패(HTTP {0})" -f $branchResponse.StatusCode) }
    }

    try { $branchInfo = $branchResponse.Content | ConvertFrom-Json }
    catch { $branchInfo = $null }

    if ($null -eq $branchInfo -or $branchInfo.can_push -ne $true) {
        Add-Diagnostic ("[로그 업로드 사전 검사 실패] 사용자 '{0}'(id {1})에게 보호 Branch '{2}' Push 권한이 없습니다." -f $identity.username, $identity.id, $Branch)
        Add-Diagnostic '[확인 항목] GitLab Protected Branch의 Allowed to push 정책 또는 Token 소유자의 권한을 확인하세요. Updater는 Branch 보호를 우회하지 않습니다.'
        return [pscustomobject]@{ Allowed = $false; AuthMode = $selectedAuthMode; Username = $identity.username; UserId = $identity.id; FailureReason = ("사용자 '{0}'에게 '{1}' Push 권한이 없음" -f $identity.username, $Branch) }
    }

    $authLabel = if ($selectedAuthMode -eq 'Bearer') { 'Bearer' } else { 'PRIVATE-TOKEN' }
    Add-Diagnostic ("[로그 업로드 사전 검사 통과] 사용자: {0}(id {1}); Branch: {2}; Push 권한 확인; 인증 방식: {3}" -f $identity.username, $identity.id, $Branch, $authLabel)
    return [pscustomobject]@{ Allowed = $true; AuthMode = $selectedAuthMode; Username = $identity.username; UserId = $identity.id; FailureReason = '' }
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

    $preflight = Test-GitLabLogUploadAccess -ApiBase $apiBase -Project $project -Branch $branch -Token $token
    if (-not $preflight.Allowed) {
        $reason = if ($preflight.FailureReason) { $preflight.FailureReason } else { '사전 인증 및 권한 검사 실패' }
        $message = "[로그 업로드 실패] $reason. Repository 업데이트에는 영향을 주지 않았으며 로컬 로그를 보존했습니다."
        Write-Warning $message
        Add-Diagnostic $message
        return $false
    }

    $actions = @()
    $maxBytes = 8MB
    foreach ($path in $Paths) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "로그 파일을 찾을 수 없습니다: $path"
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
        $message = "[로그 업로드 성공] $($actions.Count)개 로그 파일을 '$branch' Branch에 게시했습니다. Commit: $commit"
        Write-Host $message -ForegroundColor Green
        Add-Diagnostic $message
        return $true
    }

    $bodyText = [string]$response.Content
    if ($bodyText.Length -gt 3000) { $bodyText = $bodyText.Substring(0, 3000) }
    $message = "[로그 업로드 실패] GitLab Commit API가 HTTP $($response.StatusCode)를 반환했습니다. 로컬 로그는 보존했습니다."
    Write-Warning $message
    Add-Diagnostic $message
    if (-not [string]::IsNullOrWhiteSpace($bodyText)) {
        Add-Diagnostic ("[GitLab 응답 본문] " + $bodyText)
    }
    if (-not [string]::IsNullOrWhiteSpace($response.Error)) {
        Add-Diagnostic ("[네트워크 오류] " + $response.Error)
    }
    Add-GitLabResponseHeadersToDiagnostics -Headers $response.Headers -Token $token

    if ($response.StatusCode -eq 401) {
        Add-Diagnostic '[확인 항목] Token이 잘못되었거나 만료되었습니다. GitLab Token 상태를 확인하세요.'
    }
    elseif ($response.StatusCode -eq 403) {
        if ($bodyText -match '(?i)protected branch|not allowed to push') {
            Add-Diagnostic '[확인 항목] Token 소유자에게 보호된 master Branch Push 권한이 있는지 GitLab Protected Branch 정책을 확인하세요.'
        }
        elseif ($bodyText -match '(?i)scope|insufficient_scope|not enough permissions') {
            Add-Diagnostic '[확인 항목] Repository Commits API 쓰기 권한이 부족합니다. Personal Access Token의 api scope를 확인하세요.'
        }
        else {
            Add-Diagnostic ("[분석] 사용자 '{0}'(id {1}) 및 Branch Push 권한은 확인됐지만 Commit API가 403을 반환했습니다. Token api scope, 프로젝트 정책 및 GitLab 서버 응답을 확인하세요." -f $preflight.Username, $preflight.UserId)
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
    Write-Host ("========== 검증: {0} ==========" -f $Name) -ForegroundColor Cyan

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
        Write-Warning 'Cargo.lock 변경 사항을 발견했습니다. 해당 파일은 보존하며 reset 또는 clean으로 삭제하지 않습니다.'
    }

    Write-Host '[업데이트] 로컬 master를 origin/master까지 안전하게 Fast-forward 합니다...'
    & $Git -C $RepoRoot merge-base --is-ancestor HEAD origin/master
    if ($LASTEXITCODE -ne 0) {
        throw '로컬 master와 원격 master의 이력이 갈라져 있어 자동 업데이트를 중단했습니다. 수동으로 이력을 확인해야 합니다.'
    }
    & $Git -C $RepoRoot merge --ff-only origin/master
    if ($LASTEXITCODE -ne 0) { throw 'Fast-forward 업데이트에 실패했습니다. 로컬 변경 사항은 삭제하지 않았습니다.' }

    Write-Host ("[업데이트 완료] Repository: {0}" -f $RepoRoot) -ForegroundColor Green
    Write-Host ("[현재 버전] HEAD: {0}" -f ((& $Git -C $RepoRoot rev-parse --short HEAD).Trim()))

    $updatedScriptHash = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash
    if ($updatedScriptHash -ne $InitialScriptHash) {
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
        $restartProcess = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -ArgumentList $restartText -NoNewWindow -Wait -PassThru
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
