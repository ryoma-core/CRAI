[CmdletBinding()]
param(
    [ValidateRange(1,65535)][int]$DevToolsPort = 9222,
    [string]$ExpectedUrlPattern = 'localhost|127\.0\.0\.1',
    [string]$ExpectedText = 'CRAI',
    [string]$ProjectId,
    [switch]$AllowRuntimeProfileSwitch,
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
    if ($evaluation.exceptionDetails) { throw "Browser page-state evaluation failed: $($evaluation.exceptionDetails.text)" }
    $pageState = $evaluation.result.value
    if (-not $pageState) { throw 'Browser evaluation returned no page state.' }
    if ($pageState.ready_state -ne 'complete' -and $pageState.ready_state -ne 'interactive') { throw "Unexpected document state: $($pageState.ready_state)" }
    if ([int]$pageState.root_child_count -lt 1) { throw 'React root is empty; the CRAI application did not mount.' }
    if ($ExpectedText -and $pageState.body_text -notmatch [regex]::Escape($ExpectedText)) { throw "Expected page text '$ExpectedText' was not found." }

    $allowRuntimeProfileSwitchLiteral = ConvertTo-Json -InputObject ([bool]$AllowRuntimeProfileSwitch) -Compress
    $navigationExpression = @'
(async function(){
  const allowRuntimeProfileSwitch = __ALLOW_RUNTIME_PROFILE_SWITCH__;
  const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
  const initialActiveButton = document.querySelector('button.nav-item.active');
  const initialActiveText = initialActiveButton ? initialActiveButton.textContent.trim() : '';
  let initialRuntimeProfile = null;
  try {
    const profileResponse = await fetch('/api/runtime/profile', { cache: 'no-store' });
    if (profileResponse.ok) {
      const profile = await profileResponse.json();
      if (profile && profile.switching_supported && ['general','asset'].includes(profile.active_profile)) {
        initialRuntimeProfile = profile.active_profile;
      }
    }
  } catch { /* Runtime profile support is optional for shell-only navigation. */ }

  async function waitForRuntimeProfile(expected) {
    if (!expected || initialRuntimeProfile === null) return true;
    for (let attempt = 0; attempt < 80; attempt++) {
      try {
        const response = await fetch('/api/runtime/profile', { cache: 'no-store' });
        if (response.ok) {
          const profile = await response.json();
          if (profile && profile.switching_supported && profile.active_profile === expected) return true;
        }
      } catch { /* Retry until the bounded wait expires. */ }
      await wait(250);
    }
    return false;
  }

  const targets = [
    {name:'general',label:'새 대화',view:()=>!!document.querySelector('.chat-area:not(.workspace-hidden)')},
    {name:'archives',label:'대화 보관함',view:()=>!!Array.from(document.querySelectorAll('.workspace-page h1')).find(node=>node.textContent.includes('대화 보관함'))},
    {name:'projects',label:'프로젝트',view:()=>!!Array.from(document.querySelectorAll('.workspace-page h1')).find(node=>node.textContent.trim()==='프로젝트')},
    {name:'intelligence',label:'시스템 인텔리전스',view:()=>!!document.querySelector('.intelligence-page')},
    {name:'knowledge',label:'지식 베이스',view:()=>!!document.querySelector('.knowledge-page h1')},
    {name:'assets',label:'Asset Studio',view:()=>!!document.querySelector('.asset-workspace')},
    {name:'evaluation',label:'평가',view:()=>!!document.querySelector('.evaluation-page')}
  ];
  const checks = [];
  for (const target of targets) {
    if (target.name === 'assets' && !allowRuntimeProfileSwitch) {
      checks.push({name:'navigation_'+target.name,ok:true,skipped:true,reason:'Asset Studio changes the active Runtime profile; pass -AllowRuntimeProfileSwitch to test it.'});
      continue;
    }
    const button = Array.from(document.querySelectorAll('button.nav-item'))
      .find(item => item.textContent.includes(target.label));
    if (!button) {
      checks.push({name:'navigation_'+target.name,ok:false,reason:'navigation button not found'});
      continue;
    }
    button.click();
    await wait(300);
    const expectedProfile = target.name === 'assets' ? 'asset' : 'general';
    const profileOk = await waitForRuntimeProfile(expectedProfile);
    const active = document.querySelector('button.nav-item.active');
    const activeText = active ? active.textContent.trim() : '';
    const activeOk = !!active && activeText.includes(target.label);
    const viewOk = target.view();
    checks.push({
      name:'navigation_'+target.name,
      ok:activeOk && viewOk && profileOk,
      active_ok:activeOk,
      view_ok:viewOk,
      runtime_profile_ok:profileOk,
      active_text:activeText,
      reason:!activeOk?'navigation state did not update':(!viewOk?'expected workspace content did not mount':(!profileOk?'Runtime profile did not reach the expected state':null))
    });
  }

  const restoreButton = Array.from(document.querySelectorAll('button.nav-item'))
    .find(item => initialActiveText && item.textContent.trim() === initialActiveText)
    || Array.from(document.querySelectorAll('button.nav-item')).find(item => item.textContent.includes('프로젝트'));
  if (restoreButton) {
    restoreButton.click();
    await wait(300);
  }
  const restoredViewButton = document.querySelector('button.nav-item.active');
  const restoredViewText = restoredViewButton ? restoredViewButton.textContent.trim() : '';
  const restoredView = !!restoredViewButton &&
    (initialActiveText ? restoredViewText === initialActiveText : restoredViewText.includes('프로젝트'));
  const runtimeProfileRestored = await waitForRuntimeProfile(initialRuntimeProfile);
  let finalRuntimeProfile = null;
  try {
    const profileResponse = await fetch('/api/runtime/profile', { cache: 'no-store' });
    if (profileResponse.ok) {
      const profile = await profileResponse.json();
      if (profile && profile.switching_supported) finalRuntimeProfile = profile.active_profile;
    }
  } catch { /* The restoration result above remains authoritative. */ }
  return {
    checks,
    initial_active_text:initialActiveText,
    restored_active_text:restoredViewText,
    restored_view:restoredView,
    runtime_profile_before:initialRuntimeProfile,
    runtime_profile_after:finalRuntimeProfile,
    runtime_profile_restored:runtimeProfileRestored &&
      (initialRuntimeProfile === null || finalRuntimeProfile === initialRuntimeProfile)
  };
})()
'@
    $navigationExpression = $navigationExpression -replace '__ALLOW_RUNTIME_PROFILE_SWITCH__', $allowRuntimeProfileSwitchLiteral
    $navigationEvaluation = Send-CdpCommand 'Runtime.evaluate' @{ expression=$navigationExpression; returnByValue=$true; awaitPromise=$true }
    if ($navigationEvaluation.exceptionDetails) { throw "Browser navigation workflow failed: $($navigationEvaluation.exceptionDetails.text)" }
    $navigationWorkflow = $navigationEvaluation.result.value
    if (-not $navigationWorkflow) { throw 'Browser navigation workflow returned no result.' }
    $failedNavigationChecks = @($navigationWorkflow.checks | Where-Object { -not $_.ok })
    $navigationSkippedChecks = @($navigationWorkflow.checks | Where-Object { $_.skipped -eq $true })
    $navigationRestorationFailed = -not $navigationWorkflow.restored_view -or -not $navigationWorkflow.runtime_profile_restored
    $apiFailed = $failedNavigationChecks.Count -gt 0 -or $navigationRestorationFailed

    $apiWorkflow = $null
    $uiWorkflow = $null
    if ($ProjectId) {
        $projectLiteral = ConvertTo-Json -InputObject $ProjectId -Compress
        $apiExpression = "(async function(){const projectId=$projectLiteral;const token=sessionStorage.getItem('crai-control-token')||'';const headers={Accept:'application/json'};if(token)headers['x-crai-control-token']=token;const get=async(url)=>{try{const response=await fetch(url,{headers:headers,cache:'no-store'});const raw=await response.text();let body=null;try{body=raw?JSON.parse(raw):null}catch{}return {status:response.status,ok:response.ok,body:body}}catch(error){return {status:0,ok:false,error:String(error)}}};const trace=await get('/api/projects/'+encodeURIComponent(projectId)+'/trace');const integrity=await get('/api/projects/'+encodeURIComponent(projectId)+'/events/verify');const projection=await get('/api/projects/'+encodeURIComponent(projectId)+'/events/projection');const locks=await get('/api/runtime/locks/status');let causal={ok:false,skipped:true,status:0,event_count:0};if(trace.ok&&trace.body&&trace.body.project_id===projectId){const events=Array.isArray(trace.body.events)?trace.body.events:[];const event=events.find(item=>item&&item.kind==='cross_system_event'&&typeof item.id==='string');if(event){const result=await get('/api/projects/'+encodeURIComponent(projectId)+'/events/'+encodeURIComponent(event.id)+'/trace');causal={ok:result.ok,skipped:false,status:result.status,event_count:result.body&&result.body.event_count,target_event_id:event.id}}}return {project_id:projectId,checks:[{name:'project_trace',ok:trace.ok&&trace.body&&trace.body.project_id===projectId,status:trace.status,event_count:trace.body&&trace.body.event_count},{name:'ledger_integrity',ok:integrity.ok&&integrity.body&&integrity.body.verified===true,status:integrity.status,verified:integrity.body&&integrity.body.verified},{name:'projection_checkpoint_read',ok:projection.ok&&projection.body&&projection.body.project_id===projectId&&['ready','not_built','checkpoint_invalid'].includes(projection.body.status),status:projection.status,projection_status:projection.body&&projection.body.status,valid:projection.body&&projection.body.valid},{name:'runtime_lock_status',ok:locks.ok,status:locks.status,lock_count:locks.body&&locks.body.lock_count},{name:'causal_trace',ok:causal.ok,skipped:causal.skipped,status:causal.status,event_count:causal.event_count}],causal:causal}})()"
        $apiEvaluation = Send-CdpCommand 'Runtime.evaluate' @{ expression=$apiExpression; returnByValue=$true; awaitPromise=$true }
        if ($apiEvaluation.exceptionDetails) { throw "Browser API workflow JavaScript failed: $($apiEvaluation.exceptionDetails.text)" }
        $apiWorkflow = $apiEvaluation.result.value
        if (-not $apiWorkflow) { throw 'Browser API workflow evaluation returned no result.' }
        $uiExpression = "(async function(){const projectId=$projectLiteral;const panel=Array.from(document.querySelectorAll('section')).find(node=>node.getAttribute('aria-label')==='Unified execution trace');if(!panel)return {panel_present:false,checks:[],reason:'Open the selected project Engineering workspace before running this browser E2E'};const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));const checks=[];const projectionPanel=panel.querySelector('section[aria-label=`"Cross-system projection checkpoint`"]');const projectionRefresh=projectionPanel&&Array.from(projectionPanel.querySelectorAll('button')).find(button=>button.textContent.includes('상태 조회'));if(projectionRefresh){projectionRefresh.click();await wait(300)}checks.push({name:'projection_checkpoint_panel',ok:!!projectionPanel&&!!projectionRefresh});const refresh=Array.from(panel.querySelectorAll('.project-trace-heading button')).find(button=>button.textContent.includes('새로고침'));if(refresh){refresh.click();await wait(800)}checks.push({name:'trace_panel_present',ok:true});checks.push({name:'refresh_control',ok:!!refresh});const headers={Accept:'application/json'};const token=sessionStorage.getItem('crai-control-token')||'';if(token)headers['x-crai-control-token']=token;const response=await fetch('/api/projects/'+encodeURIComponent(projectId)+'/trace',{headers:headers,cache:'no-store'});if(!response.ok)throw new Error('Project trace API returned HTTP '+response.status);const body=await response.json();const events=Array.isArray(body.events)?body.events:[];const allButton=Array.from(panel.querySelectorAll('.project-trace-filters button')).find(button=>button.textContent.trim()==='ALL');if(allButton){allButton.click();await wait(100)}const correlationEvent=events.find(event=>event&&[event.correlation_id,event.query_execution_id,event.resource_id,event.run_id,event.task_id].some(value=>typeof value==='string'&&value.length>0));let correlationOk=false;if(correlationEvent){const input=Array.from(panel.querySelectorAll('input')).find(node=>node.getAttribute('aria-label')==='Correlation ID filter');if(input){const value=[correlationEvent.correlation_id,correlationEvent.query_execution_id,correlationEvent.resource_id,correlationEvent.run_id,correlationEvent.task_id].find(item=>typeof item==='string'&&item.length>0);const expected=events.filter(event=>[event.correlation_id,event.query_execution_id,event.resource_id,event.run_id,event.task_id].some(item=>typeof item==='string'&&item.toLowerCase().includes(value.toLowerCase()))).length;const setter=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set;setter.call(input,value);input.dispatchEvent(new Event('input',{bubbles:true}));await wait(250);const actual=panel.querySelectorAll('.project-trace-event').length;correlationOk=actual===expected&&actual>0;const resetInput=Array.from(panel.querySelectorAll('input')).find(node=>node.getAttribute('aria-label')==='Correlation ID filter');if(resetInput){setter.call(resetInput,'');resetInput.dispatchEvent(new Event('input',{bubbles:true}));await wait(200)}}}checks.push({name:'correlation_filter',ok:correlationOk,skipped:!correlationEvent});const crossEvents=events.filter(event=>event&&event.kind==='cross_system_event');const crossEvent=crossEvents.find(event=>typeof event.external_event_id==='string'&&event.external_event_id.length>0)||crossEvents[0];let producerFilterOk=false;if(crossEvents.length){const filterButton=Array.from(panel.querySelectorAll('.project-trace-filters button')).find(button=>button.textContent.trim()==='CROSS SYSTEM_EVENT');if(filterButton){filterButton.click();await wait(200);const articles=Array.from(panel.querySelectorAll('.project-trace-event'));const kinds=articles.map(article=>article.querySelector('.project-trace-event-meta span')?.textContent.trim());producerFilterOk=articles.length===crossEvents.length&&kinds.every(kind=>kind==='cross system_event');const resetAllButton=Array.from(panel.querySelectorAll('.project-trace-filters button')).find(button=>button.textContent.trim()==='ALL');if(resetAllButton){resetAllButton.click();await wait(150)}}}checks.push({name:'producer_filter',ok:producerFilterOk,skipped:crossEvents.length===0});let detailOk=false;let playbackOk=false;const firstArticle=panel.querySelector('.project-trace-event');if(firstArticle){const detailButton=Array.from(firstArticle.querySelectorAll('button')).find(button=>button.textContent.includes('상세 보기'));if(detailButton){detailButton.click();await wait(100);const detail=firstArticle.querySelector('pre');if(detail){try{const parsed=JSON.parse(detail.textContent);detailOk=events.some(event=>event.id===parsed.id&&event.kind===parsed.kind)}catch{detailOk=false}const close=Array.from(firstArticle.querySelectorAll('button')).find(button=>button.textContent.includes('상세 닫기'));if(close)close.click()}}const playButton=Array.from(firstArticle.querySelectorAll('button')).find(button=>button.textContent.includes('이 이벤트부터 보기'));if(playButton){const selectedText=firstArticle.querySelector('.project-trace-event-meta span')?.textContent.trim();playButton.click();await wait(150);const replay=panel.querySelector('.project-trace-replay');const replayJson=replay?.querySelector('pre');if(replayJson){try{const parsed=JSON.parse(replayJson.textContent);playbackOk=events.some(event=>event.id===parsed.id&&event.kind===parsed.kind)&&replay.querySelector('strong')?.textContent.includes('READ-ONLY EVIDENCE PLAYBACK')}catch{playbackOk=false}}const closePlayback=Array.from(panel.querySelectorAll('.project-trace-replay button')).find(button=>button.textContent.includes('타임라인 닫기'));if(closePlayback)closePlayback.click()}}checks.push({name:'event_detail_expansion',ok:detailOk,skipped:!firstArticle});checks.push({name:'read_only_evidence_playback',ok:playbackOk,skipped:!firstArticle});let reconciliationOk=false;if(crossEvent&&typeof crossEvent.external_event_id==='string'&&crossEvent.external_event_id.length){const source=Array.from(panel.querySelectorAll('select')).find(node=>node.getAttribute('aria-label')==='Event producer source');if(source){const selectSetter=Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype,'value').set;selectSetter.call(source,crossEvent.source);source.dispatchEvent(new Event('change',{bubbles:true}));await wait(100);const textSetter=Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype,'value').set;const expectedEvents=Array.from(panel.querySelectorAll('textarea')).find(node=>node.getAttribute('aria-label')==='Expected producer events with optional integrity expectations');const currentIds=Array.from(panel.querySelectorAll('textarea')).find(node=>node.getAttribute('aria-label')==='Expected external event IDs');let integrityExpectationUsed=false;if(expectedEvents&&typeof crossEvent.event_type==='string'&&crossEvent.event_type.length){textSetter.call(expectedEvents,JSON.stringify([{external_event_id:crossEvent.external_event_id,event_type:crossEvent.event_type}]));expectedEvents.dispatchEvent(new Event('input',{bubbles:true}));integrityExpectationUsed=true}else if(currentIds){textSetter.call(currentIds,crossEvent.external_event_id);currentIds.dispatchEvent(new Event('input',{bubbles:true}))}if(expectedEvents||currentIds){await wait(100);const readySubmit=Array.from(panel.querySelectorAll('button')).find(button=>button.textContent.includes('Ledger 대조'));readySubmit?.click();for(let i=0;i<30;i++){await wait(150);const result=panel.querySelector('.project-trace-reconciliation-result');if(result){const text=result.innerText;reconciliationOk=text.includes('COMPLETE')&&text.includes('1/1');break}}}checks.push({name:'producer_reconciliation_integrity_expectation',ok:reconciliationOk&&integrityExpectationUsed,skipped:!integrityExpectationUsed})}}checks.push({name:'producer_reconciliation',ok:reconciliationOk,skipped:!crossEvent||!crossEvent.external_event_id});let artifactNavigationOk=false;const assetEvent=events.find(event=>event&&event.kind==='asset_job'&&typeof event.asset_project_id==='string'&&event.asset_project_id.length>0);if(assetEvent){const article=Array.from(panel.querySelectorAll('.project-trace-event')).find(node=>node.getAttribute('data-trace-event-id')===assetEvent.id&&node.getAttribute('data-trace-event-kind')==='asset_job');const openAsset=article&&Array.from(article.querySelectorAll('button')).find(button=>button.textContent.includes('Asset Studio에서 작업 열기'));if(openAsset){openAsset.click();for(let i=0;i<50;i++){await wait(150);const card=Array.from(document.querySelectorAll('[data-asset-project-id]')).find(node=>node.getAttribute('data-asset-project-id')===assetEvent.asset_project_id);const job=card&&Array.from(card.querySelectorAll('[data-asset-job-id]')).find(node=>node.getAttribute('data-asset-job-id')===assetEvent.id);if(card&&job){artifactNavigationOk=true;break}}}}checks.push({name:'trace_to_asset_artifact_navigation',ok:artifactNavigationOk,skipped:!assetEvent});return {panel_present:true,project_id:projectId,event_count:events.length,cross_system_event_count:crossEvents.length,rendered_event_count:panel.querySelectorAll('.project-trace-event').length,checks:checks}})()"
        $uiEvaluation = Send-CdpCommand 'Runtime.evaluate' @{ expression=$uiExpression; returnByValue=$true; awaitPromise=$true }
        if ($uiEvaluation.exceptionDetails) { throw "Browser UI workflow JavaScript failed: $($uiEvaluation.exceptionDetails.text)" }
        $uiWorkflow = $uiEvaluation.result.value
        if (-not $uiWorkflow) { throw 'Browser UI workflow returned no result.' }
        if (-not $uiWorkflow.panel_present) { throw $uiWorkflow.reason }
        $failedUiChecks = @($uiWorkflow.checks | Where-Object { -not $_.ok -and $_.skipped -ne $true })
        $uiSkippedChecks = @($uiWorkflow.checks | Where-Object { $_.skipped -eq $true })
        if ($failedUiChecks.Count -gt 0) { $apiFailed = $true }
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

    $uiInconclusive = $ProjectId -and (($uiSkippedChecks.Count -gt 0) -or ($apiWorkflow.causal.skipped -eq $true))
    $navigationInconclusive = $navigationSkippedChecks.Count -gt 0
    $screenshotMissing = -not $screenshot
    $result = if ($events.Count -gt 0) { 'FAIL_BROWSER_ERRORS' } elseif ($apiFailed) { 'FAIL_API_WORKFLOW' } elseif ($navigationInconclusive -or ($ProjectId -and ($uiInconclusive -or $screenshotMissing))) { 'PARTIAL_INSUFFICIENT_EVIDENCE' } elseif ($ProjectId) { 'PASS_API_WORKFLOW' } elseif ($screenshotMissing) { 'PARTIAL_SCREENSHOT_UNAVAILABLE' } else { 'PASS_SHELL_ONLY' }
    $report = [ordered]@{
        schema_version=2
        test='crai_browser_e2e'
        result=$result
        sampled_at_utc=(Get-Date).ToUniversalTime().ToString('o')
        browser_target_url=$page.url
        project_id=$ProjectId
        page_state=$pageState
        navigation_workflow=$navigationWorkflow
        api_workflow=$apiWorkflow
        ui_workflow=$uiWorkflow
        ui_skipped_check_count=if($ProjectId){$uiSkippedChecks.Count}else{0}
        screenshot_path=$screenshot
        screenshot_status=if($screenshot){'CAPTURED'}else{'UNAVAILABLE'}
        browser_errors=$events.ToArray()
        warnings=$warnings.ToArray()
        limitations=@(
            'The browser validates General, Archives, Projects, Intelligence, Knowledge, Asset Studio, and Evaluation content mounts. Asset Studio is skipped unless -AllowRuntimeProfileSwitch is explicitly supplied.',
            'With -AllowRuntimeProfileSwitch, the browser waits for each Runtime profile transition and restores the original active workspace and Runtime profile; failed restoration is a hard failure. Without the switch, the report is PARTIAL because Asset Studio was not exercised.',
            'Without ProjectId this is a shell-only React mount smoke test.',
            'With ProjectId the browser executes trace, ledger integrity, projection checkpoint read, lock status and available causal trace requests using the current CRAI session token.',
            'The UI workflow verifies the projection checkpoint panel and read control, correlation filtering by expected-versus-rendered event counts, producer filtering by actual rendered event kinds/counts, detail JSON identity, playback event identity, read-only producer reconciliation, and navigation from an asset-job trace event to the exact Asset Studio project/job card. When the trace exposes event_type, the browser submits the structured expected_events JSON contract instead of falling back to ID-only reconciliation.',
            'Data-dependent UI checks that cannot run are reported as skipped and force PARTIAL rather than PASS.',
            'A missing ledger event causes causal trace to be reported as skipped, not passed.',
            'Screenshot capture is required for a complete browser workflow PASS.',
            'Projection rebuild remains a write operation and is not triggered by this browser suite. Workspace write approvals, mutation replay, and every component-specific action still require their dedicated disposable-target acceptance scripts.'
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
