[CmdletBinding()]
param([string]$KnowledgeRoot,[string]$BaseUrl='http://127.0.0.1:8080')
# READ ONLY: no writes, sync, service changes, or directory creation.
$ErrorActionPreference='Continue'
$script:Results=[System.Collections.Generic.List[object]]::new()
function Add-Result([string]$Status,[string]$Area,[string]$Detail) {
  $script:Results.Add([pscustomobject]@{Status=$Status;Area=$Area;Detail=$Detail})
  $color=switch($Status){'PASS'{'Green'}'FAIL'{'Red'}default{'Yellow'}}
  Write-Host ("[{0}] {1}: {2}" -f $Status,$Area,$Detail) -ForegroundColor $color
}
function Get-EnvValue([string]$Name) {
  $v=[Environment]::GetEnvironmentVariable($Name,'Process'); if($v){return $v}
  $v=[Environment]::GetEnvironmentVariable($Name,'User'); if($v){return $v}
  return [Environment]::GetEnvironmentVariable($Name,'Machine')
}
function Normalize-Path([string]$Value) {
  if([string]::IsNullOrWhiteSpace($Value)){return $null}
  try{return [IO.Path]::GetFullPath([Environment]::ExpandEnvironmentVariables($Value)).TrimEnd('\','/')}catch{return $Value.TrimEnd('\','/')}
}
function Test-Overlap([string]$A,[string]$B) {
  if(-not $A -or -not $B){return $false}
  $a1=Normalize-Path $A; $b1=Normalize-Path $B
  return $a1.Equals($b1,[StringComparison]::OrdinalIgnoreCase) -or $a1.StartsWith($b1+'\',[StringComparison]::OrdinalIgnoreCase) -or $b1.StartsWith($a1+'\',[StringComparison]::OrdinalIgnoreCase)
}
function Read-Json([string]$Path) {
  if(-not (Test-Path -LiteralPath $Path -PathType Leaf)){return $null}
  try{return Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json}catch{Add-Result 'WARN' 'Manifest' ("Cannot parse {0}: {1}" -f $Path,$_.Exception.Message);return $null}
}
Write-Host ''; Write-Host '=== CRAI KNOWLEDGE SEPARATION DIAGNOSTIC (READ ONLY) ===' -ForegroundColor Cyan
Write-Host ("Computer={0}; User={1}; Time={2:o}" -f $env:COMPUTERNAME,$env:USERNAME,(Get-Date))
$svc=@{}
try {
  $entries=(Get-ItemProperty -LiteralPath 'HKLM:\SYSTEM\CurrentControlSet\Services\CRAI-Backend\Parameters' -Name AppEnvironmentExtra -ErrorAction Stop).AppEnvironmentExtra
  foreach($entry in @($entries)){if($entry -match '^([^=]+)=(.*)$'){$svc[$matches[1]]=$matches[2]}}
  Add-Result 'PASS' 'NSSM environment' ("Read service-specific environment ({0} entries)" -f $svc.Count)
} catch {Add-Result 'WARN' 'NSSM environment' ("Cannot read service-specific values; elevated PowerShell may be needed: {0}" -f $_.Exception.Message)}
function Get-Configured([string]$Name) {if($svc.ContainsKey($Name) -and $svc[$Name]){return $svc[$Name]};return Get-EnvValue $Name}
$root=if($KnowledgeRoot){Normalize-Path $KnowledgeRoot}else{ $v=Get-Configured 'CRAI_KNOWLEDGE_DIR';if($v){Normalize-Path $v}else{Join-Path $(if($env:CRAI_HOME){$env:CRAI_HOME}else{'D:\RYOMA-AI'}) 'Knowledge'} }
$source=Get-Configured 'CRAI_KNOWLEDGE_SOURCE_DIR';if(-not $source){$source=Join-Path $root 'Sources'};$source=Normalize-Path $source
$catalog=Get-Configured 'CRAI_KNOWLEDGE_CATALOG_DIR';if(-not $catalog){$catalog=Join-Path $root 'Catalog'};$catalog=Normalize-Path $catalog
$pRoot=Get-Configured 'CRAI_PERSONAL_KNOWLEDGE_DIR';$eRoot=Get-Configured 'CRAI_ENGINEERING_KB_DIR'
$pSource=Get-Configured 'CRAI_PERSONAL_KNOWLEDGE_SOURCE_DIR';$eSource=Get-Configured 'CRAI_ENGINEERING_KB_SOURCE_DIR'
$pCatalog=Get-Configured 'CRAI_PERSONAL_KNOWLEDGE_CATALOG_DIR';$eCatalog=Get-Configured 'CRAI_ENGINEERING_KB_CATALOG_DIR'
Write-Host '';Write-Host '--- Effective paths ---' -ForegroundColor Cyan
[pscustomobject]@{KnowledgeRoot=$root;SharedSourceRoot=$source;SharedCatalogRoot=$catalog;PersonalRoot=$pRoot;PersonalSource=$pSource;PersonalCatalog=$pCatalog;EngineeringRoot=$eRoot;EngineeringSource=$eSource;EngineeringCatalog=$eCatalog}|Format-List
if($pRoot -and $eRoot){if(Test-Overlap $pRoot $eRoot){Add-Result 'FAIL' 'Root isolation' 'Personal and Engineering roots overlap.'}else{Add-Result 'PASS' 'Root isolation' 'Dedicated roots are distinct.'}}else{Add-Result 'FAIL' 'Root isolation' 'Dedicated Personal/Engineering roots are not both configured; backend currently resolves one shared Knowledge root.'}
if($pSource -and $eSource){if(Test-Overlap $pSource $eSource){Add-Result 'FAIL' 'Source isolation' 'Personal and Engineering source roots overlap.'}else{Add-Result 'PASS' 'Source isolation' 'Dedicated source roots are distinct.'}}else{Add-Result 'FAIL' 'Source isolation' 'Dedicated Personal/Engineering source roots are not both configured.'}
if($pCatalog -and $eCatalog -and -not (Test-Overlap $pCatalog $eCatalog)){Add-Result 'PASS' 'Catalog isolation' 'Catalog roots are distinct.'}else{Add-Result 'FAIL' 'Catalog isolation' 'Separate catalog roots are not configured and verified.'}
if(Test-Path -LiteralPath $source -PathType Container){
  $pc=if(Test-Path (Join-Path $source 'Personal')){@(Get-ChildItem (Join-Path $source 'Personal') -File -Recurse -ErrorAction SilentlyContinue).Count}else{0}
  $ec=if(Test-Path (Join-Path $source 'Engineering')){@(Get-ChildItem (Join-Path $source 'Engineering') -File -Recurse -ErrorAction SilentlyContinue).Count}else{0}
  Add-Result 'WARN' 'Current inventory' ("One source root scan; Sources\Personal files={0}, Sources\Engineering files={1}. Other descendants may also be scanned." -f $pc,$ec)
}else{Add-Result 'WARN' 'Current inventory' ("Shared SourceRoot does not exist: {0}" -f $source)}
$pointer=Join-Path $root 'State\active-generation.txt'
$active=if(Test-Path -LiteralPath $pointer -PathType Leaf){(Get-Content -LiteralPath $pointer -Raw).Trim()}else{$null}
if($active -and $active -match '^[A-Za-z0-9._-]{1,128}$'){
  $gen=Join-Path $root ("Generations\{0}" -f $active);$manifest=Read-Json (Join-Path $gen 'manifest.json')
  $docs=if($manifest -and $manifest.documents){@($manifest.documents.PSObject.Properties).Count}else{0}
  $primary=Test-Path (Join-Path $gen 'embeddings.jsonl') -PathType Leaf;$secondary=Test-Path (Join-Path $gen 'embeddings.secondary.jsonl') -PathType Leaf
  Add-Result 'WARN' 'Active Generation' ("One active pointer={0}; manifest docs={1}; primary embeddings={2}; secondary embeddings={3}" -f $active,$docs,$primary,$secondary)
  Add-Result 'FAIL' 'Generation isolation' 'One shared active-generation pointer; independent Personal/Engineering pointers are not implemented.'
}else{Add-Result 'WARN' 'Active Generation' ("No readable pointer at {0}" -f $pointer)}
$cp=Join-Path $root 'State\EmbeddingCheckpoints';$cpCount=if(Test-Path $cp){@(Get-ChildItem $cp -Directory -ErrorAction SilentlyContinue).Count}else{0}
Add-Result 'WARN' 'Embedding checkpoints' ("Shared checkpoint root={0}; model-scoped child dirs={1}. Model scoping is not collection isolation." -f $cp,$cpCount)
$ann=Join-Path $root 'ANNArtifacts';$annCount=if(Test-Path $ann){@(Get-ChildItem $ann -Directory -ErrorAction SilentlyContinue).Count}else{0}
Add-Result 'WARN' 'ANN/HNSW' ("Shared ANN root={0}; child dirs={1}; per-collection namespace not verified." -f $ann,$annCount)
Write-Host '';Write-Host '--- Backend read-only GET checks ---' -ForegroundColor Cyan
try{$s=Invoke-RestMethod -Method Get -Uri "$($BaseUrl.TrimEnd('/'))/api/knowledge/pipeline/status" -TimeoutSec 8;Add-Result 'PASS' 'Knowledge API' ("Reachable; active_generation={0}; valid={1}" -f $s.active_generation,$s.valid)}catch{Add-Result 'WARN' 'Knowledge API' $_.Exception.Message}
try{$b=Invoke-RestMethod -Method Get -Uri "$($BaseUrl.TrimEnd('/'))/api/embedding/status" -TimeoutSec 8;Add-Result 'PASS' 'Embedding API' ("Reachable; primary={0}; secondary={1}; secondary_index={2}" -f $b.provider_configured,$b.secondary_embedding_configured,$b.secondary_vector_index_usable);Add-Result 'WARN' 'Embedding scope' 'Primary/Secondary are model roles on the same Generation, not Personal-vs-Engineering separation.'}catch{Add-Result 'WARN' 'Embedding API' $_.Exception.Message}
Write-Host '';Write-Host '--- llama-server process role hints ---' -ForegroundColor Cyan
$procs=@(Get-CimInstance Win32_Process -Filter "Name = 'llama-server.exe'" -ErrorAction SilentlyContinue)
if(-not $procs.Count){Add-Result 'WARN' 'Model processes' 'No visible llama-server.exe processes.'}
foreach($proc in $procs){$cmd=[string]$proc.CommandLine;$role=if($cmd -match 'gemma|mmproj'){'Gemma/Vision candidate'}elseif($cmd -match 'embedding|pooling'){'Embedding candidate'}elseif($cmd -match 'qwen'){'Qwen/Text-generation candidate'}else{'Unknown'};Add-Result 'WARN' 'Model process' ("PID={0}; role_hint={1}; command={2}" -f $proc.ProcessId,$role,$cmd)}
$text=Get-Configured 'CRAI_TEXT_MODEL_PATH';if(-not $text){$text=Get-Configured 'CRAI_MODEL'}
$vision=Get-Configured 'CRAI_VISION_MODEL_PATH';$primaryModel=Get-Configured 'CRAI_EMBEDDING_MODEL';$secondaryModel=Get-Configured 'CRAI_EMBEDDING_SECONDARY_MODEL'
Write-Host ("Text model: {0}{4}Vision model: {1}{4}Primary embedding: {2}{4}Secondary embedding: {3}" -f $text,$vision,$primaryModel,$secondaryModel,[Environment]::NewLine)
Write-Host '';Write-Host '=== SUMMARY ===' -ForegroundColor Cyan
$script:Results|Group-Object Status|ForEach-Object{Write-Host ("{0}: {1}" -f $_.Name,$_.Count)}
if(@($script:Results|Where-Object Status -eq 'FAIL').Count){Write-Host 'RESULT: NOT ISOLATED / gaps detected.' -ForegroundColor Red}else{Write-Host 'RESULT: No FAIL findings; WARN items still require review.' -ForegroundColor Yellow}
Write-Host 'Read-only diagnostic finished. No files or settings were changed.'
