[CmdletBinding()]
param(
    [string]$BaseUrl = "http://127.0.0.1:8080",
    [string]$RuntimeRoot = "D:\RYOMA-AI\runtime",
    [string]$OutputRoot = "D:\RYOMA-AI\runtime\diagnostics",
    [int]$LogTailLines = 2500
)
# Keep Korean prompts readable in Windows PowerShell 5.1 and PowerShell 7.
try {
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    [Console]::InputEncoding = $utf8
    [Console]::OutputEncoding = $utf8
    $OutputEncoding = $utf8
} catch {
    Write-Warning "Could not configure UTF-8 console encoding: $($_.Exception.Message)"
}

$ErrorActionPreference = "Continue"
$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$outDir = Join-Path $OutputRoot "runtime-chat-$stamp"
New-Item -ItemType Directory -Path $outDir -Force | Out-Null
Start-Transcript -Path (Join-Path $outDir "diagnostics.txt") -Force | Out-Null

function Save-JsonEndpoint([string]$Name,[string]$Url) {
    try {
        (Invoke-RestMethod -Uri $Url -TimeoutSec 10 | ConvertTo-Json -Depth 20) |
            Set-Content (Join-Path $outDir "$Name.json") -Encoding UTF8
    } catch {
        "ERROR: $($_.Exception.Message)" |
            Set-Content (Join-Path $outDir "$Name.json") -Encoding UTF8
        Write-Warning "$Name failed: $($_.Exception.Message)"
    }
}
function Save-LogMatches([string]$FileName,[string]$Pattern,[string]$OutName) {
    $path = Join-Path $RuntimeRoot $FileName
    $dest = Join-Path $outDir $OutName
    if (Test-Path $path) {
        Get-Content $path -Tail $LogTailLines |
            Select-String -Pattern $Pattern -Context 2,3 |
            Out-String -Width 300 | Set-Content $dest -Encoding UTF8
    } else {
        "MISSING: $path" | Set-Content $dest -Encoding UTF8
    }
}

try {
    Write-Host "`n========== CRAI RUNTIMECORE CHAT TEST ==========" -ForegroundColor Cyan
    $question = "Windows와 Linux의 프로세스 생성 및 가상 메모리 관리 차이를 설명해줘. CRAI Knowledge 근거를 우선 사용하고, 핵심 주장마다 출처와 근거를 연결해줘. 표로 비교하고 확인된 사실과 추론을 구분해줘."
    Write-Host "`n아래 질문을 CRAI UI의 새 대화에 그대로 제출하세요.`n"
    Write-Host $question -ForegroundColor Yellow
    Write-Host "`n답변 생성이 완전히 끝나면 이 PowerShell 창으로 돌아와 Enter를 누르세요."
    Write-Host "이 스크립트는 API에 임의 요청을 보내지 않고 UI에서 실행한 실제 요청을 수집합니다."

    Write-Host "`n========== BASELINE ==========" -ForegroundColor Cyan
    Save-JsonEndpoint "health-before" "$BaseUrl/health"
    Save-JsonEndpoint "runtime-status-before" "$BaseUrl/api/runtime/status"
    Get-Process crai-backend,llama-server -ErrorAction SilentlyContinue |
        Select-Object Id,ProcessName,CPU,WorkingSet64,StartTime,Path |
        Format-Table -AutoSize | Out-String -Width 300 |
        Set-Content (Join-Path $outDir "processes-before.txt") -Encoding UTF8

    Read-Host "UI에서 질문 실행 및 답변 완료 후 Enter"

    Write-Host "`n========== AFTER REQUEST ==========" -ForegroundColor Cyan
    Save-JsonEndpoint "health-after" "$BaseUrl/health"
    Save-JsonEndpoint "runtime-status-after" "$BaseUrl/api/runtime/status"
    Get-Process crai-backend,llama-server -ErrorAction SilentlyContinue |
        Select-Object Id,ProcessName,CPU,WorkingSet64,StartTime,Path |
        Format-Table -AutoSize | Out-String -Width 300 |
        Set-Content (Join-Path $outDir "processes-after.txt") -Encoding UTF8

    $pattern = "CRAI RuntimeCore|CRAI_CHAT_PERF|CRAI Chat completion request|CRAI Chat completion body received|CRAI_CHAT_REVIEW|CRAI retrieval trace|CRAI retrieval stage|CRAI workspace stage|SQLite writer|writer.*(slow|warning|failed)|RuntimeCore.*(failed|error|adopted)|run_ticket|streaming worker failed|generation_completed|panic|ERROR|error"
    Save-LogMatches "crai-backend.log" $pattern "backend-log-matches.txt"
    Save-LogMatches "crai-backend-error.log" $pattern "backend-error-matches.txt"
    Save-LogMatches "crai-server.log" $pattern "runtime-log-matches.txt"
    Save-LogMatches "crai-server-error.log" $pattern "runtime-error-matches.txt"
    Save-LogMatches "crai-embedding.log" $pattern "embedding-log-matches.txt"
    Save-LogMatches "crai-embedding-error.log" $pattern "embedding-error-matches.txt"

    $traceDir = Join-Path $RuntimeRoot "chat-traces"
    if (Test-Path $traceDir) {
        Get-ChildItem $traceDir -File -Recurse -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending |
            Select-Object -First 20 FullName,Length,LastWriteTime |
            Format-Table -AutoSize | Out-String -Width 300 |
            Set-Content (Join-Path $outDir "recent-chat-traces.txt") -Encoding UTF8
        Get-ChildItem $traceDir -File -Recurse -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 5 |
            ForEach-Object { Copy-Item $_.FullName -Destination $outDir -Force -ErrorAction SilentlyContinue }
    }

    Write-Host "`n진단 결과: $outDir" -ForegroundColor Green
    Write-Host "runtime-status-after.json에서 RuntimeCore 통합/Admission/Telemetry를 확인하고,"
    Write-Host "backend-log-matches.txt와 backend-error-matches.txt에서 요청 단계별 지연과 실패를 분석합니다."
} finally {
    Stop-Transcript | Out-Null
}