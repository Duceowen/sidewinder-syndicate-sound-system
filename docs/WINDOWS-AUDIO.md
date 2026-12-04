# Windows audio

Sidewinder on Linux creates its own speakers and a microphone. On Windows the cleaned microphone goes out through the standard VB-CABLE, and call apps are heard through the Chat channel. Game, Media, and Aux stay on the existing per-program capture.

The Windows code has been cross-compiled for `x86_64-pc-windows-msvc` and it compiles in CI. It has not been run on a Windows machine from this repository. Where a behavior depends on a particular Windows build, the text says so.

## What ships today

The mixer is user mode. The virtual microphone is the standard VB-CABLE from VB-Audio, installed by the Sidewinder installer when it is missing. The package is fetched unmodified from VB-Audio and is not stored in this repository. VB-CABLE A+B and C+D are not used. The installer does not turn on test signing and does not change Secure Boot. VB-Audio's setup needs an administrator approval, and Windows must be restarted before CABLE Output appears. If VB-CABLE is already installed, it is left alone.

1. Capture each program Sidewinder is managing with per-process loopback.
2. Run the same mixer as Linux (volume, equalizer, balance, microphone chain).
3. Play the headphone mix to the real headset the user picked.
4. Play the cleaned microphone into CABLE Input when that playback device is present and the virtual-microphone setting is empty. Discord then selects CABLE Output.
5. Hear Discord and the other call apps on the Chat channel. Their own playback is muted so it is not also heard raw. Their output device is not changed.

The origin of VB-CABLE: www.vb-cable.com

VB-CABLE is a donationware, all participations are welcome.

## What works in this tree

`crates/keel-backend/src/windows` does the following. The decisions that do not need Windows are in `winplan` and have tests on every platform.

- List render and capture endpoints. The combo stores the MMDevice id. An empty output means the default render device.
- One capture thread per managed process: `AudioClient::new_application_loopback_client` (WASAPI process loopback, `AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`), 48 kHz stereo float, shared mode, event driven, a 20 ms buffer, with the format converter on. The process tree is included.
- Mix those captures in the shared engine and write the headphone block to a shared-mode render client on the selected device. The block is 256 frames, the same as Linux.
- Optional: mute that process's own session with `ISimpleAudioVolume`, the same control as the system volume mixer. The window checkbox defaults to on. Sidewinder remembers what it muted and unmutes on exit. Turning the checkbox off unmutes as well.
- Optional: point that process at an existing render endpoint with `Windows.Media.Internal.AudioPolicyConfig`. The window calls this "Move apps to". Clearing it removes an override Sidewinder itself set.
- Optional: play the cleaned microphone into a playback device the user named. Other programs then record the capture side of that device, if the device has one.
- Capture the selected microphone (or the default one) and run it through the same voice chain. The meter shows the cleaned signal. Other programs hear it only if "Virtual microphone" points at a cable.
- The same settings file and the same "start when I log in" Run key as before.
- A log at `%LOCALAPPDATA%\Keel\logs\keel.log`, flushed as it is written, including panics. Settings stay in `%APPDATA%\Keel\config.json`.

A program set to Direct is not captured. Unassigned programs go to Game when that routing option is on, matching Linux.

## Silent sink

Process loopback (`AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`) is aimed at a process, not at an endpoint. The capture is the audio that process submits, whichever playback device it is pointed at. Moving that process onto a different render endpoint with the per-app policy therefore takes the untreated copy off the headset without taking it out of the capture. Sidewinder plays the processed mix to the headphones and puts the per-app route back on exit.

That is the default on Windows when no virtual cable is installed: Sidewinder picks an endpoint you are unlikely to be listening to (a monitor output, or a streaming endpoint) and offers it as **Sink device (silent)**. A normal speaker or DAC is not chosen for you, so it stays free for a channel such as Aux. A software endpoint that disappears when another program quits is not treated as a cable and is not used as this sink. A monitor that has speakers of its own will still play. The policy call is undocumented and can fail until the program has an audio session.

`keel.exe` is a Windows GUI program. Starting it does not open a console, and Sidewinder does not launch child processes. The log stays in `%LOCALAPPDATA%\Keel\logs\keel.log`. `keel.exe --console` allocates a console for debugging.

A call app's notification and push-to-talk sounds are often a second session, sometimes on a different device, and often only a few dozen milliseconds long. Sidewinder watches every process of a call app, not only the one with a session on the default output. Chat does not fade in, so that short sound is not ramped away. A new session from a captured process is logged as `new session from …`.

Call apps (Discord, Teams, TeamSpeak, Zoom, Slack, Mumble, and the others in that list) are captured on the Chat channel. Their Windows session is muted only after that capture is actually audible, and the mute is undone if the capture then goes silent while the app is still producing sound. A mute that also silences the loopback is not left in place, so opening Sidewinder does not cut the call off. Their output device, microphone choice, and noise suppression are not written. The mute is undone when Sidewinder exits. The Chat section asks who cleans the microphone for each of those apps. The recommended answer leaves the app's processing on. Choosing Sidewinder's chain turns on the cleaned microphone and shows the steps for that app. Sidewinder does not drive the app's window. The only check it can make is which capture device that process has opened, and it shows a green line when that device is the one the cleaned mic is playing into. Game, Media, and Aux are not muted unless the separate "hide each app's own playback" switch is on.

