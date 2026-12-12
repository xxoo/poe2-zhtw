@echo off
setlocal
"%~dp0poe2-zhtw.exe" menu
set "result=%errorlevel%"
pause
exit /b %result%
