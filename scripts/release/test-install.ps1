# Run on Windows: task install:test:windows NEW=0.4.2 OLD=0.4.0
# DistDir and OldDistDir may point to local release archives instead of downloads.
param(
  [Parameter(Mandatory)][ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+([.+-][0-9A-Za-z.-]+)?$')][string]$Version,
  [ValidatePattern('^[0-9]+\.[0-9]+\.[0-9]+([.+-][0-9A-Za-z.-]+)?$')][string]$OldVersion = '0.4.0',
  [string]$DistDir,
  [string]$OldDistDir
)
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Run this test on a native Windows host.' }
if ($Version -eq $OldVersion) { throw 'Choose different old and new versions to test an upgrade.' }
if ($OldDistDir -and !$DistDir) { throw 'OldDistDir requires DistDir.' }
$work = Join-Path ([IO.Path]::GetTempPath()) ('deliver-install-' + [guid]::NewGuid())
$originalLocation = Get-Location
$savedEnv = @{}
foreach ($name in 'PATH', 'HOME', 'USERPROFILE', 'LOCALAPPDATA', 'APPDATA') {
  $savedEnv[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}
New-Item -ItemType Directory $work | Out-Null
$script:passed = 0
function Passed([string]$message) { $script:passed++; Write-Host "ok - $message" }
function Get-Distribution([string]$ReleaseVersion, [string]$Directory) {
  if ($Directory) { return (Resolve-Path $Directory).Path }
  $directory = Join-Path $work "download-$ReleaseVersion"
  New-Item -ItemType Directory $directory | Out-Null
  $base = "https://github.com/SerenitySoftware/deliveryboy/releases/download/v$ReleaseVersion"
  foreach ($file in 'SHA256SUMS', "deliveryboy-$ReleaseVersion-x86_64-pc-windows-gnu.zip") {
    Invoke-WebRequest -UseBasicParsing "$base/$file" -OutFile (Join-Path $directory $file)
  }
  return $directory
}
function Assert-Checksum([string]$Archive, [string]$Sums, [string]$Asset) {
  $entries = @(Get-Content $Sums | Where-Object { $_ -match ('^[0-9a-fA-F]{64}  ' + [regex]::Escape($Asset) + '$') })
  if ($entries.Count -ne 1) { throw "Missing or duplicate checksum for $Asset" }
  $expected = ($entries[0] -split '\s+')[0]
  if ((Get-FileHash $Archive -Algorithm SHA256).Hash -ne $expected) { throw "Checksum mismatch for $Asset" }
}
function Install-Version([string]$ReleaseVersion, [string]$Directory) {
  $asset = "deliveryboy-$ReleaseVersion-x86_64-pc-windows-gnu.zip"
  Assert-Checksum (Join-Path $Directory $asset) (Join-Path $Directory 'SHA256SUMS') $asset
  # Both versions overwrite the same installed file, as a zip upgrade does.
  Expand-Archive (Join-Path $Directory $asset) -DestinationPath $dest -Force
  if (!(Test-Path (Join-Path $dest 'deliver.exe'))) { throw 'Archive contains no deliver.exe' }
}
function Invoke-Deliver([string[]]$Arguments, [bool]$Success = $true) {
  $stdout = Join-Path $work 'stdout.txt'
  $stderr = Join-Path $work 'stderr.txt'
  # Start-Process handles expected native failures the same way in PowerShell 5 and 7.
  $process = Start-Process -FilePath (Join-Path $dest 'deliver.exe') -ArgumentList $Arguments -NoNewWindow -Wait -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
  $output = ([string](Get-Content $stdout -Raw) + [string](Get-Content $stderr -Raw)).Trim()
  if (($process.ExitCode -eq 0) -ne $Success) { throw "deliver $Arguments exited $($process.ExitCode): $output" }
  return $output
}
try {
  $newDist = Get-Distribution $Version $DistDir
  $oldDist = Get-Distribution $OldVersion $OldDistDir
  $homeDir = Join-Path $work 'home'
  $dest = Join-Path $homeDir 'DeliveryBoy'
  New-Item -ItemType Directory $homeDir | Out-Null
  $env:HOME = $homeDir
  $env:USERPROFILE = $homeDir
  $env:LOCALAPPDATA = Join-Path $homeDir 'Local'
  $env:APPDATA = Join-Path $homeDir 'Roaming'
  $env:PATH = "$dest;$env:SystemRoot\System32;$env:SystemRoot"
  if (Get-Command sh.exe -ErrorAction SilentlyContinue) { throw 'sh.exe must not be available during this test' }
  Passed 'isolated user folders and PATH without sh.exe'

  $asset = "deliveryboy-$Version-x86_64-pc-windows-gnu.zip"
  $tampered = Join-Path $work 'tampered.zip'
  Copy-Item (Join-Path $newDist $asset) $tampered
  $stream = [IO.File]::OpenWrite($tampered)
  try { $stream.Seek(0, [IO.SeekOrigin]::End) | Out-Null; $stream.WriteByte(120) } finally { $stream.Dispose() }
  $rejected = $false
  try { Assert-Checksum $tampered (Join-Path $newDist 'SHA256SUMS') $asset }
  catch { if ($_.Exception.Message -notlike 'Checksum mismatch*') { throw }; $rejected = $true }
  if (!$rejected) { throw 'Tampered archive passed its checksum' }
  Passed 'tampered archive is refused'

  Install-Version $OldVersion $oldDist
  $output = Invoke-Deliver @('--version')
  if ($output -ne "deliver $OldVersion") { throw "Old --version printed '$output'" }
  Passed "old version $OldVersion installs and reports its version"
  Install-Version $Version $newDist
  $output = Invoke-Deliver @('--version')
  if ($output -ne "deliver $Version") { throw "New --version printed '$output'" }
  if ((Get-Command deliver.exe).Source -ne (Join-Path $dest 'deliver.exe')) { throw 'PATH resolves another deliver.exe' }
  Passed "upgrade $OldVersion -> $Version reports the new version from the same install folder"

  $repo = Join-Path $work 'repo'
  New-Item -ItemType Directory $repo | Out-Null
  @'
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
'@ | Set-Content (Join-Path $repo '.deliver.yml') -Encoding ascii
  Set-Location $repo
  if ((Invoke-Deliver @('validate')) -notmatch 'OK.*install-smoke') { throw 'validate did not print OK' }
  Passed 'validate accepts a good config'
  if ((Invoke-Deliver @('plan')) -notmatch 'Plan \(nothing is executed\)') { throw 'plan did not print its plan' }
  Passed 'plan prints the plan without executing a shell command'
  'bad: [' | Set-Content bad.yml -Encoding ascii
  if ((Invoke-Deliver @('validate', '--config', 'bad.yml') $false) -notmatch 'error:') { throw 'Broken config produced no error message' }
  Passed 'validate rejects a broken config with an error'
  $empty = Join-Path $work 'empty'
  New-Item -ItemType Directory $empty | Out-Null
  Set-Location $empty
  if ((Invoke-Deliver @('validate') $false) -notmatch 'error:') { throw 'Missing config produced no error message' }
  Passed 'validate rejects a missing config with an error'

  Remove-Item $dest -Recurse -Force
  if (Get-Command deliver.exe -ErrorAction SilentlyContinue) { throw 'Uninstall left deliver.exe on PATH' }
  if (@(Get-ChildItem $homeDir -Force).Count) { throw 'Uninstall left files in isolated user folders' }
  Passed 'uninstall removes the binary, PATH lookup and all files in isolated user folders'
  Write-Host "all $script:passed checks passed on native Windows for $OldVersion -> $Version"
} finally {
  Set-Location $originalLocation
  foreach ($name in $savedEnv.Keys) { [Environment]::SetEnvironmentVariable($name, $savedEnv[$name], 'Process') }
  Remove-Item $work -Recurse -Force
}
