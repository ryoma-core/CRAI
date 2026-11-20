$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) { throw 'Rust stable toolchain is required. Install from https://rustup.rs/' }
$blenderPath = $env:BLENDER_EXE
if (-not $blenderPath -or -not (Test-Path -LiteralPath $blenderPath -PathType Leaf)) {
    $candidates = @(
        "$env:ProgramFiles\Blender Foundation\Blender 5.0\blender.exe",
        "$env:ProgramFiles\Blender Foundation\Blender 4.5\blender.exe",
        "$env:ProgramFiles\Blender Foundation\Blender 4.4\blender.exe",
        "$env:ProgramFiles\Blender Foundation\Blender 4.3\blender.exe",
        "$env:ProgramFiles\Blender Foundation\Blender 4.2\blender.exe"
    )
    $blenderPath = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
}
if (-not $blenderPath) {
    $blenderCommand = Get-Command blender.exe -ErrorAction SilentlyContinue
    if ($blenderCommand) { $blenderPath = $blenderCommand.Source }
}
if ($blenderPath) {
    $env:BLENDER_EXE = $blenderPath
    Write-Host "Blender: $env:BLENDER_EXE" -ForegroundColor Green
    & $env:BLENDER_EXE --version | Select-Object -First 1
} else {
    Write-Warning 'Blender was not found. Install Blender 4.2+ or set BLENDER_EXE. The agent can still be built, but asset jobs cannot run.'
}
cargo build --release --manifest-path (Join-Path $repo 'asset-agent\Cargo.toml')
$exe = Join-Path $repo 'asset-agent\target\release\crai-asset-agent.exe'
if (-not (Test-Path $exe)) { throw "Build did not produce $exe" }
Write-Host "Built: $exe" -ForegroundColor Green
Write-Host "Pair:  & '$exe' pair https://YOUR-CRAI-HOST"
Write-Host "Run:   & '$exe' run"
