# Builds dist/steamshelve-<version>-windows-x86_64-setup.exe with Inno Setup 6 from a
# release build. Run build-zip.ps1 first; it builds the release binaries.
# Usage: pwsh packaging/windows/build-installer.ps1 <version>
# Uses $env:CARGO_TARGET_DIR when set, else target/ in the repository.
param([Parameter(Mandatory = $true)][string]$Version)
$ErrorActionPreference = 'Stop'

$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$out = Join-Path $root 'dist'

$iscc = Get-Command iscc -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
if (-not $iscc) { $iscc = Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe' }
if (-not (Test-Path $iscc)) {
    choco install innosetup --no-progress -y
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

New-Item -ItemType Directory -Force $out | Out-Null
$numeric = $Version -replace '-.*$', ''
& $iscc "/DVersion=$Version" "/DNumericVersion=$numeric" "/DBinDir=$(Join-Path $targetDir 'release')" "/DOutDir=$out" `
    (Join-Path $PSScriptRoot 'steamshelve.iss')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
