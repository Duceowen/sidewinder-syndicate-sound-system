#requires -Version 5.1
# Fetches the unmodified standard VB-CABLE package from VB-Audio and runs its
# own setup when that cable is not already installed. The package is not part
# of the Sidewinder source tree. VB-CABLE A+B and C+D are never downloaded.

$script:VbCablePage = 'https://vb-audio.com/Cable/'
$script:VbCableUrl = 'https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip'
$script:VbCableZipName = 'VBCABLE_Driver_Pack46.zip'
# SHA-256 of the official Pack 46 zip recorded when this installer was written.
# A newer file from the same host is still accepted when its setup program is
# signed by VB-Audio and the archive is still the standard cable, not A+B or C+D.
$script:VbCableSha256 = 'bc44e8974191a5a2427d6c979e2dab08dbb09925f3f435dfa2f0ba3e45b6eb90'

function global:Get-StandardVbCableState {
    $installed = $false
    foreach ($path in @(
            'HKLM:\SOFTWARE\VB-Audio\Cable',
            'HKLM:\SOFTWARE\WOW6432Node\VB-Audio\Cable'
        )) {
        if (Test-Path -LiteralPath $path) { $installed = $true }
    }
    $services = 'HKLM:\SYSTEM\CurrentControlSet\Services'
    if (Test-Path -LiteralPath $services) {
        foreach ($entry in (Get-ChildItem -LiteralPath $services -ErrorAction SilentlyContinue)) {
            $name = $entry.PSChildName
            if ($name -match '(?i)^vbaudio_cable' -and $name -notmatch '(?i)cable[_\-]?[abcd]') {
                $installed = $true
            }
        }
    }

    $visible = $false
    $render = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
    if (Test-Path -LiteralPath $render) {
        foreach ($device in (Get-ChildItem -LiteralPath $render -ErrorAction SilentlyContinue)) {
            $props = Join-Path $device.PSPath 'Properties'
            if (-not (Test-Path -LiteralPath $props)) { continue }
            $values = @()
            foreach ($property in (Get-ItemProperty -LiteralPath $props -ErrorAction SilentlyContinue).PSObject.Properties) {
                if ($property.Value -is [string]) { $values += $property.Value }
            }
            $blob = ($values -join ' ').ToLowerInvariant()
            $standard = $blob.Contains('vb-audio virtual cable') -and $blob.Contains('cable input')
            $other = $blob.Contains('cable-a') -or $blob.Contains('cable-b') -or $blob.Contains('cable-c') -or $blob.Contains('cable-d') -or $blob.Contains('hifi')
            if ($standard -and -not $other) { $visible = $true }
        }
    }

    if ($visible) { return 'visible' }
    if ($installed) { return 'installed' }
    return 'absent'
}

function global:Test-OfficialVbCableZip {
    param([string]$Path)
    $uri = [Uri]$script:VbCableUrl
    if ($uri.Scheme -ne 'https' -or $uri.Host -ne 'download.vb-audio.com' -or $uri.AbsolutePath -ne '/Download_CABLE/VBCABLE_Driver_Pack46.zip') {
        throw 'VB-CABLE was not fetched from the official VB-Audio address.'
    }
    if ((Split-Path -Leaf $Path) -ne $script:VbCableZipName) {
        throw 'The downloaded file is not the standard VB-CABLE package.'
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [System.IO.Compression.ZipFile]::OpenRead($Path)
    try {
        $names = @($archive.Entries | ForEach-Object { $_.FullName })
    } finally {
        $archive.Dispose()
    }
    foreach ($name in $names) {
        if ($name -match '\.\.' -or $name -match ':') {
            throw 'The VB-CABLE package layout was not accepted.'
        }
        if ($name -match '(?i)(cable[_-][abcd]|a_b|c_d|hifi|voicemeeter)') {
            throw 'This package is not the standard VB-CABLE. A+B, C+D, and other VB-Audio products are not installed.'
        }
    }
    $setupName = if ([Environment]::Is64BitOperatingSystem) { 'VBCABLE_Setup_x64.exe' } else { 'VBCABLE_Setup.exe' }
    if ($names -notcontains $setupName) {
        throw "The official package did not contain $setupName."
    }
    return $setupName
}

function global:Install-StandardVbCable {
    $state = Get-StandardVbCableState
    if ($state -eq 'visible') {
        return 'VB-CABLE is already installed. It was left as it is.'
    }
    if ($state -eq 'installed') {
        return 'VB-CABLE is already installed. Restart Windows if Discord does not list CABLE Output yet. The existing cable was not changed.'
    }

    $work = Join-Path $env:TEMP 'Sidewinder-VB-CABLE'
    if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $work | Out-Null
    $zip = Join-Path $work $script:VbCableZipName
    try {
        Invoke-WebRequest -Uri $script:VbCableUrl -OutFile $zip -UseBasicParsing
    } catch {
        return "Sidewinder is installed, but VB-CABLE could not be downloaded from VB-Audio. You can install the standard package yourself from https://vb-cable.com. $($_.Exception.Message)"
    }

    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    $hashNote = ''
    if ($hash -ne $script:VbCableSha256) {
        $hashNote = ' VB-Audio published a package that differs from the copy recorded with this installer. It is used only because the setup program is signed by VB-Audio.'
    }

    try {
        $setupName = Test-OfficialVbCableZip -Path $zip
    } catch {
        return "Sidewinder is installed, but the VB-CABLE download was not the official standard package, so it was not run. $($_.Exception.Message)"
    }

    $extract = Join-Path $work 'package'
    Expand-Archive -LiteralPath $zip -DestinationPath $extract -Force
    $setup = Join-Path $extract $setupName
    $signature = Get-AuthenticodeSignature -FilePath $setup
    $subject = ''
    if ($signature.SignerCertificate) { $subject = $signature.SignerCertificate.Subject }
    $signed = $signature.Status -eq 'Valid' -and ($subject -match 'VB-Audio' -or $subject -match 'Vincent Burel' -or $subject -match 'VB-AUDIO')
    if (-not $signed) {
        return 'Sidewinder is installed, but the VB-CABLE setup program was not signed by VB-Audio, so it was not run.'
    }

    try {
        $process = Start-Process -FilePath $setup -WorkingDirectory $extract -Verb RunAs -Wait -PassThru
    } catch {
        return "Sidewinder is installed. VB-CABLE's setup needs administrator approval and was not finished. $($_.Exception.Message)"
    }

    $code = if ($process) { $process.ExitCode } else { $null }
    if ($null -ne $code -and $code -ne 0) {
        return "VB-CABLE's own setup did not finish (exit $code). Sidewinder is installed. Restart Windows after a successful VB-CABLE install before Discord can use CABLE Output."
    }
    return "VB-CABLE's setup finished.$hashNote Restart Windows before Discord can select CABLE Output. The microphone is not ready until that restart. The origin of VB-CABLE: www.vb-cable.com"
}
