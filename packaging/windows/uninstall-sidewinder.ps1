#requires -Version 5.1
$ErrorActionPreference = 'SilentlyContinue'

$installDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$exe = Join-Path $installDir 'sidewinder-syndicate-sound-system.exe'
Get-Process -Name 'sidewinder-syndicate-sound-system*' -ErrorAction SilentlyContinue | Stop-Process -Force

$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
Remove-ItemProperty -Path $runKey -Name 'Sidewinder' -ErrorAction SilentlyContinue
Remove-ItemProperty -Path $runKey -Name 'Keel' -ErrorAction SilentlyContinue
Remove-ItemProperty -Path $runKey -Name 'SidewinderCommandCenter' -ErrorAction SilentlyContinue

$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Sidewinder'
Remove-Item -LiteralPath $startMenu -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath (Join-Path ([Environment]::GetFolderPath('Desktop')) 'Sidewinder.lnk') -Force -ErrorAction SilentlyContinue

Write-Host "Sidewinder removed from $installDir"
Write-Host 'Settings and logs were kept.'
Write-Host 'To remove settings too, delete %APPDATA%\Keel and %LOCALAPPDATA%\Keel.'
Write-Host 'VB-CABLE was left installed. It is a separate VB-Audio program.'
Write-Host 'The origin of VB-CABLE: www.vb-cable.com'
Write-Host 'VB-CABLE is a donationware, all participations are welcome.'
