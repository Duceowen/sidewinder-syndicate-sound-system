#requires -Version 5.1
Add-Type -AssemblyName System.Windows.Forms

$ErrorActionPreference = 'Stop'
$source = Split-Path -Parent $MyInvocation.MyCommand.Path
$defaultDir = Join-Path $env:LOCALAPPDATA 'Programs\Sidewinder'
. (Join-Path $source 'install-vb-cable.ps1')

$form = New-Object System.Windows.Forms.Form
$form.Text = 'Install Sidewinder Syndicate Sound System'
$form.Size = New-Object System.Drawing.Size(560, 520)
$form.StartPosition = 'CenterScreen'
$form.FormBorderStyle = 'FixedDialog'
$form.MaximizeBox = $false

$label = New-Object System.Windows.Forms.Label
$label.Text = 'Install folder'
$label.Location = New-Object System.Drawing.Point(20, 22)
$label.AutoSize = $true
$form.Controls.Add($label)

$dirBox = New-Object System.Windows.Forms.TextBox
$dirBox.Text = $defaultDir
$dirBox.Location = New-Object System.Drawing.Point(20, 44)
$dirBox.Size = New-Object System.Drawing.Size(430, 25)
$form.Controls.Add($dirBox)

$browse = New-Object System.Windows.Forms.Button
$browse.Text = 'Browse'
$browse.Location = New-Object System.Drawing.Point(460, 42)
$browse.Size = New-Object System.Drawing.Size(70, 27)
$form.Controls.Add($browse)

$desktop = New-Object System.Windows.Forms.CheckBox
$desktop.Text = 'Create desktop shortcut'
$desktop.Checked = $false
$desktop.Location = New-Object System.Drawing.Point(20, 90)
$desktop.AutoSize = $true
$form.Controls.Add($desktop)

$startup = New-Object System.Windows.Forms.CheckBox
$startup.Text = 'Start Sidewinder with Windows'
$startup.Checked = $false
$startup.Location = New-Object System.Drawing.Point(20, 120)
$startup.AutoSize = $true
$form.Controls.Add($startup)

$launch = New-Object System.Windows.Forms.CheckBox
$launch.Text = 'Launch after install'
$launch.Checked = $true
$launch.Location = New-Object System.Drawing.Point(20, 150)
$launch.AutoSize = $true
$form.Controls.Add($launch)

$ccStartup = New-Object System.Windows.Forms.CheckBox
$ccStartup.Text = 'Start Command Center with Windows'
$ccStartup.Checked = $false
$ccStartup.Location = New-Object System.Drawing.Point(20, 180)
$ccStartup.AutoSize = $true
$form.Controls.Add($ccStartup)

$credit = New-Object System.Windows.Forms.Label
$credit.Text = "The virtual microphone is VB-CABLE by VB-Audio. If it is not already installed, Windows will ask for administrator approval and a restart before Discord can use it. An existing VB-CABLE is left as it is.`r`n`r`nThe origin of VB-CABLE: www.vb-cable.com`r`nVB-CABLE is a donationware, all participations are welcome."
$credit.Location = New-Object System.Drawing.Point(20, 210)
$credit.Size = New-Object System.Drawing.Size(510, 90)
$form.Controls.Add($credit)

$status = New-Object System.Windows.Forms.Label
$status.Text = ''
$status.Location = New-Object System.Drawing.Point(20, 390)
$status.Size = New-Object System.Drawing.Size(510, 80)
$form.Controls.Add($status)

$install = New-Object System.Windows.Forms.Button
$install.Text = 'Install'
$install.Location = New-Object System.Drawing.Point(20, 310)
$install.Size = New-Object System.Drawing.Size(120, 32)
$form.Controls.Add($install)

$cancel = New-Object System.Windows.Forms.Button
$cancel.Text = 'Cancel'
$cancel.Location = New-Object System.Drawing.Point(155, 310)
$cancel.Size = New-Object System.Drawing.Size(120, 32)
$form.Controls.Add($cancel)

$folderDialog = New-Object System.Windows.Forms.FolderBrowserDialog
$browse.Add_Click({
    $folderDialog.SelectedPath = $dirBox.Text
    if ($folderDialog.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
        $dirBox.Text = $folderDialog.SelectedPath
    }
})
$cancel.Add_Click({ $form.Close() })

function Get-SidewinderExe {
    param([string]$Root)
    $preferred = Join-Path $Root 'sidewinder-syndicate-sound-system.exe'
    if (Test-Path -LiteralPath $preferred) { return $preferred }
    Get-ChildItem -LiteralPath $Root -Filter 'sidewinder-syndicate-sound-system*.exe' -File |
        Sort-Object Name | Select-Object -First 1 -ExpandProperty FullName
}

