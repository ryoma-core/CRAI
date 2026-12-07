[CmdletBinding()]
param(
 [string]$RuntimeBaseUrl='http://127.0.0.1:8081',
 [ValidateRange(1,3600)][int]$DurationSeconds=60,
 [ValidateRange(1,30)][int]$SampleIntervalSeconds=2,
 [string]$ExpectedModelId,
 [ValidateRange(0,1048576)][int]$ExpectedContextTokens=0,
 [string]$ExpectedCacheTypeK,
 [string]$ExpectedCacheTypeV,
 [ValidateRange(-1,1000)][int]$ExpectedGpuLayers=-1,
 [ValidateRange(0.5,1.0)][double]$MinimumSampleRatio=0.8,
 [int]$RuntimeProcessId=0,
 [string]$OutputPath='.\artifacts\runtime-telemetry.json'
)
$ErrorActionPreference='Stop'
if($PSVersionTable.PSVersion -lt [Version]'5.1'){throw 'PowerShell 5.1 or later is required.'}
$base=$RuntimeBaseUrl.TrimEnd('/')
$nvidia=Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue
function Get-GpuSnapshot {
 if(-not $nvidia){return $null}
 $rows=@(& $nvidia.Source '--query-gpu=index,uuid,name,memory.used,memory.free,memory.total,utilization.gpu' '--format=csv,noheader,nounits' 2>$null)
 if($LASTEXITCODE -ne 0){return $null}
 $devices=@(foreach($line in $rows){$v=$line -split ',\s*';if($v.Count -ge 7){[pscustomobject]@{index=$v[0];uuid=$v[1];name=$v[2];used_mib=[int]$v[3];free_mib=[int]$v[4];total_mib=[int]$v[5];utilization_percent=[int]$v[6]}}})
 $proc=@(& $nvidia.Source '--query-compute-apps=pid,process_name,used_memory' '--format=csv,noheader,nounits' 2>$null)
  $processes=@(foreach($line in $proc){$v=$line -split ',\s*';if($v.Count -ge 3){$used=$null;if($v[2] -match '^\d+$'){$used=[int]$v[2]};[pscustomobject]@{pid=$v[0];name=$v[1];used_mib=$used;matches_requested_pid=($RuntimeProcessId -gt 0 -and $v[0] -eq [string]$RuntimeProcessId)}}})
 return [pscustomobject]@{devices=$devices;compute_processes=$processes}
}
$started=(Get-Date).ToUniversalTime()
$watch=[Diagnostics.Stopwatch]::StartNew()
$samples=[Collections.Generic.List[object]]::new()
$errors=[Collections.Generic.List[string]]::new()
while($watch.Elapsed.TotalSeconds -lt $DurationSeconds){
 $at=(Get-Date).ToUniversalTime().ToString('o')
 try{
  $props=Invoke-RestMethod -Method Get -Uri ($base+'/props') -TimeoutSec 8
  $modelPath=[string]$props.model_path
  $alias=[string]$props.model_alias
  $modelName=if($alias){$alias}elseif($modelPath){[IO.Path]::GetFileName($modelPath)}else{$null}
  $nctx=$props.default_generation_settings.n_ctx
  $fields=[ordered]@{n_ctx=$nctx;n_batch=$props.default_generation_settings.n_batch;n_ubatch=$props.default_generation_settings.n_ubatch;n_gpu_layers=$props.n_gpu_layers;cache_type_k=$props.cache_type_k;cache_type_v=$props.cache_type_v;kv_cache=$props.kv_cache;kv_cache_size=$props.kv_cache_size;flash_attn=$props.flash_attn}
  $observed=[ordered]@{}
  foreach($key in $fields.Keys){if($null -ne $fields[$key]){$observed[$key]=$fields[$key]}}
  $samples.Add([pscustomobject]@{sampled_at_utc=$at;reachable=$true;model_name=$modelName;runtime_context_tokens=$nctx;observed_fields=$observed;gpu=Get-GpuSnapshot})
 }catch{$errors.Add($at+' '+$_.Exception.Message);$samples.Add([pscustomobject]@{sampled_at_utc=$at;reachable=$false;error=$_.Exception.Message;gpu=Get-GpuSnapshot})}
 if($watch.Elapsed.TotalSeconds -lt $DurationSeconds){Start-Sleep -Seconds $SampleIntervalSeconds}
}
$watch.Stop()
$reachable=@($samples|Where-Object reachable).Count
$expectedSamples=[Math]::Max(1,[Math]::Ceiling($DurationSeconds/$SampleIntervalSeconds))
$minimumSamples=[Math]::Max(1,[Math]::Ceiling($expectedSamples*$MinimumSampleRatio))
$sampleCoverage=if($expectedSamples){[Math]::Round($samples.Count/$expectedSamples,4)}else{0}
$models=@($samples|Where-Object reachable|ForEach-Object {$_.model_name}|Where-Object {$_}|Sort-Object -Unique)
$contexts=@($samples|Where-Object reachable|ForEach-Object {$_.runtime_context_tokens}|Where-Object {$_}|Sort-Object -Unique)
$kv=@($samples|Where-Object reachable|ForEach-Object {$_.observed_fields}|ForEach-Object {$_.GetEnumerator()}|Where-Object {$_.Key -match 'kv|cache_type_[kv]'}|ForEach-Object {$_.Key+'='+$_.Value}|Sort-Object -Unique)
$modelCheck=if(-not $ExpectedModelId){'NOT_REQUESTED'}elseif(@($models|Where-Object {$_ -like ('*'+$ExpectedModelId+'*')}).Count){'MATCH'}else{'MISMATCH'}
$ctxCheck=if($ExpectedContextTokens -eq 0){'NOT_REQUESTED'}elseif($contexts -contains $ExpectedContextTokens){'MATCH'}else{'MISMATCH'}
$cacheKValues=@($samples|Where-Object reachable|ForEach-Object {$_.observed_fields.cache_type_k}|Where-Object {$_}|Sort-Object -Unique)
$cacheVValues=@($samples|Where-Object reachable|ForEach-Object {$_.observed_fields.cache_type_v}|Where-Object {$_}|Sort-Object -Unique)
$gpuLayerValues=@($samples|Where-Object reachable|ForEach-Object {$_.observed_fields.n_gpu_layers}|Where-Object {$null -ne $_}|Sort-Object -Unique)
$cacheKCheck=if(-not $ExpectedCacheTypeK){'NOT_REQUESTED'}elseif($cacheKValues.Count -eq 0){'NOT_EXPOSED'}elseif($cacheKValues -contains $ExpectedCacheTypeK){'MATCH'}else{'MISMATCH'}
$cacheVCheck=if(-not $ExpectedCacheTypeV){'NOT_REQUESTED'}elseif($cacheVValues.Count -eq 0){'NOT_EXPOSED'}elseif($cacheVValues -contains $ExpectedCacheTypeV){'MATCH'}else{'MISMATCH'}
$gpuLayerCheck=if($ExpectedGpuLayers -lt 0){'NOT_REQUESTED'}elseif($gpuLayerValues.Count -eq 0){'NOT_EXPOSED'}elseif($gpuLayerValues -contains $ExpectedGpuLayers){'MATCH'}else{'MISMATCH'}
$processSamples=@($samples|Where-Object reachable|ForEach-Object {$_.gpu.compute_processes}|Where-Object { $_.matches_requested_pid -and $null -ne $_.used_mib })
$processVramCheck=if($RuntimeProcessId -le 0){'NOT_REQUESTED'}elseif($processSamples.Count -gt 0){'MATCH'}else{'NOT_OBSERVED'}
$metadataMismatch=($modelCheck -eq 'MISMATCH' -or $ctxCheck -eq 'MISMATCH' -or $cacheKCheck -eq 'MISMATCH' -or $cacheVCheck -eq 'MISMATCH' -or $gpuLayerCheck -eq 'MISMATCH')
$metadataMissing=($cacheKCheck -eq 'NOT_EXPOSED' -or $cacheVCheck -eq 'NOT_EXPOSED' -or $gpuLayerCheck -eq 'NOT_EXPOSED' -or $processVramCheck -eq 'NOT_OBSERVED')
$result=if($reachable -eq 0){'FAIL_NO_REACHABLE_SAMPLES'}elseif($samples.Count -lt $minimumSamples){'FAIL_INSUFFICIENT_SAMPLE_COVERAGE'}elseif($reachable -lt $samples.Count){'PARTIAL_RUNTIME_UNREACHABLE_SAMPLES'}elseif($metadataMismatch){'FAIL_RUNTIME_METADATA_MISMATCH'}elseif($metadataMissing){'PARTIAL_RUNTIME_METADATA_NOT_EXPOSED'}else{'PASS'}
$report=[ordered]@{schema_version=2;test='crai_runtime_live_telemetry';result=$result;started_at_utc=$started.ToString('o');finished_at_utc=(Get-Date).ToUniversalTime().ToString('o');runtime_props_uri=($base+'/props');expected_model_id=$ExpectedModelId;observed_model_names=$models;model_identity_check=$modelCheck;expected_context_tokens=$ExpectedContextTokens;observed_context_tokens=$contexts;context_check=$ctxCheck;expected_cache_type_k=$ExpectedCacheTypeK;observed_cache_type_k=$cacheKValues;cache_type_k_check=$cacheKCheck;expected_cache_type_v=$ExpectedCacheTypeV;observed_cache_type_v=$cacheVValues;cache_type_v_check=$cacheVCheck;expected_gpu_layers=$ExpectedGpuLayers;observed_gpu_layers=$gpuLayerValues;gpu_layers_check=$gpuLayerCheck;process_vram_check=$processVramCheck;runtime_process_vram_samples=$processSamples;expected_samples=$expectedSamples;minimum_samples=$minimumSamples;minimum_sample_ratio=$MinimumSampleRatio;sample_coverage_ratio=$sampleCoverage;sample_coverage_check=if($samples.Count -ge $minimumSamples){'PASS'}else{'FAIL'};kv_metadata_status=if($kv.Count){'FIELDS_EXPOSED_AND_EXPECTED_FIELDS_VALIDATED'}else{'NOT_EXPOSED_BY_RUNTIME_PROPS'};observed_kv_related_fields=$kv;runtime_pid=$RuntimeProcessId;gpu_telemetry_provider=if($nvidia){'nvidia-smi'}else{'UNAVAILABLE'};reachable_samples=$reachable;total_samples=$samples.Count;errors=$errors.ToArray();samples=$samples.ToArray();limitations=@('Device VRAM includes unrelated processes; per-process memory depends on nvidia-smi compute accounting.','n_ctx is context capacity, not measured KV allocator usage.','Exposed KV fields require validation against the exact llama.cpp build and model architecture.','Sampling can miss short VRAM peaks.','Sample coverage is measured against duration/sample interval; slow endpoints can reduce achieved coverage.')}
$full=[IO.Path]::GetFullPath($OutputPath);$parent=Split-Path -Parent $full;if($parent){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
$report|ConvertTo-Json -Depth 12|Set-Content -LiteralPath $full -Encoding UTF8
$report|ConvertTo-Json -Depth 12
if($result -ne 'PASS'){throw ('Runtime telemetry acceptance failed: '+$result+'. KV-K='+$cacheKCheck+' KV-V='+$cacheVCheck+' GPU-Layers='+$gpuLayerCheck+' Process-VRAM='+$processVramCheck+'. Report: '+$full)}
Write-Host ('Runtime telemetry: '+$result+'; KV: '+$report.kv_metadata_status+'; '+$full)
){[int]$v[2]}else{$null};matches_requested_pid=($RuntimeProcessId -gt 0 -and $v[0] -eq [string]$RuntimeProcessId)}}})
 return [pscustomobject]@{devices=$devices;compute_processes=$processes}
}
$started=(Get-Date).ToUniversalTime()
$watch=[Diagnostics.Stopwatch]::StartNew()
$samples=[Collections.Generic.List[object]]::new()
$errors=[Collections.Generic.List[string]]::new()
while($watch.Elapsed.TotalSeconds -lt $DurationSeconds){
 $at=(Get-Date).ToUniversalTime().ToString('o')
 try{
  $props=Invoke-RestMethod -Method Get -Uri ($base+'/props') -TimeoutSec 8
  $modelPath=[string]$props.model_path
  $alias=[string]$props.model_alias
  $modelName=if($alias){$alias}elseif($modelPath){[IO.Path]::GetFileName($modelPath)}else{$null}
  $nctx=$props.default_generation_settings.n_ctx
  $fields=[ordered]@{n_ctx=$nctx;n_batch=$props.default_generation_settings.n_batch;n_ubatch=$props.default_generation_settings.n_ubatch;n_gpu_layers=$props.n_gpu_layers;cache_type_k=$props.cache_type_k;cache_type_v=$props.cache_type_v;kv_cache=$props.kv_cache;kv_cache_size=$props.kv_cache_size;flash_attn=$props.flash_attn}
  $observed=[ordered]@{}
  foreach($key in $fields.Keys){if($null -ne $fields[$key]){$observed[$key]=$fields[$key]}}
  $samples.Add([pscustomobject]@{sampled_at_utc=$at;reachable=$true;model_name=$modelName;runtime_context_tokens=$nctx;observed_fields=$observed;gpu=Get-GpuSnapshot})
 }catch{$errors.Add($at+' '+$_.Exception.Message);$samples.Add([pscustomobject]@{sampled_at_utc=$at;reachable=$false;error=$_.Exception.Message;gpu=Get-GpuSnapshot})}
 if($watch.Elapsed.TotalSeconds -lt $DurationSeconds){Start-Sleep -Seconds $SampleIntervalSeconds}
}
$watch.Stop()
$reachable=@($samples|Where-Object reachable).Count
$expectedSamples=[Math]::Max(1,[Math]::Ceiling($DurationSeconds/$SampleIntervalSeconds))
$minimumSamples=[Math]::Max(1,[Math]::Ceiling($expectedSamples*$MinimumSampleRatio))
$sampleCoverage=if($expectedSamples){[Math]::Round($samples.Count/$expectedSamples,4)}else{0}
$models=@($samples|Where-Object reachable|ForEach-Object {$_.model_name}|Where-Object {$_}|Sort-Object -Unique)
$contexts=@($samples|Where-Object reachable|ForEach-Object {$_.runtime_context_tokens}|Where-Object {$_}|Sort-Object -Unique)
$kv=@($samples|Where-Object reachable|ForEach-Object {$_.observed_fields}|ForEach-Object {$_.GetEnumerator()}|Where-Object {$_.Key -match 'kv|cache_type_[kv]'}|ForEach-Object {$_.Key+'='+$_.Value}|Sort-Object -Unique)
$modelCheck=if(-not $ExpectedModelId){'NOT_REQUESTED'}elseif(@($models|Where-Object {$_ -like ('*'+$ExpectedModelId+'*')}).Count){'MATCH'}else{'MISMATCH'}
$ctxCheck=if($ExpectedContextTokens -eq 0){'NOT_REQUESTED'}elseif($contexts -contains $ExpectedContextTokens){'MATCH'}else{'MISMATCH'}
$result=if($reachable -eq 0){'FAIL_NO_REACHABLE_SAMPLES'}elseif($samples.Count -lt $minimumSamples){'FAIL_INSUFFICIENT_SAMPLE_COVERAGE'}elseif($reachable -lt $samples.Count){'PARTIAL_RUNTIME_UNREACHABLE_SAMPLES'}elseif($modelCheck -eq 'MISMATCH' -or $ctxCheck -eq 'MISMATCH'){'FAIL_RUNTIME_IDENTITY_MISMATCH'}else{'PASS'}
$report=[ordered]@{schema_version=2;test='crai_runtime_live_telemetry';result=$result;started_at_utc=$started.ToString('o');finished_at_utc=(Get-Date).ToUniversalTime().ToString('o');runtime_props_uri=($base+'/props');expected_model_id=$ExpectedModelId;observed_model_names=$models;model_identity_check=$modelCheck;expected_context_tokens=$ExpectedContextTokens;observed_context_tokens=$contexts;context_check=$ctxCheck;expected_samples=$expectedSamples;minimum_samples=$minimumSamples;minimum_sample_ratio=$MinimumSampleRatio;sample_coverage_ratio=$sampleCoverage;sample_coverage_check=if($samples.Count -ge $minimumSamples){'PASS'}else{'FAIL'};kv_metadata_status=if($kv.Count){'FIELDS_EXPOSED_REQUIRES_SEMANTIC_REVIEW'}else{'NOT_EXPOSED_BY_RUNTIME_PROPS'};observed_kv_related_fields=$kv;runtime_pid=$RuntimeProcessId;gpu_telemetry_provider=if($nvidia){'nvidia-smi'}else{'UNAVAILABLE'};reachable_samples=$reachable;total_samples=$samples.Count;errors=$errors.ToArray();samples=$samples.ToArray();limitations=@('Device VRAM includes unrelated processes; per-process memory depends on nvidia-smi compute accounting.','n_ctx is context capacity, not measured KV allocator usage.','Exposed KV fields require validation against the exact llama.cpp build and model architecture.','Sampling can miss short VRAM peaks.','Sample coverage is measured against duration/sample interval; slow endpoints can reduce achieved coverage.')}
$full=[IO.Path]::GetFullPath($OutputPath);$parent=Split-Path -Parent $full;if($parent){New-Item -ItemType Directory -Path $parent -Force|Out-Null}
$report|ConvertTo-Json -Depth 12|Set-Content -LiteralPath $full -Encoding UTF8
$report|ConvertTo-Json -Depth 12
if($result -ne 'PASS'){throw ('Runtime telemetry acceptance failed: '+$result+'. Report: '+$full)}
Write-Host ('Runtime telemetry: '+$result+'; KV: '+$report.kv_metadata_status+'; '+$full)
