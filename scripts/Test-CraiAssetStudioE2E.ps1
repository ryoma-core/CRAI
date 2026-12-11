[CmdletBinding()]
param(
    [ValidateRange(1,65535)][int]$DevToolsPort=9222,
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$AssetProjectId,
    [string]$ApprovalJobId,
    [switch]$ConfirmApproval,
    [ValidateRange(5,120)][int]$TimeoutSeconds=30,
    [string]$OutputPath='.\artifacts\asset-studio-e2e.json'
)
$ErrorActionPreference='Stop'
if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'PowerShell 5.1 or later is required.' }
if ($ConfirmApproval -and -not $ApprovalJobId) { throw '-ConfirmApproval requires -ApprovalJobId.' }
if ($ApprovalJobId -and -not $ConfirmApproval) { throw 'Approval is a state-changing action. Supply -ConfirmApproval only for a safe pending test job.' }

$base="http://127.0.0.1:$DevToolsPort"
$targets=@(Invoke-RestMethod -Method Get -Uri "$base/json/list" -TimeoutSec 5)
$page=$targets | Where-Object { $_.type -eq 'page' -and $_.webSocketDebuggerUrl } | Select-Object -First 1
if (-not $page) { throw "No Chromium page found. Start Edge/Chrome with --remote-debugging-port=$DevToolsPort and open Asset Studio." }

$socket=[System.Net.WebSockets.ClientWebSocket]::new()
$cancel=[Threading.CancellationTokenSource]::new([TimeSpan]::FromSeconds($TimeoutSeconds))
$script:commandId=0
$events=New-Object System.Collections.Generic.List[object]
function Send-CdpCommand([string]$Method,[hashtable]$Params) {
    $script:commandId++
    $message=@{id=$script:commandId;method=$Method;params=$Params}|ConvertTo-Json -Depth 12 -Compress
    $bytes=[Text.Encoding]::UTF8.GetBytes($message)
    $segment=[ArraySegment[byte]]::new($bytes)
    $socket.SendAsync($segment,[System.Net.WebSockets.WebSocketMessageType]::Text,$true,$cancel.Token).GetAwaiter().GetResult()
    while ($true) {
        $buffer=New-Object byte[] 65536
        $received=[ArraySegment[byte]]::new($buffer)
        $stream=[IO.MemoryStream]::new()
        do {
            $result=$socket.ReceiveAsync($received,$cancel.Token).GetAwaiter().GetResult()
            if ($result.MessageType -eq [System.Net.WebSockets.WebSocketMessageType]::Close) { throw 'Browser DevTools socket closed unexpectedly.' }
            $stream.Write($buffer,0,$result.Count)
        } while (-not $result.EndOfMessage)
        $record=[Text.Encoding]::UTF8.GetString($stream.ToArray())|ConvertFrom-Json
        if ($record.method -eq 'Runtime.exceptionThrown') { [void]$events.Add($record.params.exceptionDetails.text) }
        if ($record.id -eq $script:commandId) {
            if ($record.error) { throw "CDP $Method failed: $($record.error.message)" }
            return $record.result
        }
    }
}

