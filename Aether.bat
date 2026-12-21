@echo off
REM ═══════════════════════════════════════════════
REM  AETHER WiFi Auditor — Windows Launcher
REM  Double-click this to launch Aether
REM ═══════════════════════════════════════════════
title Aether WiFi Auditor
echo.
echo   ◈ AETHER WiFi Auditor ◈
echo   Launching via Kali WSL2...
echo.
wsl -d kali-linux -- bash /home/wontml/dev/Aether_wifi/aether.sh
REM  NOTE: runs from Linux FS for speed + exec perms. Code lives in WSL at the path above,
REM  not on /mnt/c (9p mount breaks Rust build scripts).
pause
