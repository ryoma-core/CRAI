[CmdletBinding()]
param(
    [ValidateRange(1,65535)][int]$DevToolsPort = 9222,
    [string]$ExpectedUrlPattern = 'localhost|127\\.0\\.0\\.1',
    [string]$ExpectedText = 'CRAI',
    [ValidateRange(5,120)][int]$TimeoutSeconds = 20,
    [string]$OutputPath = '.\\artifacts\\browser-e2e.json'
)

$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }
$base = "http://127.0.0.1:$DevToolsPort"
$targets = @(Invoke-RestMethod -Method Get -Uri "$base/json/list" -TimeoutSec 5)
$page = $targets | Where-Object { $_.type -eq 'page' -and $_.url -match $ExpectedUrlPattern } | Select-Object -First 1
if (-not $page) { throw "No Chromium page matched '$ExpectedUrlPattern'. Start Edge/Chrome with --remote-debugging-port=$DevToolsPort and open CRAI." }
if (-not $page.webSocketDebuggerUrl) { throw 'Selected browser target has no DevTools WebSocket URL.' }

$socket = [System.Net.WebSockets.ClientWebSocket]::new()
$cancel = [Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds($TimeoutSeconds))
$events = [Collections.Generic.List[object]]::new()
$commandId = 0
function Send-CdpCommand([string]$Method,[hashtable]$Params) {
    $script:commandId++
    $message = @{ id=$script:commandId; method=$Method; params=$Params } | ConvertTo-Json -Depth 12 -Compress
    $bytes = [Text.Encoding]::UTF8.GetBytes($message)
    $segment = [ArraySegment[byte]]::new($bytes)
    $socket.SendAsync($segment,[System.Net.WebSockets.WebSocketMessageType]::Text,$true,$cancel.Token).GetAwaiter().GetResult()
    while ($true) {
        $buffer = New-Object byte[] 65536
        $received = [ArraySegment[byte]]::new($buffer)
        $stream = [IO.MemoryStream]::new()
        do {
            $result = $socket.ReceiveAsync($received,$cancel.Token).GetAwaiter().GetResult()
            if ($result.MessageType -eq [System.Net.WebSockets.WebSocketMessageType]::Close) { throw 'Browser DevTools socket closed unexpectedly.' }
            $stream.Write($buffer,0,$result.Count)
        } while (-not $result.EndOfMessage)
        $record = [Text.Encoding]::UTF8.GetString($stream.ToArray()) | ConvertFrom-Json
        if ($record.method -eq 'Runtime.exceptionThrown') {
            $events.Add([pscustomobject]@{type='javascript_exception';details=$record.params.exceptionDetails.text})
        } elseif ($record.method -eq 'Log.entryAdded' -and $record.params.entry.level -eq 'error') {
            $events.Add([pscustomobject]@{type='console_error';details=$record.params.entry.text})
        }
        if ($record.id -eq $script:commandId) {
            if ($record.error) { throw "CDP $Method failed: $($record.error.message)" }
            return $record.result
        }
    }
}

try {
    $socket.ConnectAsync([Uri]$page.webSocketDebuggerUrl,$cancel.Token).GetAwaiter().GetResult()
    Send-CdpCommand 'Runtime.enable' @{} | Out-Null
    Send-CdpCommand 'Log.enable' @{} | Out-Null
    $expression = '(() => { const root = document.getElementById("root"); return { url: location.href, title: document.title, ready_state: document.readyState, root_child_count: root ? root.children.length : 0, body_text: (document.body?.innerText || "").slice(0, 12000) }; })()'
    $evaluation = Send-CdpCommand 'Runtime.evaluate' @{ expression=$expression; returnByValue=$true; awaitPromise=$true }
    $pageState = $evaluation.result.value
    if (-not $pageState) { throw 'Browser evaluation returned no page state.' }
    if ($pageState.ready_state -ne 'complete' -and $pageState.ready_state -ne 'interactive') { throw "Unexpected document state: $($pageState.ready_state)" }
    if ([int]$pageState.root_child_count -lt 1) { throw 'React root is empty; the CRAI application did not mount.' }
    if ($ExpectedText -and $pageState.body_text -notmatch [regex]::Escape($ExpectedText)) { throw "Expected page text '$ExpectedText' was not found." }
    if ($events.Count -gt 0) { throw "Browser reported $($events.Count) JavaScript/console error event(s)." }

    $report = [ordered]@{
        schema_version=1
        test='crai_browser_shell_smoke'
        result='PASS'
        sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        browser_target_url=$page.url
        page_state=$pageState
        browser_errors=$events.ToArray()
        limitations=@(
            'This smoke test verifies browser navigation and React mounting only.',
            'It does not certify API-backed workflows, timeline filtering, causal trace, approvals, or safe replay.',
            'Run the full frontend lint/build and project-specific workflow tests separately.'
        )
    }
    $fullPath=[IO.Path]::GetFullPath($OutputPath)
    $directory=[IO.Path]::GetDirectoryName($fullPath)
    if ($directory) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $fullPath -Encoding UTF8
    Write-Host "PASS: CRAI browser shell mounted in $($pageState.title). Report: $fullPath"
}
finally {
    if ($socket.State -eq [System.Net.WebSockets.WebSocketState]::Open) {
        $socket.CloseAsync([System.Net.WebSockets.WebSocketCloseStatus]::NormalClosure,'complete',$cancel.Token).GetAwaiter().GetResult()
    }
    $socket.Dispose()
    $cancel.Dispose()
}
