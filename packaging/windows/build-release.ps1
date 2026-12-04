#requires -Version 5.1
param(
    [Parameter(Mandatory = $true)]
    [string]$Exe,
    [string]$CommandCenterExe = '',
    [string]$OutDir = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (-not $OutDir) { $OutDir = Join-Path $root 'dist' }

function Get-Version {
    $line = Get-Content (Join-Path $root 'Cargo.toml') | Where-Object { $_ -match '^version = ' } | Select-Object -First 1
    if ($line -match '"([^"]+)"') { return $Matches[1] }
    return '0.0.0'
}

$version = Get-Version
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$stage = Join-Path $env:TEMP "sidewinder-$version-release-stage"
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null
New-Item -ItemType Directory -Force -Path (Join-Path $stage 'models') | Out-Null

$copies = @(
    @{ From = $Exe; To = 'sidewinder-syndicate-sound-system.exe' },
    @{ From = (Join-Path $root 'assets\keel.ico'); To = 'keel.ico' },
    @{ From = (Join-Path $root 'assets\keel.png'); To = 'keel.png' },
    @{ From = (Join-Path $root 'assets\models\voxceleb_resnet34_LM.onnx'); To = 'models\voxceleb_resnet34_LM.onnx' },
    @{ From = (Join-Path $root 'LICENSE'); To = 'LICENSE' },
    @{ From = (Join-Path $root 'THIRD_PARTY.md'); To = 'THIRD_PARTY.md' },
    @{ From = (Join-Path $root 'STANDALONE.md'); To = 'STANDALONE.md' },
    @{ From = (Join-Path $PSScriptRoot 'TESTING.md'); To = 'TESTING.md' },
    @{ From = (Join-Path $PSScriptRoot 'install-sidewinder.ps1'); To = 'install-sidewinder.ps1' },
    @{ From = (Join-Path $PSScriptRoot 'install-vb-cable.ps1'); To = 'install-vb-cable.ps1' },
    @{ From = (Join-Path $PSScriptRoot 'uninstall-sidewinder.ps1'); To = 'uninstall-sidewinder.ps1' },
    @{ From = (Join-Path $PSScriptRoot 'Install Sidewinder.cmd'); To = 'Install Sidewinder.cmd' },
    @{ From = (Join-Path $root 'COMMAND-CENTER.md'); To = 'COMMAND-CENTER.md' },
    @{ From = (Join-Path $PSScriptRoot 'Start Command Center.cmd'); To = 'Start Command Center.cmd' }
)
if ($CommandCenterExe -and (Test-Path -LiteralPath $CommandCenterExe)) {
    $copies += @{ From = $CommandCenterExe; To = 'sidewinder-command-center.exe' }
}

$runtime = Join-Path $PSScriptRoot 'runtime'
Get-ChildItem -LiteralPath $runtime -File -ErrorAction SilentlyContinue | ForEach-Object {
    $copies += @{ From = $_.FullName; To = $_.Name }
}

foreach ($copy in $copies) {
    if (-not (Test-Path -LiteralPath $copy.From)) { throw "Missing release file: $($copy.From)" }
    $dest = Join-Path $stage $copy.To
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $dest) | Out-Null
    Copy-Item -LiteralPath $copy.From -Destination $dest -Force
}

$readme = @'
Sidewinder Syndicate Sound System
=================================

Install: run "Install Sidewinder.cmd" and follow the wizard.
Portable: run sidewinder-syndicate-sound-system.exe directly.

No Pinokio installation is required. Sidewinder itself is per-user.
If the standard VB-CABLE is not already installed, the installer fetches the
unmodified package from VB-Audio and runs VB-Audio's own setup. That step
needs administrator approval, and Windows must be restarted before Discord
can select CABLE Output. An existing VB-CABLE is not reinstalled.

The origin of VB-CABLE: www.vb-cable.com
VB-CABLE is a donationware, all participations are welcome.

Settings and logs stay in the user profile.

Uninstall: use the Uninstall Sidewinder shortcut or run uninstall-sidewinder.ps1.
'@
Set-Content -LiteralPath (Join-Path $stage 'README-INSTALL.txt') -Value $readme -Encoding UTF8

$portable = Join-Path $OutDir "sidewinder-syndicate-sound-system-$version-windows-x86_64.zip"
$installer = Join-Path $OutDir "Sidewinder-Setup-$version.zip"
if (Test-Path $portable) { Remove-Item $portable -Force }
if (Test-Path $installer) { Remove-Item $installer -Force }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $portable -CompressionLevel Optimal
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $installer -CompressionLevel Optimal

$hashLines = foreach ($file in @($portable, $installer)) {
    $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash  $(Split-Path -Leaf $file)"
}
Set-Content -LiteralPath (Join-Path $OutDir 'SHA256SUMS.txt') -Value $hashLines -Encoding UTF8

Write-Host "Portable: $portable"
Write-Host "Installer: $installer"
Write-Host "Hashes: $(Join-Path $OutDir 'SHA256SUMS.txt')"
