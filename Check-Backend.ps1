[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$manifest = Join-Path $root 'backend\Cargo.toml'
$lock = Join-Path $root 'backend\Cargo.lock'
$before = if (Test-Path -LiteralPath $lock) { (Get-FileHash -LiteralPath $lock -Algorithm SHA256).Hash } else { $null }
$steps = @(
    @{ Name = 'Backend format'; Args = @('fmt','--manifest-path',$manifest,'--','--check') },
    @{ Name = 'Backend dependency check'; Args = @('check','--manifest-path',$manifest) },
    @{ Name = 'Backend locked tests'; Args = @('test','--manifest-path',$manifest,'--locked') }
)
foreach ($step in $steps) {
    Write-Host ("========== {0} ==========" -f $step.Name) -ForegroundColor Cyan
    $arguments = @($step.Args)
    & cargo @arguments
    if ($LASTEXITCODE -ne 0) { throw ("{0} failed with exit code {1}" -f $step.Name,$LASTEXITCODE) }
}
$after = if (Test-Path -LiteralPath $lock) { (Get-FileHash -LiteralPath $lock -Algorithm SHA256).Hash } else { $null }
if ($before -ne $after) {
    Write-Warning 'backend/Cargo.lock changed during dependency resolution. Review it before committing.'
    git -C $root diff -- backend/Cargo.lock
} else { Write-Host '[LOCKFILE] backend/Cargo.lock unchanged.' -ForegroundColor Green }
Write-Host '[PASS] Backend format, check, and tests completed.' -ForegroundColor Green