**Set as Windows default** is the only control that changes Windows' own playback or communications devices. Playback (console and multimedia) is pointed at the silent sink, not at the headphones. Communications devices change only because that button was used. Quitting puts the previous devices back.

## What still needs an endpoint

A normal program cannot create a render endpoint or a capture endpoint. These stay out of reach until a driver, installed by the user or (later, separately) signed by us, creates them:

- Four outputs other programs can select by name (Game, Chat, Media, Aux).
- A capture endpoint for the cleaned microphone. Playing into a cable's playback side is the workaround. There is no workaround when no cable is installed: the cleaned microphone stays inside Sidewinder.
- A post-equalizer device a capture tool can record per channel. See the OBS section.
- A guaranteed single copy of each program. Process loopback does not detach the program from the device it is already using. Mute is the user-mode attempt. Moving the program onto a cable is the reliable one. Both are offered. Mute-versus-loopback has not been verified on hardware: on some builds, muting the session also silences the loopback. The checkbox hint says to turn mute off if a program goes silent in Sidewinder too.

Passing a null device id to the policy class does not reliably mute a program. It tends to fall back to the system default. That is why mute is a separate call.

## Per-app loopback and per-app routing

Process loopback has existed since Windows 10 2004. It records one process. It does not create a device, and it does not stop the process rendering to the default speakers. Hearing both is the default failure mode. The mute checkbox and the "Move apps to" combo are the two mitigations.

The per-app default endpoint is not a documented SDK interface. Windows keeps it on the WinRT class `Windows.Media.Internal.AudioPolicyConfig`. Two interface ids are in use; the code tries the Windows 10 21H2 / Windows 11 id first (`ab3d4648-e242-459f-b02f-541c70306324`) and then the older one (`2a59116d-6c4f-45e0-a74f-707e3fef9258`). `SetPersistedDefaultAudioEndpoint` is vtable slot 25: three `IUnknown` methods, three `IInspectable` methods, nineteen internal methods, then this one. The call is made for the render flow and for the console, multimedia, and communications roles. The endpoint id is wrapped as `\\?\SWD#MMDEVAPI#{mmdevice-id}#{e6327cad-dcec-4949-ae8a-991e976a79d2}`. An HRESULT of `0x88890008` is treated as "this process has no audio session yet" and is not fatal.

That layout is reimplemented from the public description of the interface (the same one EarTrumpet documents). This repository does not copy that project's source.

The class is undocumented. A Windows update can move the slot or the id. The failure comes back as an error string in the log. The headphone mix still plays, because capture does not depend on the policy class.

## Cables someone else already signed

A cable is useful exactly because it is an endpoint we did not have to sign. The window lists every render device. A name that looks like a cable gets a banner so the user knows which combos to set. Detection is a name check only. Nothing is downloaded.

**VB-CABLE (VB-Audio).** Donationware. The standard package may be distributed unmodified with another product. The Windows installer fetches that zip from `download.vb-audio.com` when the cable is not already installed, checks the setup program's signature, and runs it. The files are not committed here. A+B and C+D are not fetched. The origin of VB-CABLE: www.vb-cable.com. VB-CABLE is a donationware, all participations are welcome.

**Virtual Audio Driver (VirtualDrivers / MikeTheTech).** The source is MIT. MIT covers that source. It does not cover a binary somebody else signed, and building it ourselves still means a WHCP submission (see the last section). We do not vendor the source and we do not redistribute a third-party signed build.

**Scream.** A virtual speaker that sends audio out as network RTP. It is not a local cable, and the extra hop is the wrong shape for a mixer that is trying to stay close to the headset. Not a candidate.

**Steam Streaming Speakers, and the SteamVR virtual device.** They exist while Steam streaming or VR is running. They are not a general-purpose device a user can rely on for a normal session. Not a candidate. Sidewinder does not depend on Steam.

Any other cable the user installs (a hardware loopback, a tool they already trust) works the same way: pick it in "Move apps to" and, if it has a recording side, in "Virtual microphone".

## APO

An Audio Processing Object is a signed component that loads inside the Windows audio engine and can filter one existing endpoint. It does not create Game, Chat, Media, and Aux. It cannot hand OBS four buses. It is also a worse neighbor for anti-cheat than a user-mode loopback, because it runs in the audio engine. We do not ship one. Per-channel EQ stays in the user-mode mixer.

## OBS and other capture tools

OBS Application Audio Capture uses the same process-loopback API. Pointed at a game, it hears that game **before** Sidewinder's volume and equalizer, because the loopback is the game's render, not Sidewinder's mix.

Pointed at Sidewinder itself, it hears what Sidewinder is rendering. When Sidewinder is only playing the headphone mix, that is the post-equalizer mix. When Sidewinder is also playing the cleaned microphone into a cable, both renders belong to the same process and a process loopback may sum them. That interaction has not been measured here. Treat "capture Sidewinder" as the post-EQ mix only when the virtual-microphone output is off.

