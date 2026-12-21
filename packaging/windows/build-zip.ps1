# Builds dist/steamshelve-<version>-windows-x86_64.zip with steamshelve.exe,
# steamshelve-cli.exe and the licenses from a release build.
# Usage: pwsh packaging/windows/build-zip.ps1 <version>
# Builds the app with STEAMSHELVE_VERSION set to <version>.
# Uses $env:CARGO_TARGET_DIR when set, else target/ in the repository.
param([Parameter(Mandatory = $true)][string]$Version)
$ErrorActionPreference = 'Stop'

$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$out = Join-Path $root 'dist'

$env:STEAMSHELVE_VERSION = $Version
cargo build --release --locked --workspace --manifest-path (Join-Path $root 'Cargo.toml')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

New-Item -ItemType Directory -Force $out | Out-Null
$zip = Join-Path $out "steamshelve-$Version-windows-x86_64.zip"
Compress-Archive -Force -DestinationPath $zip -Path `
    (Join-Path $targetDir 'release\steamshelve.exe'), `
    (Join-Path $targetDir 'release\steamshelve-cli.exe'), `
    (Join-Path $root 'LICENSE'), `
    (Join-Path $root 'THIRD-PARTY-LICENSES.txt')
Write-Output $zip