function New-Shortcut {
    param([string]$Path, [string]$Target, [string]$Arguments, [string]$Icon)
    $shell = New-Object -ComObject WScript.Shell
    $shortcut = $shell.CreateShortcut($Path)
    $shortcut.TargetPath = $Target
    $shortcut.Arguments = $Arguments
    if ($Icon -and (Test-Path -LiteralPath $Icon)) { $shortcut.IconLocation = $Icon }
    $shortcut.Save()
}

$install.Add_Click({
    try {
        $targetDir = $dirBox.Text.Trim()
        if (-not $targetDir) { throw 'Choose an install folder.' }
        $exe = Get-SidewinderExe -Root $source
        if (-not $exe) { throw 'Sidewinder executable was not found in this installer folder.' }

        $status.Text = 'Installing…'
        $form.Refresh()
        New-Item -ItemType Directory -Force -Path $targetDir | Out-Null

        Get-ChildItem -LiteralPath $source -Force | Where-Object {
            $_.Name -notmatch '^install-sidewinder\.ps1$|^Install Sidewinder\.cmd$|^Sidewinder-Setup.*\.zip$'
        } | Copy-Item -Destination $targetDir -Recurse -Force

        $installedExe = Join-Path $targetDir 'sidewinder-syndicate-sound-system.exe'
        if (-not (Test-Path -LiteralPath $installedExe)) {
            Copy-Item -LiteralPath $exe -Destination $installedExe -Force
        }

        $startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Sidewinder'
        New-Item -ItemType Directory -Force -Path $startMenu | Out-Null
        $icon = Join-Path $targetDir 'keel.ico'
        New-Shortcut -Path (Join-Path $startMenu 'Sidewinder Syndicate Sound System.lnk') -Target $installedExe -Arguments '' -Icon $icon
        New-Shortcut -Path (Join-Path $startMenu 'Uninstall Sidewinder.lnk') -Target 'powershell.exe' -Arguments "-NoProfile -ExecutionPolicy Bypass -File `"$targetDir\uninstall-sidewinder.ps1`"" -Icon ''
        $commandCenter = Join-Path $targetDir 'sidewinder-command-center.exe'
        if (Test-Path -LiteralPath $commandCenter) {
            New-Shortcut -Path (Join-Path $startMenu 'Sidewinder Command Center.lnk') -Target $commandCenter -Arguments '' -Icon $icon
        }

        if ($desktop.Checked) {
            New-Shortcut -Path (Join-Path ([Environment]::GetFolderPath('Desktop')) 'Sidewinder.lnk') -Target $installedExe -Arguments '' -Icon $icon
            if (Test-Path -LiteralPath $commandCenter) {
                New-Shortcut -Path (Join-Path ([Environment]::GetFolderPath('Desktop')) 'Sidewinder Command Center.lnk') -Target $commandCenter -Arguments '' -Icon $icon
            }
        }

        $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
        if ($startup.Checked) {
            New-ItemProperty -Path $runKey -Name 'Sidewinder' -Value "`"$installedExe`"" -PropertyType String -Force | Out-Null
        } else {
            Remove-ItemProperty -Path $runKey -Name 'Sidewinder' -ErrorAction SilentlyContinue
        }
        if ($ccStartup.Checked -and (Test-Path -LiteralPath $commandCenter)) {
            New-ItemProperty -Path $runKey -Name 'SidewinderCommandCenter' -Value "`"$commandCenter`"" -PropertyType String -Force | Out-Null
        } else {
            Remove-ItemProperty -Path $runKey -Name 'SidewinderCommandCenter' -ErrorAction SilentlyContinue
        }

        $status.Text = 'Checking VB-CABLE…'
        $form.Refresh()
        $cable = Install-StandardVbCable
        $uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Sidewinder'
        New-Item -Path $uninstallKey -Force | Out-Null
        $uninstallCmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$targetDir\uninstall-sidewinder.ps1`""
        New-ItemProperty -Path $uninstallKey -Name 'DisplayName' -Value 'Sidewinder Syndicate Sound System' -PropertyType String -Force | Out-Null
        New-ItemProperty -Path $uninstallKey -Name 'InstallLocation' -Value $targetDir -PropertyType String -Force | Out-Null
        New-ItemProperty -Path $uninstallKey -Name 'DisplayIcon' -Value $installedExe -PropertyType String -Force | Out-Null
        New-ItemProperty -Path $uninstallKey -Name 'UninstallString' -Value $uninstallCmd -PropertyType String -Force | Out-Null
        New-ItemProperty -Path $uninstallKey -Name 'NoModify' -Value 1 -PropertyType DWord -Force | Out-Null
        New-ItemProperty -Path $uninstallKey -Name 'NoRepair' -Value 1 -PropertyType DWord -Force | Out-Null

        if ($launch.Checked) { Start-Process -FilePath $installedExe }
        $status.Text = "Installed to $targetDir`r`n$cable"
        $install.Enabled = $false
    } catch {
        $status.Text = $_.Exception.Message
    }
})

[void]$form.ShowDialog()