A clean per-channel feed after EQ, the thing Linux exposes as `keel_game_feed` and the rest, still needs either a playback endpoint per channel or a future OBS plugin that reads Sidewinder's mix directly. A plugin is the user-mode way to get there without a driver. It is not in this tree. Until it exists, the practical choices are: OBS Application Audio Capture on the game (pre-EQ), OBS Application Audio Capture on Sidewinder (the mixed result, with the caveat above), or a cable the user installed and that Sidewinder renders into.

## Virtual microphone

A microphone other programs can select is a capture endpoint. Creating one is a driver. A user-mode filter on an existing device does not add Sidewinder Game or Sidewinder Microphone to the list.

While Sidewinder is running it publishes the cleaned microphone in a shared section named `Local\Sidewinder.VirtualMic.v1`. That is the feed a signed driver would play out of Sidewinder Microphone. The section itself is not a device Discord can select.

"Virtual microphone" opens a render stream to CABLE Input and writes the cleaned microphone there. Discord selects CABLE Output. Hear myself and the microphone test are mixed into the headphones only, not into that stream. With the setting left empty and no VB-CABLE present, the meter still moves and no other program can hear the cleaned mic. A streaming device that happens to be named like a microphone is not treated as this cable.

## Latency, CPU, anti-cheat

**Latency.** The loopback client and the render client each ask for a 20 ms shared buffer, and the mixer runs in 256-frame blocks (about 5 ms at 48 kHz). A reasonable expectation for the game path is roughly 30–50 ms on top of whatever the headset's own driver adds, before the voice models. Those models add their own delay on the microphone only (about 20 ms for Light and Isolate, about 40 ms for Strong). A kernel cable in exclusive mode can be shorter. We have not measured this on hardware. Shared mode is also what lets Windows resample if the headset is not 48 kHz.

**CPU.** One capture thread per managed process, plus the mixer thread, plus the voice model on the microphone. A game, a voice chat, and a browser is the shape this is aimed at. Dozens of loopback clients cost more than one driver graph. The converter is on, so a program that renders at another rate does not have to match.

**Anti-cheat.** The user-mode mixer does not inject, does not hook a game, and does not load a kernel driver. The session list and the mute are the same APIs as the volume mixer. Process loopback is the same API family as OBS. The per-app endpoint call is undocumented but it is a per-process setting, not code in the game. A game can still object to its output device being changed. A kernel audio driver is a sharper conversation with anti-cheat than process loopback, which is one reason the unsigned path is not used as a shortcut.

## A driver of our own is not the Windows microphone

The Windows microphone is VB-CABLE. Game, Chat, Media, and Aux on Windows stay on per-program capture. They are not separate Windows playback devices. `driver/windows/install.ps1` is not the installer people run, and it still refuses an unsigned driver. It does not enable test signing.

A kernel audio driver on a normal PC has to be signed by Microsoft. User-mode signing does not make it load. The audio class extension that creates endpoints is a kernel driver. Microsoft's sample virtual-audio driver is under the Microsoft Public License, which is not compatible with GPL-3.0-or-later, so that sample is not copied into this repository.

A kernel driver on a normal PC has to be signed in a way Windows trusts. Test-signing is for a lab machine with Secure Boot off. It is not a release.

To submit a driver, the publisher needs an EV code-signing certificate from a certificate authority Microsoft lists, and a Hardware Dev Center account that has that certificate on it. Budget a few hundred US dollars a year for the certificate and get a current quote.

Microsoft then offers two signatures:

- **Attestation signing.** Microsoft signs without the Hardware Lab Kit tests. Their table still says that is trusted on Windows 10 desktop and later for a local install. It is not a certification, and it is not how you publish on Windows Update for everyone.
- **WHCP (Windows Hardware Compatibility Program).** You run the Hardware Lab Kit and submit the logs. This is what Windows Server requires, and it is what a general Windows Update release needs.

**The April 2026 Windows Driver Policy is the practical constraint.** Microsoft's support page says new kernel drivers should go through WHCP. The policy starts in an audit mode (the driver still loads, and Windows writes an event) and can later switch to enforcement. In enforcement, a kernel driver that is not WHCP-signed, and is not on a small legacy allow list, is blocked. An admin can turn the policy off. We should not ask people to do that.

Read that as: an attestation-only driver may load while a machine is still in audit mode, and may stop loading later. A driver we stood behind would be WHCP, not attestation alone. Confirm the current page before spending money. Pages used for this note:

- Driver signing requirements: `https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs`
- Signing options: `https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/driver-signing-offerings`
- Attestation: `https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation`
- Windows Driver Policy (April 2026, with a July 2026 follow-up on how an admin disables it): the Microsoft Support article "The Windows Driver Policy"

The lab kit's audio tests were written for hardware. A software-only cable may not have a clean playlist. That is an unknown.

Paying for an extended-validation certificate is not how the microphone ships. Discord hears the cleaned mic through VB-CABLE.

`keel-engine` already names the channels and does the mixing. The settings folder remains `%APPDATA%\Keel` and the log remains `keel.log` so existing installs keep working. The program people launch is still the same binary.
