@echo off
setlocal
title RustGraph Memory Setup
echo.
echo  ==========================================
echo    RustGraph Memory - one-time setup
echo  ==========================================
echo.
set "RGURL=%RUSTGRAPH_URL%"
if "%RGURL%"=="" set "RGURL=http://127.0.0.1:8080"
echo  Vault address. Press Enter to use %RGURL%
set /p RGIN=  Address:
if not "%RGIN%"=="" set "RGURL=%RGIN%"
echo.
echo  Type the vault password, then press Enter.
set /p RGTOKEN=  Password:
if "%RGTOKEN%"=="" (
  echo.
  echo  The password is empty. Run this file again.
  pause
  exit /b 1
)

echo.
echo  Checking the server...
powershell -NoProfile -Command "try { $r = Invoke-WebRequest -UseBasicParsing -Method Post -Uri '%RGURL%/mcp' -Headers @{Authorization='Bearer %RGTOKEN%'} -ContentType 'application/json' -Body '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}' -TimeoutSec 15; exit 0 } catch { if ($_.Exception.Response.StatusCode.value__ -eq 401) { exit 2 } else { exit 3 } }"
if errorlevel 3 (
  echo.
  echo  Could not reach the server. Check the address and your connection, then run this file again.
  pause
  exit /b 1
)
if errorlevel 2 (
  echo.
  echo  The password is wrong. Run this file again.
  pause
  exit /b 1
)

setx RUSTGRAPH_URL "%RGURL%" >nul
setx RUSTGRAPH_TOKEN "%RGTOKEN%" >nul
set "RUSTGRAPH_URL=%RGURL%"
set "RUSTGRAPH_TOKEN=%RGTOKEN%"

echo.
echo  Adding memory to your AI assistant for every project...
where python >nul 2>nul
if errorlevel 1 (
  echo.
  echo  Python was not found. Install Python 3 from python.org, then run this file again.
  pause
  exit /b 1
)
python "%~dp0scripts\install_user.py"
echo.
echo  Done.
echo.
echo  One last step: close every VS Code or Cursor window, then open it again.
echo.
pause
