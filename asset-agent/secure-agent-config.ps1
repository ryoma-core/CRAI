$ErrorActionPreference = 'Stop'
$config = Join-Path $env:LOCALAPPDATA 'CRAI\asset-agent.json'
if (-not (Test-Path $config)) { throw "Agent config not found: $config. Pair the agent first." }
$identity = [System.Security.Principal.WindowsIdentity]::GetCurrent().Name
icacls.exe $config /inheritance:r /grant:r "$($identity):(F)"
if ($LASTEXITCODE -ne 0) { throw 'Failed to restrict agent credential file ACL.' }
Write-Host "Restricted agent credential file to $identity" -ForegroundColor Green
