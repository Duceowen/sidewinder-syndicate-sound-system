#requires -Version 5.1
$ErrorActionPreference = 'SilentlyContinue'

$installDir = Split-Path -Parent $MyInvocation.MyCommand.Path
Get-Process -Name 'sidewinder-syndicate-sound-system*' -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400

$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
Remove-ItemProperty -Path $runKey -Name 'Sidewinder' -ErrorAction SilentlyContinue
Remove-ItemProperty -Path $runKey -Name 'Keel' -ErrorAction SilentlyContinue
Remove-ItemProperty -Path $runKey -Name 'SidewinderCommandCenter' -ErrorAction SilentlyContinue

$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Sidewinder'
Remove-Item -LiteralPath $startMenu -Recurse -Force -ErrorAction SilentlyContinue
$desktop = [Environment]::GetFolderPath('Desktop')
Remove-Item -LiteralPath (Join-Path $desktop 'Sidewinder.lnk') -Force -ErrorAction SilentlyContinue
Remove-Item -LiteralPath (Join-Path $desktop 'Sidewinder Command Center.lnk') -Force -ErrorAction SilentlyContinue

Remove-Item -LiteralPath 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Sidewinder' -Recurse -Force -ErrorAction SilentlyContinue

Write-Host "Sidewinder is being removed from $installDir"
Write-Host 'Settings and logs were kept.'
Write-Host 'To remove settings too, delete %APPDATA%\Keel and %LOCALAPPDATA%\Keel.'
Write-Host 'VB-CABLE was left installed. It is a separate VB-Audio program.'
Write-Host 'The origin of VB-CABLE: www.vb-cable.com'
Write-Host 'VB-CABLE is a donationware, all participations are welcome.'

# The script is inside the folder it deletes, so the delete runs after this exits.
$delay = "ping 127.0.0.1 -n 3 >nul & rmdir /s /q `"$installDir`""
Start-Process -FilePath 'cmd.exe' -ArgumentList '/c', $delay -WindowStyle Hidden
