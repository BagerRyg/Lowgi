$ErrorActionPreference = 'Stop'
$oldPath = $env:PATH
$oldCargo = $env:CARGO_HOME
$oldRustup = $env:RUSTUP_HOME
Push-Location -LiteralPath $PSScriptRoot
try {
    if (Test-Path -LiteralPath '.\target\tools\cargo\bin\cargo.exe') {
        $env:CARGO_HOME = Join-Path $PSScriptRoot 'target\tools\cargo'
        $env:RUSTUP_HOME = Join-Path $PSScriptRoot 'target\tools\rustup'
        $env:PATH = "$env:CARGO_HOME\bin;$oldPath"
    }
    cargo test --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'Tests failed' }
    # Keep local registry paths out of panic locations in the distributed EXE.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME '.cargo' }
    $remap = "--remap-path-prefix=$cargoHome=cargo" | ConvertTo-Json -Compress
    cargo build --release --locked --config "target.x86_64-pc-windows-msvc.rustflags=[$remap]"
    if ($LASTEXITCODE -ne 0) { throw 'Build failed' }
    Get-Item -LiteralPath '.\target\release\Lowgi.exe'
}
finally {
    Pop-Location
    $env:PATH = $oldPath
    $env:CARGO_HOME = $oldCargo
    $env:RUSTUP_HOME = $oldRustup
}
