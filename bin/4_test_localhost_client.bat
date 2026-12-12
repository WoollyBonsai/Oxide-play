@echo off
cd /d "%~dp0"
set /p FP="Paste TLS SHA-256 fingerprint from host window (or press Enter for --insecure-tofu): "
echo.
if "%FP%"=="" (
    oxide-client.exe --host 127.0.0.1 --port 48010 --user woolly --password oxide123 --insecure-tofu --stream-seconds 4 --test-gamepad --dump-h264 test_capture.h264
) else (
    oxide-client.exe --host 127.0.0.1 --port 48010 --user woolly --password oxide123 --fingerprint "%FP%" --stream-seconds 4 --test-gamepad --dump-h264 test_capture.h264
)
echo.
echo If successful, test_capture.h264 was saved in %cd%.
pause
