@echo off
setlocal
set "EXE=%~dp0sidewinder-command-center.exe"
if not exist "%EXE%" (
  echo sidewinder-command-center.exe not found next to this script.
  exit /b 1
)
start "" "%EXE%" %*
endlocal
