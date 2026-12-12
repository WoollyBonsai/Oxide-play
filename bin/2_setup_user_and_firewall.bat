@echo off
cd /d "%~dp0"
echo Adding test user "woolly" with password "oxide123" to oxide-host.toml...
oxide-host.exe --add-user woolly --password oxide123
echo.
echo Opening UDP port 48010 in Windows Firewall (requires Administrator for LAN/phone tests)...
netsh advfirewall firewall delete rule name="Oxide-play UDP 48010" >nul 2>&1
netsh advfirewall firewall add rule name="Oxide-play UDP 48010" dir=in action=allow protocol=UDP localport=48010
echo.
echo Done!
pause