try {
    $socket.ConnectAsync([Uri]$page.webSocketDebuggerUrl,$cancel.Token).GetAwaiter().GetResult()
    [void](Send-CdpCommand 'Runtime.enable' @{})
    $projectLiteral=ConvertTo-Json -InputObject $AssetProjectId -Compress
    $jobLiteral=if($ApprovalJobId){ConvertTo-Json -InputObject $ApprovalJobId -Compress}else{'null'}
    $approvalLiteral=if($ConfirmApproval){'true'}else{'false'}
    $expression=@"
(async function(){
 const projectId=$projectLiteral, approvalJobId=$jobLiteral, confirmApproval=$approvalLiteral;
 const root=document.querySelector('.asset-workspace');
 const token=sessionStorage.getItem('crai-control-token')||'';
 const headers={Accept:'application/json'};
 if(token)headers['x-crai-control-token']=token;
 const get=async(url,withAuth=true)=>{
   const h={Accept:'application/json'};
   if(withAuth&&token)h['x-crai-control-token']=token;
   const response=await fetch(url,{headers:h,cache:'no-store'});
   const raw=await response.text(); let body=null;
   try{body=raw?JSON.parse(raw):null}catch{}
   return {status:response.status,ok:response.ok,body};
 };
 const checks=[];
 checks.push({name:'asset_studio_mounted',ok:!!root});
 checks.push({name:'control_token_present',ok:!!token});
 if(!root||!token)return {result:'FAIL_PRECONDITION',checks,reason:'Open Asset Studio and apply CRAI_CONTROL_TOKEN in this browser session.'};
 const unauth=await get('/api/asset-projects',false);
 checks.push({name:'project_list_rejects_unauthenticated_request',ok:[401,403,503].includes(unauth.status),status:unauth.status});
 const projects=await get('/api/asset-projects');
 checks.push({name:'authenticated_project_list',ok:projects.ok,status:projects.status});
 if(!projects.ok)return {result:'FAIL_API_AUTH',checks};
 const project=(projects.body.items||[]).find(item=>item.id===projectId);
 checks.push({name:'requested_asset_project_found',ok:!!project});
 if(!project)return {result:'FAIL_PROJECT_NOT_FOUND',checks};
 const card=document.querySelector('[data-asset-project-id="'+CSS.escape(projectId)+'"]');
 checks.push({name:'asset_project_card_rendered',ok:!!card});
 const jobs=await get('/api/asset-projects/'+encodeURIComponent(projectId)+'/jobs');
 const conversation=await get('/api/asset-projects/'+encodeURIComponent(projectId)+'/conversation');
 checks.push({name:'authenticated_job_read',ok:jobs.ok,status:jobs.status,job_count:jobs.body&&jobs.body.items?jobs.body.items.length:null});
 checks.push({name:'authenticated_conversation_read',ok:conversation.ok,status:conversation.status,message_count:conversation.body&&conversation.body.items?conversation.body.items.length:null});
 if(!jobs.ok||!conversation.ok)return {result:'FAIL_PROJECT_READ',checks};
 const jobItems=jobs.body.items||[];
 const artifact=jobItems.flatMap(job=>(job.artifacts||[]).map(item=>({job,artifact:item}))).find(item=>item.artifact&&item.artifact.url);
 let artifactCheck={name:'authenticated_artifact_download',ok:false,skipped:true,reason:'No artifact is currently available for this project.'};
 if(artifact&&artifact.artifact.size_bytes<=64*1024*1024){
   const response=await fetch(artifact.artifact.url,{headers:{'x-crai-control-token':token},cache:'no-store'});
   const bytes=await response.arrayBuffer();
   let digest='';
   if(response.ok){
     const hash=await crypto.subtle.digest('SHA-256',bytes);
     digest=Array.from(new Uint8Array(hash)).map(value=>value.toString(16).padStart(2,'0')).join('');
   }
   artifactCheck={name:'authenticated_artifact_download',ok:response.ok&&bytes.byteLength===artifact.artifact.size_bytes&&digest===artifact.artifact.sha256,skipped:false,status:response.status,expected_size:artifact.artifact.size_bytes,actual_size:bytes.byteLength,sha256_matches:digest===artifact.artifact.sha256};
 } else if(artifact) {
   artifactCheck={name:'authenticated_artifact_download',ok:false,skipped:true,reason:'Artifact exceeds the browser-side 64 MiB hashing limit; use the PowerShell/API integrity check for large artifacts.'};
 }
 checks.push(artifactCheck);
 let approval={requested:confirmApproval,ok:false,skipped:!confirmApproval};
 if(confirmApproval){
   const selected=jobItems.find(job=>job.id===approvalJobId);
   const safeAgent=!project.agent||project.agent.status==='revoked';
   if(!selected||selected.status!=='awaiting_approval'||!safeAgent){
     approval={requested:true,ok:false,skipped:false,reason:'Approval test requires an awaiting_approval job and no active or reconnectable Agent (agent must be absent or revoked).'};
   } else {
     const row=document.querySelector('[data-asset-job-id="'+CSS.escape(approvalJobId)+'"]');
     const approveButton=row&&Array.from(row.querySelectorAll('button')).find(button=>button.textContent.trim()==='Approve');
     if(!row||!approveButton){
       approval={requested:true,ok:false,skipped:false,reason:'Pending job or Approve button is not rendered in Asset Studio.'};
     } else {
       approveButton.click();
       const wait=ms=>new Promise(resolve=>setTimeout(resolve,ms));
       let state='awaiting_approval';
       for(let i=0;i<30;i++){await wait(250);const fresh=await get('/api/asset-projects/'+encodeURIComponent(projectId)+'/jobs');const current=(fresh.body.items||[]).find(job=>job.id===approvalJobId);state=current&&current.status;if(state==='queued')break;}
       let cancelled=false;
       if(state==='queued'){
         const freshRow=document.querySelector('[data-asset-job-id="'+CSS.escape(approvalJobId)+'"]');
         const cancelButton=freshRow&&Array.from(freshRow.querySelectorAll('button')).find(button=>button.textContent.trim()==='Cancel');
         if(cancelButton){
           cancelButton.click();
           for(let i=0;i<30;i++){await wait(250);const latest=await get('/api/asset-projects/'+encodeURIComponent(projectId)+'/jobs');const current=(latest.body.items||[]).find(job=>job.id===approvalJobId);if(current&&current.status==='cancelled'){cancelled=true;break;}}
         }
       }
       approval={requested:true,ok:state==='queued'&&cancelled,approved_status:state,cancelled:cancelled,reason:cancelled?null:'Approval or immediate cancellation did not reach the expected state.'};
     }
   }
 }
 checks.push({name:'ui_approval_and_cancel_workflow',ok:approval.ok,skipped:approval.skipped,details:approval});
 const required=checks.filter(item=>!item.skipped);
 const failed=required.filter(item=>!item.ok);
 const skipped=checks.filter(item=>item.skipped);
 const blockingSkipped=skipped.filter(item=>confirmApproval||item.name!=='ui_approval_and_cancel_workflow');
 const result=failed.length?'FAIL':blockingSkipped.length?'PARTIAL':'PASS';
 return {result,project_id:projectId,project_agent:project.agent||null,checks,required_check_count:required.length,failed_check_count:failed.length,skipped_check_count:skipped.length,approval};
})()
"@
    $evaluation=Send-CdpCommand 'Runtime.evaluate' @{expression=$expression;returnByValue=$true;awaitPromise=$true}
    if($evaluation.exceptionDetails){throw "Asset Studio browser workflow JavaScript failed: $($evaluation.exceptionDetails.text)"}
    $workflow=$evaluation.result.value
    if(-not $workflow){throw 'Asset Studio workflow returned no result.'}
    $report=[ordered]@{
        schema_version=1
        test='crai_asset_studio_browser_e2e'
        result=$workflow.result
        page_url=$page.url
        asset_project_id=$AssetProjectId
        approval_job_id=$ApprovalJobId
        approval_requested=[bool]$ConfirmApproval
        workflow=$workflow
        javascript_exceptions=$events.ToArray()
        limitations=@(
            'Approval execution is opt-in and requires -ConfirmApproval plus an explicit ApprovalJobId. The unified acceptance runner covers approval/apply/rollback in the disposable Project Engineering E2E; an unrequested Asset Studio approval is skipped without invalidating read-only artifact verification.',
            'To avoid dispatching a test job to a live worker, the approval workflow refuses projects with an online or offline paired Agent; the Agent must be absent or revoked.',
            'Artifact download is verified against the stored size and SHA-256 when an artifact exists and is at most 64 MiB; larger artifacts are skipped to avoid unbounded browser memory use.',
            'This browser run does not prove Blender, Cargo, or Bevy worker execution.'
        )
    }
    $full=[IO.Path]::GetFullPath($OutputPath)
    $parent=Split-Path -Parent $full
    if($parent){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
    $report|ConvertTo-Json -Depth 16|Set-Content -LiteralPath $full -Encoding UTF8
    $report|ConvertTo-Json -Depth 16
    if($workflow.result -like 'FAIL*'){throw "Asset Studio E2E failed: $($workflow.result). Report: $full"}
    Write-Host "Asset Studio E2E: $($workflow.result). Report: $full"
}
finally {
    if($socket.State -eq [System.Net.WebSockets.WebSocketState]::Open){
        $socket.CloseAsync([System.Net.WebSockets.WebSocketCloseStatus]::NormalClosure,'complete',$cancel.Token).GetAwaiter().GetResult()
    }
    $socket.Dispose()
    $cancel.Dispose()
}
