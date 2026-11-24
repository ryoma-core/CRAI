param(
 [Parameter(Mandatory=$true)][int]$BackendProcessId,
 [Parameter(Mandatory=$true)][string]$BackendLogPath,
 [Parameter(Mandatory=$true)][string]$KnowledgeRoot,
 [string]$BaseUrl="http://127.0.0.1:8080",
 [ValidateSet("sync","rebuild")][string]$Operation="sync",
 [ValidateRange(1,300)][int]$TimeoutSeconds=120,
 [string]$EvidencePath=".\generation-crash-evidence.json"
)
$ErrorActionPreference="Stop"
$BaseUrl=$BaseUrl.TrimEnd("/")
$log=(Resolve-Path -LiteralPath $BackendLogPath).Path
$root=(Resolve-Path -LiteralPath $KnowledgeRoot).Path
$pointer=Join-Path $root "State\active-generation.txt"
$before=if(Test-Path -LiteralPath $pointer){(Get-Content -LiteralPath $pointer -Raw).Trim()}else{$null}
$offset=(Get-Item -LiteralPath $log).Length
$endpoint=if($Operation -eq "rebuild"){"/api/knowledge/rebuild"}else{"/api/knowledge/sync"}
$requestJob=Start-Job -ArgumentList "$BaseUrl$endpoint" -ScriptBlock {param($Uri) try{Invoke-RestMethod -Method Post -Uri $Uri -TimeoutSec 3600|ConvertTo-Json -Depth 20}catch{$_.Exception.Message}}
$deadline=(Get-Date).AddSeconds($TimeoutSeconds)
$markerFound=$false
while((Get-Date) -lt $deadline){
 $process=Get-Process -Id $BackendProcessId -ErrorAction SilentlyContinue
 if(-not $process){break}
 $stream=[System.IO.File]::Open($log,[System.IO.FileMode]::Open,[System.IO.FileAccess]::Read,[System.IO.FileShare]::ReadWrite)
 try{
  [void]$stream.Seek($offset,[System.IO.SeekOrigin]::Begin)
  $reader=[System.IO.StreamReader]::new($stream)
  $newText=$reader.ReadToEnd()
  $offset=$stream.Position
  if($newText -match "Knowledge generation built: generation_id="){$markerFound=$true;break}
 }finally{$stream.Dispose()}
 Start-Sleep -Milliseconds 100
}
if(-not $markerFound){Stop-Job $requestJob -ErrorAction SilentlyContinue;Remove-Job $requestJob -Force -ErrorAction SilentlyContinue;throw "Build marker not observed. No process was killed."}
Stop-Process -Id $BackendProcessId -Force
Start-Sleep -Milliseconds 500
$after=if(Test-Path -LiteralPath $pointer){(Get-Content -LiteralPath $pointer -Raw).Trim()}else{$null}
$null=Wait-Job -Job $requestJob -Timeout 10
if($requestJob.State -eq 'Running'){Stop-Job $requestJob -ErrorAction SilentlyContinue}
$requestResult=Receive-Job -Job $requestJob -ErrorAction SilentlyContinue
Remove-Job -Job $requestJob -Force -ErrorAction SilentlyContinue
$evidence=[ordered]@{
 created_at=(Get-Date).ToUniversalTime().ToString("o")
 operation=$Operation
 backend_process_id=$BackendProcessId
 backend_log=$log
 kill_trigger="generation-built log marker before embedding preparation, Retriever load, and activation"
 marker_observed=$markerFound
 active_generation_before=$before
 active_generation_after_kill=$after
 pointer_preserved=($before -eq $after)
 request_result=$requestResult
 next_step="Restart backend and run verify-generation-recovery.ps1."
}
$parent=Split-Path -Parent ([System.IO.Path]::GetFullPath($EvidencePath))
if(-not(Test-Path -LiteralPath $parent)){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
$evidence|ConvertTo-Json -Depth 20|Set-Content -LiteralPath $EvidencePath -Encoding utf8
$evidence|Format-List
if(-not $evidence.pointer_preserved){Write-Warning "Pointer changed before termination. This is a post-activation kill, not a pre-activation rollback test."}
