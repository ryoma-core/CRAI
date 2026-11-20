$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) { throw 'Rust stable toolchain is required. Install from https://rustup.rs/' }
$blender = Get-Command blender -ErrorAction SilentlyContinue
if (-not $blender) { Write-Warning 'Blender was not found on PATH. Set BLENDER_EXE before running the agent.' }
cargo build --release --manifest-path (Join-Path $repo 'asset-agent\Cargo.toml')
$exe = Join-Path $repo 'asset-agent\target\release\crai-asset-agent.exe'
if (-not (Test-Path $exe)) { throw "Build did not produce $exe" }
Write-Host "Built: $exe" -ForegroundColor Green
Write-Host "Pair:  & '$exe' pair https://YOUR-CRAI-HOST"
Write-Host "Run:   & '$exe' run"
