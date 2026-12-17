<#
.SYNOPSIS
  Build the Freefall MSI for Windows x64: the client and the bundled brain.

.DESCRIPTION
  1. cargo build --locked --release of freefall-windows.
  2. cargo build --locked --release of the Rustfall brain (rustfall\), one
     native binary staged as brain\rustfall.exe. No Python is bundled.
  3. WiX Toolset 5 (pinned) builds out\Freefall-<version>-x64.msi.

  It builds a file. It does not sign, upload or publish anything.
  Not run on a real machine yet (see ..\README.md).

.EXAMPLE
  pwsh clients/windows/packaging/build-msi.ps1
#>
param(
  [string] $Version = "0.2.0",
  [string] $WixVersion = "5.0.2"
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

$Here = $PSScriptRoot
$Root = (Resolve-Path -LiteralPath (Join-Path $Here "..\..\..")).Path
$Out = Join-Path $Here "out"
$Stage = Join-Path $Out "stage"

if (Test-Path -LiteralPath $Stage) { Remove-Item -LiteralPath $Stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path (Join-Path $Stage "bin"), (Join-Path $Stage "brain") | Out-Null

Write-Host "1/3 client and brain (release)"
# No build-machine paths in the binaries: panic locations name the checkout
# and the cargo registry (which holds the user name); map both to neutral names.
$CargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $HOME ".cargo" }
$PreviousRustFlags = $env:RUSTFLAGS
try {
  $env:RUSTFLAGS = "--remap-path-prefix=$Root=freefall --remap-path-prefix=$CargoHome=cargo"
  cargo build --locked --release --manifest-path (Join-Path $Root "clients\Cargo.toml") -p freefall-windows --bin freefall-windows
  if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
  cargo build --locked --release --manifest-path (Join-Path $Root "rustfall\Cargo.toml") -p rustfall --bin rustfall
  if ($LASTEXITCODE -ne 0) { throw "cargo build of the brain failed" }
} finally {
  $env:RUSTFLAGS = $PreviousRustFlags
}
Copy-Item -LiteralPath (Join-Path $Root "clients\target\release\freefall-windows.exe") -Destination (Join-Path $Stage "bin")
Copy-Item -LiteralPath (Join-Path $Root "rustfall\target\release\rustfall.exe") -Destination (Join-Path $Stage "brain")

Write-Host "2/3 no build-machine paths"
Copy-Item -LiteralPath (Join-Path $Here "freefall-brain.cmd") -Destination $Stage
Copy-Item -LiteralPath (Join-Path $Root "LICENSE") -Destination (Join-Path $Stage "LICENSE.txt")

# Nothing in the package may name the checkout, the stage folder or the
# cargo home (the build user's profile): fail the build if any file does.
$Needles = @($Root, $Stage, $CargoHome) | ForEach-Object { $_; $_.Replace('\', '/') } | Select-Object -Unique
$Hits = @(Get-ChildItem -LiteralPath $Stage -Recurse -File | Select-String -SimpleMatch -Pattern $Needles -List)
if ($Hits) {
  $Hits | ForEach-Object { Write-Host "build path in: $($_.Path)" }
  throw "build-machine paths left in the package (see above)"
}

Write-Host "3/3 MSI (WiX $WixVersion)"
# Keep each pin in its own directory so changing -WixVersion or building
# another release cannot silently reuse the previous wix.exe.
$Tools = Join-Path $Out ("tools\wix-" + [Uri]::EscapeDataString($WixVersion))
if (-not (Test-Path -LiteralPath (Join-Path $Tools "wix.exe"))) {
  dotnet tool install --tool-path $Tools wix --version $WixVersion
  if ($LASTEXITCODE -ne 0) { throw "cannot install WiX $WixVersion" }
}
$Msi = Join-Path $Out "Freefall-$Version-x64.msi"
& (Join-Path $Tools "wix.exe") build (Join-Path $Here "Freefall.wxs") -arch x64 -d "Version=$Version" -d "StageDir=$Stage" -o $Msi
if ($LASTEXITCODE -ne 0) { throw "wix build failed" }

$Hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $Msi).Hash
Write-Host "built $Msi"
Write-Host "sha256 $Hash"
Write-Host "Not signed and not published. Install for a test with: msiexec /i `"$Msi`""
