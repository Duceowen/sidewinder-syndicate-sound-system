# Installs Sidewinder's virtual audio driver when Microsoft has already signed it.
# It does not enable test signing and it does not change Secure Boot.

$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$inf = Get-ChildItem -Path $here -Filter *.inf -ErrorAction SilentlyContinue | Select-Object -First 1
$cat = Get-ChildItem -Path $here -Filter *.cat -ErrorAction SilentlyContinue | Select-Object -First 1

if (-not $inf -or -not $cat) {
    Write-Host "Sidewinder's virtual speakers and microphone are not in this folder yet."
    Write-Host "Windows only shows those devices after a driver Microsoft has signed."
    Write-Host "This installer will not turn on test signing, and it will not ask you to change Secure Boot."
    exit 2
}

$signature = Get-AuthenticodeSignature -FilePath $cat.FullName
$signer = $signature.SignerCertificate
$trusted = $signature.Status -eq "Valid" -and $null -ne $signer -and $signer.Subject -match "Microsoft"

if (-not $trusted) {
    Write-Host "The driver package is here, but Windows would not load it as a normal driver."
    Write-Host "Sidewinder will not ask you to disable driver checks. Leave this PC as it is."
    exit 3
}

pnputil.exe /add-driver $inf.FullName /install
if ($LASTEXITCODE -ne 0) {
    Write-Host "Windows did not install the driver (pnputil exit $LASTEXITCODE)."
    exit $LASTEXITCODE
}

Write-Host "Installed. Sidewinder Game, Chat, Media, Aux, and Sidewinder Microphone should appear after the audio service notices them."
