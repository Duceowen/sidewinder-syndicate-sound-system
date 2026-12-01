# Running Sidewinder without Pinokio

Sidewinder is a normal Windows program. Pinokio is only an optional launcher.

## GitHub installer

Download `Sidewinder-Setup-<version>.zip` from GitHub Releases, unzip it, and
run `Install Sidewinder.cmd`. The wizard chooses the install folder, optionally
creates a desktop shortcut, optionally enables Start with Windows, and can
launch the app when finished. No administrator rights are required.

The installer writes per-user Start Menu shortcuts and can be removed with the
Uninstall Sidewinder shortcut. Settings and logs are kept on uninstall.

## Portable folder

Copy these files into one folder:

```text
sidewinder-syndicate-sound-system.exe
run-standalone.cmd
models\voxceleb_resnet34_LM.onnx
```

Run `run-standalone.cmd`. It clears Pinokio's XDG environment variables so settings,
logs, and recovery state go to the normal Windows locations:

```text
Settings:  %APPDATA%\Keel\config.json
Log:       %LOCALAPPDATA%\Keel\logs\keel.log
Recovery:  %APPDATA%\Keel\restore.txt
```

You can also run the executable directly by double-clicking it.

## Command line

```text
Sidewinder.exe                 normal window
Sidewinder.exe --console       window plus diagnostic console
Sidewinder.exe --headless      audio engine only; press Enter to stop
Sidewinder.exe --background    start hidden (used by login autostart)
Sidewinder.exe --help          show help
```

`--headless` is useful for running Sidewinder as a dedicated audio service without
a window. It still restores muted apps and output devices when stopped normally.

## Closing safely

Close the window normally, or use the tray icon's **Quit Sidewinder**. If the
process is killed, Sidewinder restores any muted app sessions on the next launch
from the recovery file.

Do not delete the `Keel` folders while Sidewinder is running.
