@echo off
title RustGraph Memory - copy password
echo.
if "%RUSTGRAPH_TOKEN%"=="" (
  echo  No password is set on this PC. Run setup-memory.bat first.
  echo.
  pause
  exit /b 1
)
<nul set /p "=%RUSTGRAPH_TOKEN%" | clip
echo  The password is copied (it is on the clipboard).
echo.
echo  Paste it with Ctrl+V:
echo   - in the password box of the graph page (your vault address plus /ui)
echo   - in setup-memory.bat on another PC
echo.
pause
