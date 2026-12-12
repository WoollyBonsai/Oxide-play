@echo off
cd /d "%~dp0"
echo Starting Oxide-play Host on 0.0.0.0:48010...
echo Copy the TLS SHA-256 fingerprint printed below to test with oxide-client.exe.
echo.
set RUST_LOG=info
oxide-host.exe --bind-ip 0.0.0.0 --port 48010
echo.
echo Host exited with code %ERRORLEVEL%.
pause
