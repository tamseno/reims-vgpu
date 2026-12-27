@echo off
setlocal EnableExtensions

:: Portable VM stopper for Reims vGPU on Windows.
:: Gracefully stops the VM, then requests clean USB release from reims-win-bt-bridge.exe.
:: Usage: stop-vm.cmd [vm-name]

set "SCRIPT_DIR=%~dp0"
if "%SCRIPT_DIR:~-1%"=="\" set "SCRIPT_DIR=%SCRIPT_DIR:~0,-1%"

set "ROOT="
set "CTL="
set "BRIDGE="

if defined REIMS_PORTABLE_DIR (
    if exist "%REIMS_PORTABLE_DIR%\bin\reims-ctl.exe" (
        set "ROOT=%REIMS_PORTABLE_DIR%"
        set "CTL=%REIMS_PORTABLE_DIR%\bin\reims-ctl.exe"
    )
    if exist "%REIMS_PORTABLE_DIR%\bin\reims-win-bt-bridge.exe" (
        set "BRIDGE=%REIMS_PORTABLE_DIR%\bin\reims-win-bt-bridge.exe"
    )
)

if not defined CTL if exist "%SCRIPT_DIR%\bin\reims-ctl.exe" (
    set "ROOT=%SCRIPT_DIR%"
    set "CTL=%SCRIPT_DIR%\bin\reims-ctl.exe"
)
if not defined CTL if exist "%SCRIPT_DIR%\..\..\bin\reims-ctl.exe" (
    for %%I in ("%SCRIPT_DIR%\..\..") do set "ROOT=%%~fI"
    for %%I in ("%SCRIPT_DIR%\..\..\bin\reims-ctl.exe") do set "CTL=%%~fI"
)
if not defined CTL if exist "%SCRIPT_DIR%\..\..\target\ctl-target\release\reims-ctl.exe" (
    for %%I in ("%SCRIPT_DIR%\..\..") do set "ROOT=%%~fI"
    for %%I in ("%SCRIPT_DIR%\..\..\target\ctl-target\release\reims-ctl.exe") do set "CTL=%%~fI"
)
if not defined CTL (
    for /f "delims=" %%I in ('where reims-ctl.exe 2^>nul') do if not defined CTL set "CTL=%%I"
)

if not defined BRIDGE if defined ROOT if exist "%ROOT%\bin\reims-win-bt-bridge.exe" set "BRIDGE=%ROOT%\bin\reims-win-bt-bridge.exe"
if not defined BRIDGE if exist "%SCRIPT_DIR%\bin\reims-win-bt-bridge.exe" set "BRIDGE=%SCRIPT_DIR%\bin\reims-win-bt-bridge.exe"
if not defined BRIDGE if exist "%SCRIPT_DIR%\..\..\tools\reims-win-bt-bridge\target\release\reims-win-bt-bridge.exe" (
    for %%I in ("%SCRIPT_DIR%\..\..\tools\reims-win-bt-bridge\target\release\reims-win-bt-bridge.exe") do set "BRIDGE=%%~fI"
)
if not defined BRIDGE (
    for /f "delims=" %%I in ('where reims-win-bt-bridge.exe 2^>nul') do if not defined BRIDGE set "BRIDGE=%%I"
)

if not defined CTL (
    echo [stop-vm] ERROR: reims-ctl.exe not found. Set REIMS_PORTABLE_DIR or add reims-ctl.exe to PATH.
    exit /b 1
)

set "VM_NAME=%~1"
if not defined VM_NAME set "VM_NAME=%REIMS_VM_NAME%"
if not defined VM_NAME (
    echo Usage: %~nx0 ^<vm-name^>
    echo   Or set REIMS_VM_NAME=^<vm-name^> in your environment.
    exit /b 2
)

"%CTL%" stop "%VM_NAME%"
set "STOP_RC=%errorlevel%"

if defined BRIDGE "%BRIDGE%" --stop
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$deadline = (Get-Date).AddSeconds(3); while ((Get-Date) -lt $deadline) { if (-not (Get-Process -Name reims-win-bt-bridge -ErrorAction SilentlyContinue)) { exit 0 }; Start-Sleep -Milliseconds 100 }; Get-Process -Name reims-win-bt-bridge -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue"

exit /b %STOP_RC%
