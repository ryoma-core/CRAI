[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$ProjectId,
    [string]$ApiBaseUrl = 'http://127.0.0.1:8080'
)
$ErrorActionPreference = 'Stop'
$ack = 'I_UNDERSTAND_SYNTHETIC_RESOURCE_PRESSURE_WILL_CHANGE_ADMISSION_LIMITS'
if ($env:CRAI_RESOURCE_FAULT_TEST_ACK -ne $ack) {
    throw "Refusing to run. Set CRAI_RESOURCE_FAULT_TEST_ACK=$ack"
}
$token = [Environment]::GetEnvironmentVariable('CRAI_CONTROL_TOKEN')
if ([string]::IsNullOrWhiteSpace($token) -or $token.Length -lt 32 -or $token.Length -gt 256) {
    throw 'CRAI_CONTROL_TOKEN must contain 32-256 characters.'
}
$headers = @{ 'x-crai-control-token'=$token }
$base = $ApiBaseUrl.TrimEnd('/')
$sampleUri = "$base/api/projects/$([Uri]::EscapeDataString($ProjectId))/resource-samples"
$statusUri = "$base/api/projects/$([Uri]::EscapeDataString($ProjectId))/resource-status"
$runtimeUri = "$base/api/runtime/profile"

function Get-ResourceStatus {
    Invoke-RestMethod -Method Get -Uri $statusUri -Headers $headers -TimeoutSec 10
}
function Get-RuntimeAdmission {
    $runtime = Invoke-RestMethod -Method Get -Uri $runtimeUri -Headers $headers -TimeoutSec 10
    return $runtime.request_admission
}
function New-SyntheticSample {
    param(
        [double]$Cpu = 5,
        [double]$Memory = 10,
        [double]$Vram = 10,
        [double]$Gpu = 10,
        [int]$GpuUsed = 1200,
        [int]$GpuTotal = 12000,
        [int]$LlmInFlight = 0
    )
    return [ordered]@{
        cpu_percent=$Cpu
        memory_percent=$Memory
        free_memory_mb=16384
        gpu_memory_percent=$Vram
        gpu_utilization_percent=$Gpu
        gpu_memory_used_mb=$GpuUsed
        gpu_memory_total_mb=$GpuTotal
        disk_read_mb_s=0.0
        disk_write_mb_s=0.0
        disk_queue_length=0.0
        disk_latency_ms=0.0
        network_rx_mb_s=0.0
        network_tx_mb_s=0.0
        network_utilization_percent=0.0
        process_cpu_percent=0.0
        process_memory_mb=128
        llm_in_flight=$LlmInFlight
        llm_queue_depth=0
        llm_request_latency_ms=0.0
        llm_queue_wait_ms=0.0
        llm_lease_duration_ms=0.0
        llm_tokens_per_second=0.0
        source='resource-orchestration-synthetic-acceptance'
    }
}
function Send-Sample {
    param([System.Collections.IDictionary]$Sample)
    Invoke-RestMethod -Method Post -Uri $sampleUri -Headers $headers -ContentType 'application/json' -Body ($Sample | ConvertTo-Json -Depth 8 -Compress) -TimeoutSec 15
}
function Assert-Equal {
    param($Actual,$Expected,[string]$Message)
    if ($Actual -ne $Expected) { throw "$Message. Expected=$Expected Actual=$Actual" }
}

$baseline = Get-ResourceStatus
if ($baseline.host_pressure_severity -ne 'normal') {
    throw "Host already has active pressure ($($baseline.host_pressure_severity)); refusing to overwrite another project's state."
}
$admission = Get-RuntimeAdmission
$maxInFlight = [int]$admission.max_in_flight
$warningExpected = [Math]::Max(1,[int][Math]::Ceiling($maxInFlight/2))
$report = [ordered]@{
    schema_version='crai-resource-orchestration-smoke-v1'
    project_id=$ProjectId
    configured_llm_max_in_flight=$maxInFlight
    warning_expected_llm_limit=$warningExpected
    critical_expected_llm_limit=1
    steps=@()
}
try {
    $warning = Send-Sample (New-SyntheticSample -Vram 92 -Gpu 20 -GpuUsed 11040)
    $warningStatus = Get-ResourceStatus
    Assert-Equal $warning.diagnosis.status 'warning' 'VRAM warning diagnosis failed'
    Assert-Equal $warningStatus.host_pressure_severity 'warning' 'Host warning state was not aggregated'
    Assert-Equal $warningStatus.host_effective_llm_admission_limit $warningExpected 'Warning LLM admission limit mismatch'
    $report.steps += [pscustomobject]@{
        step='warning'
        diagnosis=$warning.diagnosis
        dag_parallelism=$warningStatus.recommended_parallelism
        llm_admission_limit=$warningStatus.host_effective_llm_admission_limit
        applied_actions=$warningStatus.orchestration.applied_actions
    }

    $critical = Send-Sample (New-SyntheticSample -Vram 98 -Gpu 99 -GpuUsed 11760 -LlmInFlight 1)
    $criticalStatus = Get-ResourceStatus
    Assert-Equal $critical.diagnosis.status 'critical' 'VRAM critical diagnosis failed'
    Assert-Equal $criticalStatus.host_pressure_severity 'critical' 'Host critical state was not aggregated'
    Assert-Equal $criticalStatus.host_effective_llm_admission_limit 1 'Critical LLM admission limit mismatch'
    Assert-Equal $criticalStatus.recommended_parallelism 1 'Critical DAG dispatch limit mismatch'
    $report.steps += [pscustomobject]@{
        step='critical'
        diagnosis=$critical.diagnosis
        dag_parallelism=$criticalStatus.recommended_parallelism
        llm_admission_limit=$criticalStatus.host_effective_llm_admission_limit
        applied_actions=$criticalStatus.orchestration.applied_actions
    }
}
finally {
    # Restore a complete, synthetic normal sample so this smoke test does not
    # leave its own resource-pressure state active.
    try {
        $normal = Send-Sample (New-SyntheticSample)
        $report.normal_restore_recorded = [bool]$normal.recorded
    } catch {
        Write-Error "CRITICAL: failed to submit normal restoration sample: $_"
        throw
    }
}

$finalStatus = Get-ResourceStatus
$report.final_host_pressure_severity = $finalStatus.host_pressure_severity
$report.final_llm_admission_limit = $finalStatus.host_effective_llm_admission_limit
$report.final_dag_parallelism = $finalStatus.recommended_parallelism
if ($finalStatus.host_pressure_severity -eq 'normal') {
    Assert-Equal $finalStatus.host_effective_llm_admission_limit $maxInFlight 'Normal-state LLM admission limit was not restored'
    $report.result = 'PASS'
} else {
    $report.result = 'RESTORED_PROJECT_SAMPLE_BUT_OTHER_HOST_PRESSURE_REMAINS'
}
$report | ConvertTo-Json -Depth 12
