@echo off
setlocal EnableExtensions

:: Universal Windows Bluetooth / UsbDk recovery helper for Reims vGPU.
:: Clears any wedged UsbDk redirector PDO (USB\VID_2B23&PID_CAFE*) regardless of adapter vendor,
:: verifies Windows Bluetooth PnP health, and probes with reims-win-bt-bridge.exe --probe.

set "SCRIPT_DIR=%~dp0"
if "%SCRIPT_DIR:~-1%"=="\" set "SCRIPT_DIR=%SCRIPT_DIR:~0,-1%"
set "SELF=%~f0"
set "USBDK_PATTERN=USB\VID_2B23&PID_CAFE*"

set "BRIDGE="
if defined REIMS_PORTABLE_DIR if exist "%REIMS_PORTABLE_DIR%\bin\reims-win-bt-bridge.exe" set "BRIDGE=%REIMS_PORTABLE_DIR%\bin\reims-win-bt-bridge.exe"
if not defined BRIDGE if exist "%SCRIPT_DIR%\bin\reims-win-bt-bridge.exe" set "BRIDGE=%SCRIPT_DIR%\bin\reims-win-bt-bridge.exe"
if not defined BRIDGE if exist "%SCRIPT_DIR%\..\..\bin\reims-win-bt-bridge.exe" (
    for %%I in ("%SCRIPT_DIR%\..\..\bin\reims-win-bt-bridge.exe") do set "BRIDGE=%%~fI"
)
if not defined BRIDGE if exist "%SCRIPT_DIR%\..\..\tools\reims-win-bt-bridge\target\release\reims-win-bt-bridge.exe" (
    for %%I in ("%SCRIPT_DIR%\..\..\tools\reims-win-bt-bridge\target\release\reims-win-bt-bridge.exe") do set "BRIDGE=%%~fI"
)
if not defined BRIDGE (
    for /f "delims=" %%I in ('where reims-win-bt-bridge.exe 2^>nul') do if not defined BRIDGE set "BRIDGE=%%I"
)

:: Prompt standard Windows UAC elevation if not already running as Administrator.
net session >nul 2>&1
if errorlevel 1 goto :elevate
goto :main

:elevate
echo Requesting Administrator privileges to recover UsbDk Bluetooth redirection...
powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath $env:SELF -Verb RunAs"
exit /b %errorlevel%

:main
echo ======================================================================
echo  Reims vGPU Universal Bluetooth Recovery (UsbDk Redirector Reset)
echo ======================================================================
echo.

:: Step 1: Gracefully stop any running Bluetooth bridge daemon.
echo [1/4] Stopping any running reims-win-bt-bridge.exe cleanly...
if defined BRIDGE "%BRIDGE%" --stop
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$deadline = (Get-Date).AddSeconds(3); while ((Get-Date) -lt $deadline) { if (-not (Get-Process -Name reims-win-bt-bridge -ErrorAction SilentlyContinue)) { exit 0 }; Start-Sleep -Milliseconds 100 }; Get-Process -Name reims-win-bt-bridge -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue"
echo.

:: Step 2: Dynamically locate and recover any wedged UsbDk PDO (USB\VID_2B23&PID_CAFE*).
echo [2/4] Checking for wedged UsbDk redirector devices (USB\VID_2B23^&PID_CAFE*)...
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$wedged = @(Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -like $env:USBDK_PATTERN -and $_.Present -eq $true }); if ($wedged.Count -eq 0) { Write-Host 'No wedged UsbDk redirector device is present.'; exit 0 }; foreach ($d in $wedged) { Write-Host ('Restarting wedged UsbDk device: ' + $d.InstanceId); pnputil /restart-device $d.InstanceId }; Start-Sleep -Seconds 2; $still = @(Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -like $env:USBDK_PATTERN -and $_.Present -eq $true }); if ($still.Count -eq 0) { exit 0 }; Write-Host 'UsbDk device still present after /restart-device; running /remove-device + UsbDk service restart + /scan-devices...'; foreach ($d in $still) { pnputil /remove-device $d.InstanceId }; net stop UsbDk; net start UsbDk; pnputil /scan-devices; Start-Sleep -Seconds 3; $left = @(Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object { $_.InstanceId -like $env:USBDK_PATTERN -and $_.Present -eq $true }); if ($left.Count -eq 0) { exit 0 } else { Write-Host 'WARNING: UsbDk redirector still present after fallback reset.' -ForegroundColor Red; exit 1 }"
if errorlevel 1 goto :pnp_failed
echo.

:: Step 3: Verify Windows Bluetooth adapter PnP status.
echo [3/4] Verifying Windows Bluetooth PnP status...
powershell -NoProfile -ExecutionPolicy Bypass -Command ^
  "$bt = @(Get-PnpDevice -Class Bluetooth -ErrorAction SilentlyContinue | Where-Object { $_.Present -eq $true }); if ($bt.Count -eq 0) { Write-Host 'ERROR: No present Windows Bluetooth devices found.' -ForegroundColor Red; exit 1 }; $bt | Select-Object Status, Present, FriendlyName, InstanceId | Format-Table -AutoSize; $ok = @($bt | Where-Object { $_.Status -eq 'OK' }).Count -gt 0; if ($ok) { exit 0 } else { Write-Host 'ERROR: No Bluetooth device is in Status=OK.' -ForegroundColor Red; exit 1 }"
if errorlevel 1 goto :pnp_failed
echo.

:: Step 4: Probe host USB Bluetooth adapter + BLE Extended Advertising via --probe (--auto).
echo [4/4] Running reims-win-bt-bridge.exe --probe (universal auto-discovery)...
if not defined BRIDGE goto :missing_bridge
if defined REIMS_BT_BRIDGE_ARGS (
    "%BRIDGE%" %REIMS_BT_BRIDGE_ARGS% --probe
) else (
    "%BRIDGE%" --probe
)
if errorlevel 1 goto :probe_failed

echo.
echo ======================================================================
echo  Bluetooth recovery SUCCEEDED!
echo  Your host USB Bluetooth adapter is healthy and passed --probe.
echo.
echo  Next steps to re-attach Bluetooth to your VM:
echo    1. Run: stop-vm.cmd ^<vm-name^>
echo    2. Run: start-vm.cmd ^<vm-name^>
echo ======================================================================
echo.
pause
exit /b 0

:pnp_failed
echo.
echo ======================================================================
echo  RECOVERY INCOMPLETE: Bluetooth adapter did not return to Status=OK.
echo  A Windows reboot (or sleep/wake) will power-cycle the USB root hub
echo  and restore the Bluetooth adapter cleanly.
echo ======================================================================
echo.
pause
exit /b 1

:missing_bridge
echo.
echo ======================================================================
echo  PnP recovery succeeded, but reims-win-bt-bridge.exe was not found to run --probe.
echo  Set REIMS_PORTABLE_DIR or build tools\reims-win-bt-bridge first.
echo ======================================================================
echo.
pause
exit /b 0

:probe_failed
echo.
echo ======================================================================
echo  PROBE FAILED: Bluetooth is visible in Windows, but --probe returned an error.
echo  Review the output above. If UsbDk still returns LIBUSB_ERROR_OTHER,
echo  reboot Windows once to reset the UsbDk filter stack.
echo ======================================================================
echo.
pause
exit /b 1
