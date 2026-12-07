[CmdletBinding()]
param(
    [ValidateRange(1,65535)][int]$DevToolsPort = 9222,
    [string]$ExpectedUrlPattern = 'localhost|127\.0\.0\.1',
    [string]$ExpectedText = 'CRAI',
    [string]$ProjectId,
    [ValidateRange(5,120)][int]$TimeoutSeconds = 30,
    [string]$OutputPath = '.\artifacts\browser-e2e.json'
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
$warnings = [Collections.Generic.List[object]]::new()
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
    $expression = '(() => { const root = document.getElementById("root"); return { url: location.href, title: document.title, ready_state: document.readyState, root_child_count: root ? root.children.length : 0, body_text: (document.body ? document.body.innerText : "").slice(0, 12000) }; })()'
    $evaluation = Send-CdpCommand 'Runtime.evaluate' @{ expression=$expression; returnByValue=$true; awaitPromise=$true }
    $pageState = $evaluation.result.value
    if (-not $pageState) { throw 'Browser evaluation returned no page state.' }
    if ($pageState.ready_state -ne 'complete' -and $pageState.ready_state -ne 'interactive') { throw "Unexpected document state: $($pageState.ready_state)" }
    if ([int]$pageState.root_child_count -lt 1) { throw 'React root is empty; the CRAI application did not mount.' }
    if ($ExpectedText -and $pageState.body_text -notmatch [regex]::Escape($ExpectedText)) { throw "Expected page text '$ExpectedText' was not found." }

    $apiWorkflow = $null
    $apiFailed = $false
    if ($ProjectId) {
        $projectLiteral = ConvertTo-Json -InputObject $ProjectId -Compress
        $apiExpression = "(async function(){const projectId=$projectLiteral;const token=sessionStorage.getItem('crai-control-token')||'';const headers={Accept:'application/json'};if(token)headers['x-crai-control-token']=token;const get=async(url)=>{try{const response=await fetch(url,{headers:headers,cache:'no-store'});const raw=await response.text();let body=null;try{body=raw?JSON.parse(raw):null}catch{}return {status:response.status,ok:response.ok,body:body}}catch(error){return {status:0,ok:false,error:String(error)}}};const trace=await get('/api/projects/'+encodeURIComponent(projectId)+'/trace');const integrity=await get('/api/projects/'+encodeURIComponent(projectId)+'/events/verify');const locks=await get('/api/runtime/locks/status');let causal={ok:false,skipped:true,status:0,event_count:0};if(trace.ok&&trace.body&&trace.body.project_id===projectId){const events=Array.isArray(trace.body.events)?trace.body.events:[];const event=events.find(item=>item&&item.kind==='cross_system_event'&&typeof item.id==='string');if(event){const result=await get('/api/projects/'+encodeURIComponent(projectId)+'/events/'+encodeURIComponent(event.id)+'/trace');causal={ok:result.ok,skipped:false,status:result.status,event_count:result.body&&result.body.event_count,target_event_id:event.id}}}return {project_id:projectId,checks:[{name:'project_trace',ok:trace.ok&&trace.body&&trace.body.project_id===projectId,status:trace.status,event_count:trace.body&&trace.body.event_count},{name:'ledger_integrity',ok:integrity.ok&&integrity.body&&integrity.body.verified===true,status:integrity.status,verified:integrity.body&&integrity.body.verified},{name:'runtime_lock_status',ok:locks.ok,status:locks.status,lock_count:locks.body&&locks.body.lock_count},{name:'causal_trace',ok:causal.ok,skipped:causal.skipped,status:causal.status,event_count:causal.event_count}],causal:causal}})()"
        $apiEvaluation = Send-CdpCommand 'Runtime.evaluate' @{ expression=$apiExpression; returnByValue=$true; awaitPromise=$true }
        if ($apiEvaluation.exceptionDetails) { throw "Browser API workflow JavaScript failed: $($apiEvaluation.exceptionDetails.text)" }
        $apiWorkflow = $apiEvaluation.result.value
        if (-not $apiWorkflow) { throw 'Browser API workflow evaluation returned no result.' }
        $requiredChecks = @($apiWorkflow.checks | Where-Object { $_.name -ne 'causal_trace' })
        $failedChecks = @($requiredChecks | Where-Object { -not $_.ok })
        if ($failedChecks.Count -gt 0) { $apiFailed = $true }
        if ($apiWorkflow.causal.skipped -ne $true -and -not $apiWorkflow.causal.ok) { $apiFailed = $true }
    }

    $screenshot = $null
    try {
        Send-CdpCommand 'Page.enable' @{} | Out-Null
        $capture = Send-CdpCommand 'Page.captureScreenshot' @{ format='png'; fromSurface=$true; captureBeyondViewport=$false }
        if ($capture.data) {
            $screenshot = [IO.Path]::GetFullPath([IO.Path]::ChangeExtension($OutputPath,'.png'))
            $screenshotDirectory = [IO.Path]::GetDirectoryName($screenshot)
            if ($screenshotDirectory) { New-Item -ItemType Directory -Path $screenshotDirectory -Force | Out-Null }
            [IO.File]::WriteAllBytes($screenshot,[Convert]::FromBase64String([string]$capture.data))
        }
    } catch {
        $warnings.Add([pscustomobject]@{type='screenshot_capture_warning';details=$_.Exception.Message})
    }

    $result = if ($events.Count -gt 0) { 'FAIL_BROWSER_ERRORS' } elseif ($apiFailed) { 'FAIL_API_WORKFLOW' } elseif ($ProjectId) { 'PASS_API_WORKFLOW' } else { 'PASS_SHELL_ONLY' }
    $report = [ordered]@{
        schema_version=2
        test='crai_browser_e2e'
        result=$result
        sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        browser_target_url=$page.url
        project_id=$ProjectId
        page_state=$pageState
        api_workflow=$apiWorkflow
        screenshot_path=$screenshot
        browser_errors=$events.ToArray()
        warnings=$warnings.ToArray()
        limitations=@(
            'Without ProjectId this is a shell-only React mount smoke test.',
            'With ProjectId the browser executes trace, ledger integrity, lock status and available causal trace requests using the current CRAI session token.',
            'This does not test write approvals, mutation replay, full timeline interactions, or every UI route.',
            'A missing ledger event causes causal trace to be reported as skipped, not passed.'
        )
    }
    $fullPath=[IO.Path]::GetFullPath($OutputPath)
    $directory=[IO.Path]::GetDirectoryName($fullPath)
    if ($directory) { New-Item -ItemType Directory -Path $directory -Force | Out-Null }
    $report | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $fullPath -Encoding UTF8
    Write-Output ($report | ConvertTo-Json -Depth 12)
    if ($result -like 'FAIL*') { throw "Browser E2E failed: $result. Report: $fullPath" }
    Write-Host "PASS: CRAI browser workflow completed. Report: $fullPath"
}
finally {
    if ($socket.State -eq [System.Net.WebSockets.WebSocketState]::Open) {
        $socket.CloseAsync([System.Net.WebSockets.WebSocketCloseStatus]::NormalClosure,'complete',$cancel.Token).GetAwaiter().GetResult()
    }
    $socket.Dispose()
    $cancel.Dispose()
}
