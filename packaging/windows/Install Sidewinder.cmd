@echo off
setlocal
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-sidewinder.ps1"
endlocal
