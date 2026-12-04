# Not the Windows microphone

The Windows virtual microphone is the standard VB-CABLE from VB-Audio. The Sidewinder installer fetches that package and runs VB-Audio's setup. This folder does not install a Sidewinder driver and is not part of that path.

The origin of VB-CABLE: www.vb-cable.com

VB-CABLE is a donationware, all participations are welcome.

Sidewinder on Linux already creates Game, Chat, Media, Aux, and a microphone that other programs can select. Windows will not let an ordinary program create those. They appear only after an audio driver is loaded, and Windows loads a new kernel audio driver only when Microsoft has signed it.

This folder is the install path for that driver. It does not contain a driver binary. Microsoft's sample virtual-audio driver is published under the Microsoft Public License, which cannot be combined with Sidewinder's GPL-3.0-or-later license, so that sample is not copied here.

## What the driver has to provide

Five endpoints, with these names, so the app can find them:

| Endpoint | Role |
| --- | --- |
| Sidewinder Game | Playback. Games and unsorted programs. |
| Sidewinder Chat | Playback. Calls. |
| Sidewinder Media | Playback. Browsers and players. |
| Sidewinder Aux | Playback. A spare output. |
| Sidewinder Microphone | Recording. Discord, OBS, and other apps select this. It carries the cleaned microphone. |

The cleaned microphone is also published in a shared section named `Local\Sidewinder.VirtualMic.v1` while Sidewinder is running. The first 16 bytes are a little-endian header: magic `SWVA` (`0x53575641`), version `1`, the next sample index, and the capacity in samples (`96000`, stereo). The samples follow as little-endian `f32`. A driver reads that section and plays it out of Sidewinder Microphone. Creating the section does not create the device.

## Installing

`install.ps1` installs a driver package only when a catalog Microsoft has signed is sitting next to it. It does not turn on test signing, does not change Secure Boot, and does not ask Windows to load an unsigned driver.

Until that signed package exists, Discord has no Sidewinder microphone to choose. A virtual cable you install yourself still works: pick it in Settings.

## Signing

A kernel audio driver on a normal PC has to be signed by Microsoft (attestation, or the hardware compatibility program). Attestation is submitted with an extended-validation certificate, which is a paid certificate. Free user-mode signing does not make a kernel driver load.

A user-mode audio filter cannot create these endpoints. The current audio class extension is a kernel driver, not a user-mode one.

The route that does not bill the person using Sidewinder is a free open-source signing program that holds an extended-validation certificate and submits the driver for Microsoft attestation. The program that does this is not taking new applications at the moment, and it asks for months of public project history. Test signing is not the release. Sidewinder keeps mixing in user mode until a signed package can be dropped in beside `install.ps1`.
