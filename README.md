# Sidewinder Syndicate Sound System<img width="1520" height="1010" alt="image" src="https://github.com/user-attachments/assets/8a3770c1-2b87-41bd-8c1b-c742aa269bfe" />


Sidewinder Syndicate Sound System (the program and binary are still named Keel) is a small desktop mixer. It gives you four local channels — Game, Chat, Media, and Aux — each with its own volume and equalizer, plus a cleaned microphone other programs can select. It does not have an account, it does not phone home, and it does not load anything from the network after it is installed.

The program is licensed under the GNU General Public License, version 3 or any later version. See [LICENSE](LICENSE) and [THIRD_PARTY.md](THIRD_PARTY.md).

## What works today

On Linux, with PipeWire and its Pulse compatibility service:

- Virtual outputs for Game, Chat, Media, and Aux, plus a microphone and a capture mix.
- A list of programs that are playing audio, and a way to pin each one to a channel. The pin is remembered and applied again the next time that program shows up.
- Per-channel volume, mute, and a 10-band parametric equalizer with presets.
- A balance slider between Game and Chat. At the middle both are full. Toward Game, Chat gets quieter, and the other way around. Media and Aux stay put. By default the balance does not affect the capture mix.
- Output and microphone pickers.
- A microphone chain: a local voice cleaner, a noise gate, a compressor, and an equalizer. The cleaned signal is exposed as **Keel Microphone**. The mixed channels are also exposed as **Keel Stream Mix**, and each channel has a feed a capture tool can record on its own.
- Opens from a login entry, if you turn that on. Settings live in one JSON file.

On Windows the same window builds and the same settings file works. Sidewinder captures each managed program, runs the mixer, and plays the result to the headphones you select. Game, Media, and Aux stay on that per-program path. Discord and the other call apps are heard on Chat, and their own playback is turned down so you hear them once.

The cleaned microphone is played into VB-CABLE's playback side, CABLE Input. In Discord, set the input device to CABLE Output and turn Discord's noise suppression off. The Sidewinder installer fetches the unmodified standard VB-CABLE package from VB-Audio and runs VB-Audio's own setup when that cable is not already installed. That step needs an administrator approval, and Windows has to be restarted before the device appears. An existing VB-CABLE is left alone. The package is not stored in this repository. Closing the window hides Sidewinder beside the clock; right-click that icon and choose Quit to exit.

The origin of VB-CABLE: www.vb-cable.com

VB-CABLE is a donationware, all participations are welcome.

Details are in [docs/WINDOWS-AUDIO.md](docs/WINDOWS-AUDIO.md).

## Voice cleaning

Smooth is the one to start with. It stays at 48 kHz, turns down a steady fan or hiss, and leaves the voice full-band. The others are still there.

| Mode | What it uses | What it is good at | Delay | Cost |
| --- | --- | --- | --- | --- |
| Smooth | Spectral floor in Keel. No extra model. | A natural full-band voice. Fans, hiss, hum. | 21.3 ms | well under real time |
| Light | RNNoise (`nnnoiseless`) | Fans, hiss, keyboard noise | 10 ms | a small slice of one core |
| Strong | DeepFilterNet3 (`dfn3_rs`) | Televisions, clatter, messy rooms | 40 ms | higher, still meant to run on CPU |
| Isolate | Hush (`hush-vani`), band-limited to 16 kHz, with the air mixed back | Those, and quieter voices behind you | 21.6 ms | the model is the cost; the resampling is not |
| My voice | Speaker embedding, only while selected | Keeps the enrolled voice | 100 ms | the model runs beside the mic and does not add delay on top of the 100 ms |

Isolate does not try to guess who a person is. A voice as loud as yours, in the same microphone, still comes through. Strength is how deep the cut is allowed to go.

Chat can clean up what other people send: steady noise such as a fan or hiss, and the decaying tail of a room. It adds 10.7 ms. It does not low-pass the voice, and it cannot cancel an echo it has no separate copy of. The switch is on the Chat channel.

A debug build of Light and Smooth each process one second of audio in well under a second. Release builds are faster. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the chain and the numbers the tests lock in.

## Themes and languages

Colors live in `assets/themes/*.json`. The window has a theme picker. The default is a charcoal base with a bright green action color and pastel channel colors. The other palettes are named for places and are only colors — see [docs/CONTENT_GUIDELINES.md](docs/CONTENT_GUIDELINES.md).

Click the mark in the corner a few times. Each theme has a small original drawing (a bird, a fruit, a cup of tea). The drawing is data in the theme file.

Languages live in `assets/locales/*.json`. English is the source. The other files are machine drafts and say so in `_meta` until a native speaker reviews them. The picker defaults to the system language when that language is one we ship. A Traditional Chinese or generic French system tag stays on English rather than being remapped.

## Install

### Windows

