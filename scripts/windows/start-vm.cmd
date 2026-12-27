@echo off
setlocal EnableExtensions

:: Portable VM launcher for Reims vGPU on Windows.
:: Usage: start-vm.cmd [vm-name]
:: Optional env overrides:
::   REIMS_VM_NAME            Default VM name when no CLI arg is given
::   REIMS_PORTABLE_DIR       Directory containing bin\reims-ctl.exe and bin\reims-win-bt-bridge.exe
::   REIMS_VGPU_BT_BRIDGE     Bridge listen address (default: 127.0.0.1:41955)
::   REIMS_BT_BRIDGE_ARGS     Extra args for reims-win-bt-bridge.exe (default: universal --auto)
::   REIMS_LOG_DIR            Log output directory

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
    echo [start-vm] ERROR: reims-ctl.exe not found. Set REIMS_PORTABLE_DIR or add reims-ctl.exe to PATH.
    exit /b 1
)

set "VM_NAME=%~1"
if not defined VM_NAME set "VM_NAME=%REIMS_VM_NAME%"
if not defined VM_NAME (
    echo Usage: %~nx0 ^<vm-name^>
    echo   Or set REIMS_VM_NAME=^<vm-name^> in your environment.
    exit /b 2
)

if defined REIMS_LOG_DIR (
    set "LOG_DIR=%REIMS_LOG_DIR%"
) else if defined ROOT (
    set "LOG_DIR=%ROOT%\logs"
) else (
    set "LOG_DIR=%LOCALAPPDATA%\reims-vgpu\logs"
)
if not exist "%LOG_DIR%" mkdir "%LOG_DIR%"

if not defined VK_LOADER_LAYERS_DISABLE set "VK_LOADER_LAYERS_DISABLE=~implicit~"
if not defined REIMS_VGPU_BT_BRIDGE set "REIMS_VGPU_BT_BRIDGE=127.0.0.1:41955"

:: Launch Windows USB Bluetooth HCI bridge (universal --auto by default) if present and not listening.
:: Never force-kill a mid-startup bridge (doing so can leave a UsbDk redirector PDO wedged);
:: wait for startup first, then request graceful --stop before any fallback.
if not defined BRIDGE goto :start_vm

set "RECOVER_HINT=%SCRIPT_DIR%\recover-bluetooth.cmd"
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$ErrorActionPreference = 'SilentlyContinue'; $exe = $env:BRIDGE; $extra = $env:REIMS_BT_BRIDGE_ARGS; $log = Join-Path $env:LOG_DIR 'bt-bridge.log'; $recover = $env:RECOVER_HINT; $ep = $env:REIMS_VGPU_BT_BRIDGE; $parts = $ep -split ':'; $hostAddr = if ($parts.Count -ge 2) { $parts[0] } else { '127.0.0.1' }; $port = if ($parts.Count -ge 2) { [int]$parts[-1] } else { 41955 }; function Test-BtPort { try { $c = New-Object Net.Sockets.TcpClient; $ar = $c.BeginConnect($hostAddr, $port, $null, $null); if ($ar.AsyncWaitHandle.WaitOne(150)) { $c.EndConnect($ar); $c.Close(); return $true }; $c.Close() } catch {}; return $false }; $ok = Test-BtPort; if (-not $ok) { $existing = Get-Process -Name reims-win-bt-bridge; if ($existing) { for ($i = 0; $i -lt 25; $i++) { Start-Sleep -Milliseconds 100; if (Test-BtPort) { $ok = $true; break }; if (-not (Get-Process -Name reims-win-bt-bridge)) { break } }; if (-not $ok -and (Get-Process -Name reims-win-bt-bridge)) { & $exe --stop | Out-Null; $deadline = (Get-Date).AddSeconds(3); while ((Get-Date) -lt $deadline) { if (-not (Get-Process -Name reims-win-bt-bridge)) { break }; Start-Sleep -Milliseconds 100 }; if (Get-Process -Name reims-win-bt-bridge) { Get-Process -Name reims-win-bt-bridge | Stop-Process -Force; Start-Sleep -Milliseconds 500 } } }; if (-not $ok) { $q = [char]34; $argPart = if ($extra) { ' ' + $extra } else { '' }; $cmd = ('cmd.exe /c ' + $q + $q + $exe + $q + $argPart + ' > ' + $q + $log + $q + ' 2>&1' + $q); $res = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{ CommandLine = $cmd }; $wrapperPid = $res.ProcessId; for ($i = 0; $i -lt 60; $i++) { Start-Sleep -Milliseconds 100; if (Test-BtPort) { $ok = $true; break }; if ($i -ge 5 -and $wrapperPid -and -not (Get-Process -Id $wrapperPid)) { break } }; if (-not $ok) { $logText = if (Test-Path $log) { Get-Content -Raw $log } else { '' }; if ($logText -match 'VID_2B23&PID_CAFE|USBDK|LIBUSB_ERROR_OTHER') { Write-Host '[start-vm] WARNING: Bluetooth bridge failed because UsbDk appears wedged (USB\VID_2B23&PID_CAFE*).' -ForegroundColor Yellow; Write-Host ('[start-vm] VM will start WITHOUT Bluetooth until you run as Administrator: ' + $recover) -ForegroundColor Yellow } else { Write-Host ('[start-vm] WARNING: Bluetooth bridge did not become ready on ' + $ep + '. Check ' + $log) -ForegroundColor Yellow } } } }"

:start_vm
"%CTL%" start "%VM_NAME%" > "%LOG_DIR%\last-start.log" 2>&1
exit /b %errorlevel%
