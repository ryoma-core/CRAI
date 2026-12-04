[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][ValidateNotNullOrEmpty()][string]$ProjectId,
    [string]$ApiBaseUrl = 'http://127.0.0.1:8080',
    [ValidateRange(5,3600)][int]$IntervalSeconds = 15,
    [switch]$Once
)
$ErrorActionPreference = 'Stop'
$token = [Environment]::GetEnvironmentVariable('CRAI_CONTROL_TOKEN')
if ([string]::IsNullOrWhiteSpace($token) -or $token.Length -lt 32 -or $token.Length -gt 256) { throw 'CRAI_CONTROL_TOKEN must contain 32-256 characters.' }
function Get-CraiResourceSample {
    $processors = Get-CimInstance -ClassName Win32_Processor
    $cpuLoad = ($processors | Measure-Object -Property LoadPercentage -Average).Average
    $cpu = [Math]::Round([Math]::Max(0,[Math]::Min(100,[double]$cpuLoad)),2)
    $os = Get-CimInstance -ClassName Win32_OperatingSystem
    $totalMb = [double]$os.TotalVisibleMemorySize / 1024
    $freeMb = [double]$os.FreePhysicalMemory / 1024
    if ($totalMb -le 0) { throw 'Windows reported an invalid physical-memory total.' }
    $memory = [Math]::Round((($totalMb - $freeMb) / $totalMb) * 100,2)
    $gpu = $null
    $nvidia = Get-Command nvidia-smi.exe -ErrorAction SilentlyContinue
    if ($nvidia) {
        $lines = @(& $nvidia.Source '--query-gpu=memory.used,memory.total' '--format=csv,noheader,nounits' 2>$null)
        $gpuLoads = foreach ($line in $lines) {
            if ($line -match '^\s*(\d+)\s*,\s*(\d+)\s*$') {
                $used = [double]$Matches[1]; $total = [double]$Matches[2]
                if ($total -gt 0) { [Math]::Round(($used / $total) * 100,2) }
            }
        }
        if (@($gpuLoads).Count -gt 0) { $gpu = [double](($gpuLoads | Measure-Object -Maximum).Maximum) }
    }
    return [ordered]@{ cpu_percent=$cpu; memory_percent=$memory; free_memory_mb=[Math]::Floor($freeMb); gpu_memory_percent=$gpu; source='windows-local-collector' }
}
do {
    $sample = Get-CraiResourceSample
    $uri = '{0}/api/projects/{1}/resource-samples' -f $ApiBaseUrl.TrimEnd('/'),[Uri]::EscapeDataString($ProjectId)
    Invoke-RestMethod -Method Post -Uri $uri -Headers @{ 'x-crai-control-token'=$token } -ContentType 'application/json' -Body ($sample | ConvertTo-Json -Compress) | Out-Null
    Write-Host ("[{0}] CPU={1}% RAM={2}% Free={3}MB GPU={4} submitted" -f (Get-Date -Format o),$sample.cpu_percent,$sample.memory_percent,$sample.free_memory_mb,$sample.gpu_memory_percent)
    if (-not $Once) { Start-Sleep -Seconds $IntervalSeconds }
} while (-not $Once)
