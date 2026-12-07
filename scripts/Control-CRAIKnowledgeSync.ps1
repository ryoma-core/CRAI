[CmdletBinding()]
param(
    [ValidateSet('status','pause','resume')][string]$Action = 'status',
    [string]$BaseUrl = 'http://127.0.0.1:8080'
)
$ErrorActionPreference = 'Stop'
$base = $BaseUrl.TrimEnd('/')
switch ($Action) {
    'status' {
        Invoke-RestMethod -Method Get -Uri "$base/api/knowledge/sync/status" -TimeoutSec 15 |
            ConvertTo-Json -Depth 8
    }
    'pause' {
        $result = Invoke-RestMethod -Method Post -Uri "$base/api/knowledge/sync/pause" -TimeoutSec 15
        $result | ConvertTo-Json -Depth 8
        Write-Host 'Pause is cooperative. The backend stops at the next safe stage boundary; the current Embedding stage is allowed to finish.' -ForegroundColor Yellow
    }
    'resume' {
        Invoke-RestMethod -Method Post -Uri "$base/api/knowledge/sync/resume" -TimeoutSec 30 |
            ConvertTo-Json -Depth 8
    }
}
