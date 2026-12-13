@echo off
cd /d "%~dp0"
echo Connecting to Oxide-play Host at 127.0.0.1:48010 with username/password (no fingerprint needed)...
echo.
oxide-client.exe --host 127.0.0.1 --port 48010 --user woolly --password oxide123 --stream-seconds 4 --test-gamepad --dump-h264 test_capture.h264
echo.
echo If successful, test_capture.h264 was saved in %cd%.
pause
