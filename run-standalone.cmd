@echo off
setlocal
REM Standalone mode: keep settings in %%APPDATA%%\Keel instead of Pinokio's XDG paths.
set "XDG_CONFIG_HOME="
set "XDG_STATE_HOME="
set "XDG_CACHE_HOME="

set "EXE=%~dp0sidewinder-syndicate-sound-system.exe"
if not exist "%EXE%" set "EXE=%~dp0app\sidewinder-syndicate-sound-system.exe"
if not exist "%EXE%" (
  echo Sidewinder executable not found next to this script.
  echo Copy sidewinder-syndicate-sound-system.exe here, or place this script
  echo in the Pinokio app folder.
  exit /b 1
)

if /I "%~1"=="--headless" (
  "%EXE%" %*
) else (
  start "" "%EXE%" %*
)
endlocal
