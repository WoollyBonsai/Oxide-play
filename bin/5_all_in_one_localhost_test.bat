@echo off
setlocal
cd /d "%~dp0"

echo [1/4] Setting up test user "woolly" / "oxide123" in oxide-host.toml...
oxide-host.exe --add-user woolly --password oxide123
if errorlevel 1 (
    echo Failed to configure test user.
    pause
    exit /b 1
)

echo.
echo [2/4] Starting oxide-host.exe on 127.0.0.1:48010 in background...
del /f /q host_test_log.txt test_capture.h264 >nul 2>&1
start "OxidePlayHost" /b cmd /c "set RUST_LOG=info&& oxide-host.exe --bind-ip 127.0.0.1 --port 48010 > host_test_log.txt 2>&1"
timeout /t 2 /nobreak >nul

echo [3/4] Running oxide-client.exe against 127.0.0.1:48010 (4s DXGI+H264+ViGEmBus test)...
oxide-client.exe --host 127.0.0.1 --port 48010 --user woolly --password oxide123 --insecure-tofu --stream-seconds 4 --test-gamepad --dump-h264 test_capture.h264
set CLIENT_EC=%ERRORLEVEL%

echo.
echo [4/4] Stopping background oxide-host.exe and printing host log...
taskkill /IM oxide-host.exe /F >nul 2>&1

echo.
echo ==================== HOST LOG ====================
type host_test_log.txt
echo ==================================================
echo.
if exist test_capture.h264 (
    for %%A in (test_capture.h264) do echo Capture saved: %%A - %%~zA bytes
) else (
    echo Capture file test_capture.h264 was NOT created.
)
echo Client exit code: %CLIENT_EC%
echo.
pause
