param(
 [Parameter(Mandatory=$true)][int]$BackendProcessId,
 [Parameter(Mandatory=$true)][string]$KnowledgeRoot,
 [string]$BaseUrl="http://127.0.0.1:8080",
 [ValidateRange(1,120)][int]$KillAfterSeconds=3,
 [ValidateRange(60,7200)][int]$TimeoutSeconds=3600,
 [switch]$ConfirmIsolatedTestBackend,
 [string]$OutputPath=".\\knowledge-sync-crash-test.json"
)
$ErrorActionPreference="Stop"
if(-not $ConfirmIsolatedTestBackend){throw "Refusing to terminate a process without -ConfirmIsolatedTestBackend."}
$uri=[uri]$BaseUrl
if($uri.Scheme -ne "http" -or $uri.Host -notin @("127.0.0.1","localhost","::1")){throw "Crash test is restricted to a local HTTP backend."}
$root=(Resolve-Path -LiteralPath $KnowledgeRoot).Path
$marker=Join-Path $root ".crai-isolated-test-root"
if(-not(Test-Path -LiteralPath $marker -PathType Leaf)){throw "Create the marker file '$marker' only inside a disposable test Knowledge root."}
$status=Invoke-RestMethod -Method Get -Uri "$($BaseUrl.TrimEnd('/'))/api/knowledge/pipeline/status" -TimeoutSec 30
$reported=[System.IO.Path]::GetFullPath([string]$status.knowledge_root)
if(-not [string]::Equals($reported,$root,[System.StringComparison]::OrdinalIgnoreCase)){throw "Backend Knowledge root mismatch. Expected '$root', API reports '$reported'."}
$process=Get-Process -Id $BackendProcessId -ErrorAction Stop
if($process.Id -eq $PID){throw "Refusing to terminate the PowerShell test runner itself."}
$job=Start-Job -ArgumentList $BaseUrl.TrimEnd('/'),$TimeoutSeconds -ScriptBlock {
 param($Url,$Timeout)
 try{$r=Invoke-RestMethod -Method Post -Uri "$Url/api/knowledge/sync" -TimeoutSec $Timeout;[pscustomobject]@{completed=$true;success=[bool]$r.success;generation_id=$r.stats.generation_id;error=$null}}
 catch{[pscustomobject]@{completed=$true;success=$false;generation_id=$null;error=$_.Exception.Message}}
}
Start-Sleep -Seconds $KillAfterSeconds
$stillRunning=Get-Process -Id $BackendProcessId -ErrorAction SilentlyContinue
if(-not $stillRunning){Stop-Job $job -ErrorAction SilentlyContinue;Remove-Job $job -Force;throw "Backend exited before the requested kill point; no forced termination was performed."}
Stop-Process -Id $BackendProcessId -Force
$exitDeadline=(Get-Date).AddSeconds(30)
do{Start-Sleep -Milliseconds 250;$alive=Get-Process -Id $BackendProcessId -ErrorAction SilentlyContinue}while($alive -and (Get-Date) -lt $exitDeadline)
if($alive){throw "Backend PID $BackendProcessId did not exit after Stop-Process."}
$jobResult=Wait-Job $job -Timeout 30
$request=@(Receive-Job $job -ErrorAction SilentlyContinue)
Remove-Job $job -Force -ErrorAction SilentlyContinue
$result=[ordered]@{
 created_at=(Get-Date).ToUniversalTime().ToString("o")
 backend_process_id=$BackendProcessId
 backend_terminated=$true
 kill_after_seconds=$KillAfterSeconds
 knowledge_root=$root
 sync_request_result=$request
 restart_required=$true
 next_step="Restart the isolated backend with CRAI_KNOWLEDGE_DIR and CRAI_KNOWLEDGE_SOURCE_DIR pointing to this same test root, then run verify-generation-recovery.ps1 and inspect resumed_documents and embedding generated/reused counts."
}
$parent=Split-Path -Parent ([System.IO.Path]::GetFullPath($OutputPath))
if(-not(Test-Path -LiteralPath $parent)){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
$result|ConvertTo-Json -Depth 20|Set-Content -LiteralPath $OutputPath -Encoding utf8
$result|ConvertTo-Json -Depth 10
