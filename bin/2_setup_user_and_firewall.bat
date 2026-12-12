@echo off
cd /d "%~dp0"
echo Adding test user "woolly" with password "oxide123" to oxide-host.toml...
oxide-host.exe --add-user woolly --password oxide123
echo.
echo Opening UDP ports 48010 (stream) and 48011 (discovery) in Windows Firewall...
netsh advfirewall firewall delete rule name="Oxide-play UDP 48010" >nul 2>&1
netsh advfirewall firewall add rule name="Oxide-play UDP 48010" dir=in action=allow protocol=UDP localport=48010
netsh advfirewall firewall delete rule name="Oxide-play Discovery UDP 48011" >nul 2>&1
netsh advfirewall firewall add rule name="Oxide-play Discovery UDP 48011" dir=in action=allow protocol=UDP localport=48011
echo.
echo Done!
pause