1. Download the latest `sidewinder-syndicate-sound-system-*.zip` from the [Releases](https://github.com/Duceowen/sidewinder-syndicate-sound-system/releases) page.
2. Extract the zip to a folder (for example `C:\Sidewinder`).
3. Double-click `sidewinder-syndicate-sound-system.exe`. The icon is embedded in the exe, so Windows shows it automatically.
4. Optional: right-click the exe and choose **Send to → Desktop (create shortcut)** to get a shortcut on the desktop.

Settings are stored in `%APPDATA%\Keel\config.json` and logs in `%LOCALAPPDATA%\Keel\logs\keel.log`.

### Linux

Build from source (see below). Settings are in `$XDG_CONFIG_HOME/keel/config.json` and logs in `~/.local/state/keel/keel.log`.

## Run it

You need Rust (stable), PipeWire, and the Pulse client library.

```bash
sudo apt install pkg-config libpulse-dev pipewire pipewire-pulse \
  libxkbcommon-dev libx11-dev libxcb1-dev libegl1-mesa-dev libgl1-mesa-dev
cargo run -p keel-app
```

`make test` runs the tests. `make run` starts the window.

On Linux, settings are `$XDG_CONFIG_HOME/keel/config.json` (or `~/.config/keel/config.json`) and the log is `~/.local/state/keel/keel.log`. On Windows, settings are `%APPDATA%\Keel\config.json` and the log is `%LOCALAPPDATA%\Keel\logs\keel.log`. If `XDG_CONFIG_HOME` is set, that path wins on Windows too.

![The mixer, with a program pinned to Game](docs/images/mixer.png)

![Who cleans the microphone](docs/images/mic-choice.png)

![Steps when Keel cleans the microphone](docs/images/mic-steps.png)

![The equalizer](docs/images/eq.png)

## Why this stack

The owner mostly writes Python. The audio path is Rust anyway, for a boring reason: a mixer that runs all day cannot pause for a garbage collector, and it should be one small process rather than a bundled browser.

- **Rust** for the mixer, the filters, and the voice models. The hot path does not allocate once it is running.
- **egui** for the window. It draws its own controls, so we do not ship a browser engine. The same code builds on Linux and Windows.
- **PipeWire through its Pulse compatibility API** for virtual devices and per-app routing. That is the supported way to do those two jobs. A native PipeWire filter node can replace the stream layer later; the mixer stays.

## Tests

```bash
cargo test --workspace
```

The equalizer tests check cookbook biquad magnitudes, including a real sine through the filter, and that the filters stay stable. Settings tests round-trip the JSON file, including a broken file (which must error instead of being overwritten) and a partial file. Routing tests check pins without a sound server. Voice tests check that Smooth and Light lower steady noise, keep a vowel and the air above it, match the published delay, and run faster than real time. Incoming-cleanup tests check a fan, a kept vowel, and a decaying room tail.

Continuous integration runs that suite on Linux and Windows.

## Packaging

Not a store. A normal release archive is enough.

- Linux: `packaging/linux/tarball.sh` builds a release binary and packs it with the desktop file and this readme. Flatpak or AppImage can come later; the tarball is the first artifact.
- Windows: a portable zip of `keel.exe` plus `packaging/windows/TESTING.md`, the license, and the third-party notice. The C runtime is linked into the exe, so a stock Windows 11 PC does not need Rust or extra DLLs. `packaging/windows/assemble.py` builds the zip from a release `keel.exe`. `.github/workflows/release.yml` does that on a Windows runner when the workflow is dispatched or a `v*` tag is pushed.

## License

GPL-3.0-or-later, not GPL-3.0-only.

The Free Software Foundation's advice for a new program is to offer version 3 or any later version. "Or later" does not relax today's terms: anyone who takes the code still has to follow GPL-3 until they choose a later version that the grant already allows. It avoids a relicensing campaign if a future GPL revision is the one a combined work needs.

GPL-3.0-only would also be legal here. It was not the better fit, because several dependencies are Apache-2.0 (the Hush weights, and a large part of the Rust stack). Apache-2.0 combines with GPL-3 and does not combine with GPL-2-only. Offering "or later" matches that floor and leaves room for a later GPL. It does not let anyone drop the copyleft under the terms that apply today.

`Cargo.toml` sets `license = "GPL-3.0-or-later"` and `publish = false`, so crates.io will not take the crates by accident. Third-party licenses are listed in [THIRD_PARTY.md](THIRD_PARTY.md).

## Open decisions

1. **Name.** The public name is Sidewinder Syndicate Sound System. The binary, config folder, and Linux device names still say Keel so existing installs keep working.
2. **Windows endpoints.** The user-mode mixer is the path we ship. A driver that creates devices other programs can select is not part of this release. The note in [docs/WINDOWS-AUDIO.md](docs/WINDOWS-AUDIO.md) is the record of why, and of what a later signed driver would still have to go through.

## Layout

```
crates/keel-dsp       filters, dynamics, voice cleaners
crates/keel-config    the JSON settings file
crates/keel-engine    mixer and routing rules, no sound card
crates/keel-backend   Linux PipeWire backend, Windows user-mode mixer
crates/keel-app       the window, themes, and translations
assets/themes         color themes and corner drawings
assets/locales        UI strings
docs                  architecture, Windows notes, content rules
```

More of the design is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
