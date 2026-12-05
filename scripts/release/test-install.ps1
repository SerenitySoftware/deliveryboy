# Clean-machine install test for the Windows zip. Run on a real Windows host:
#   powershell -File scripts\release\test-install.ps1 -Version 0.4.2
# Downloads the published zip and SHA256SUMS, checks the checksum, installs into
# a throwaway folder, runs `deliver --version` and `deliver validate`, then
# uninstalls. Deployment steps need a POSIX sh on PATH; this test does not run any.
param([Parameter(Mandatory)][string]$Version)
$ErrorActionPreference = 'Stop'
$base = "https://github.com/SerenitySoftware/deliveryboy/releases/download/v$Version"
$archive = "deliveryboy-$Version-x86_64-pc-windows-gnu.zip"
$work = Join-Path ([IO.Path]::GetTempPath()) ("deliver-install-" + [guid]::NewGuid())
New-Item -ItemType Directory $work | Out-Null
try {
  Invoke-WebRequest "$base/SHA256SUMS" -OutFile "$work\SHA256SUMS"
  Invoke-WebRequest "$base/$archive" -OutFile "$work\$archive"
  $entry = Get-Content "$work\SHA256SUMS" | Where-Object { $_.EndsWith("  $archive") }
  $expected = ($entry -split '\s+')[0]
  if (!$expected -or (Get-FileHash "$work\$archive" -Algorithm SHA256).Hash -ne $expected) { throw 'Checksum mismatch' }
  $dest = Join-Path $work 'DeliveryBoy'
  Expand-Archive "$work\$archive" -DestinationPath $dest
  $out = & "$dest\deliver.exe" --version
  if ($out -ne "deliver $Version") { throw "--version printed '$out'" }
  $repo = Join-Path $work 'repo'; New-Item -ItemType Directory $repo | Out-Null
  @"
version: 1
app: install-smoke
defaults:
  target: here
targets:
  here:
    method: local
    dir: .
services:
  cli:
    deployer: commands
    config:
      steps:
        - command: "true"
"@ | Set-Content "$repo\.deliver.yml"
  Push-Location $repo
  & "$dest\deliver.exe" validate; if ($LASTEXITCODE -ne 0) { throw 'validate rejected a good config' }
  'bad: [' | Set-Content bad.yml
  & "$dest\deliver.exe" validate --config bad.yml 2>$null; if ($LASTEXITCODE -eq 0) { throw 'validate accepted a broken config' }
  Pop-Location
  Remove-Item $dest -Recurse -Force
  if (Test-Path "$dest\deliver.exe") { throw 'uninstall left deliver.exe' }
  Write-Host "all checks passed on Windows for $Version"
} finally { Set-Location $env:TEMP; Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue }
