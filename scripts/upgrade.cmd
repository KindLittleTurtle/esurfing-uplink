@echo off
setlocal EnableExtensions EnableDelayedExpansion
title esurfing-uplink upgrade
cd /d "%~dp0"
rem Scratch space for the elevation helper. %%TEMP%% can be a protected path
rem (C:\\Windows\\TEMP) for a non-administrator account, so prefer the per-user temp dir.
set "SCRATCH=%LOCALAPPDATA%\\Temp"
if not exist "%SCRATCH%" set "SCRATCH=%TEMP%"
if not exist "%SCRATCH%" set "SCRATCH=%~dp0"

rem ---------- the new binary ----------
set "SRC=%~dp0esurfing-uplink.exe"
if not exist "%SRC%" set "SRC=%~dp0..\dist\esurfing-uplink-windows-amd64.exe"
if not exist "%SRC%" (
  echo ERROR: esurfing-uplink.exe was not found next to this script.
  goto :fail
)

set "DRYRUN="
for %%a in (%*) do if /i "%%~a"=="/dry-run" set "DRYRUN=1"

rem ---------- find the existing installation ----------
if defined ESURFING_UPLINK_DEST (
  set "DEST=%ESURFING_UPLINK_DEST%"
) else if exist "%ProgramFiles%\esurfing-uplink\esurfing-uplink.exe" (
  set "DEST=%ProgramFiles%\esurfing-uplink"
) else if exist "%LOCALAPPDATA%\esurfing-uplink\esurfing-uplink.exe" (
  set "DEST=%LOCALAPPDATA%\esurfing-uplink"
) else (
  set "DEST="
)
if not defined DEST (
  echo ERROR: no esurfing-uplink installation was found. Use install.cmd for a first install.
  goto :fail
)
set "CFG=%ProgramData%\esurfing-uplink\config.json"
if defined ESURFING_UPLINK_CFG set "CFG=%ESURFING_UPLINK_CFG%"

rem ---------- do we need administrator rights? ----------
rem A batch file cannot raise a UAC prompt by itself, so PowerShell is used for that one
rem step only; everything else stays in this file. The probe decides by behaviour instead
rem of guessing from the path, so a relocated install works too.
set "IS_ADMIN="
fltmc >nul 2>&1 && set "IS_ADMIN=1"
if not defined IS_ADMIN (
  net session >nul 2>&1 && set "IS_ADMIN=1"
)

rem Writing a scratch file is the only reliable test: a relocated install can be
rem anywhere, and copy reports the failure through errorlevel instead of the console.
set "NEED_ELEVATE="
type nul > "!SCRATCH!\esurfing-uplink-probe.tmp" 2>nul
copy /y "!SCRATCH!\esurfing-uplink-probe.tmp" "%DEST%\.cnprobe.tmp" >nul 2>&1
if errorlevel 1 set "NEED_ELEVATE=1"
del /f /q "%DEST%\.cnprobe.tmp" "!SCRATCH!\esurfing-uplink-probe.tmp" >nul 2>&1

echo.
echo   source  : "%SRC%"
echo   program : "%DEST%\esurfing-uplink.exe"
echo   config  : "%CFG%"
echo.

if not defined DRYRUN if not defined IS_ADMIN if defined NEED_ELEVATE (
  call :relaunch_elevated
if defined ESURFING_UPLINK_ELEVATED (
  echo ERROR: the elevated copy is not running with administrator rights.
  echo        Open Command Prompt with "Run as administrator" and run upgrade.cmd again.
  set "ELEV_EXPLAINED=1"
  exit /b 1
)
  if errorlevel 1 (
    if not defined ELEV_EXPLAINED (
      echo.
      echo ERROR: this upgrade needs administrator rights and the elevated run failed.
      echo        Right-click Command Prompt - Run as administrator, then run upgrade.cmd.
    )
    goto :fail
  )
  goto :report
)

for /f "delims=" %%v in ('"%DEST%\esurfing-uplink.exe" version 2^>nul') do set "OLDVER=%%v"
echo   current : !OLDVER!
if defined DRYRUN (
  echo.
  echo dry run: nothing was changed.
  goto :done
)
echo.

rem ---------- stop ----------
echo Stopping esurfing-uplink ...
rem Ask it to stop first: a graceful exit ends the portal session, while a kill
rem leaves the gateway holding this terminal for about three minutes.
if exist "%DEST%\esurfing-uplink.exe" "%DEST%\esurfing-uplink.exe" -config "%CFG%" stop >nul 2>&1
call :wait_daemon
rem Only touch the task once the daemon is gone: ending a task is a hard kill.
schtasks /query /tn esurfing-uplink >nul 2>&1
if not errorlevel 1 schtasks /end /tn esurfing-uplink >nul 2>&1
taskkill /f /im esurfing-uplink.exe >nul 2>&1
call :settle

rem ---------- replace the binary ----------
if exist "%DEST%\esurfing-uplink.exe" (
  if exist "%DEST%\esurfing-uplink.exe.old" del /f /q "%DEST%\esurfing-uplink.exe.old" >nul 2>&1
  ren "%DEST%\esurfing-uplink.exe" "esurfing-uplink.exe.old" >nul 2>&1
)
set "TRY=0"
:copy
set /a TRY+=1
copy /y "%SRC%" "%DEST%\esurfing-uplink.exe" >nul 2>&1
if errorlevel 1 (
  if !TRY! GEQ 8 goto :copyfail
  ping -n 2 127.0.0.1 >nul
  goto :copy
)
copy /y "%~dp0esurfing-uplink-launch.vbs" "%DEST%\esurfing-uplink-launch.vbs" >nul 2>&1
"%DEST%\esurfing-uplink.exe" path add >nul 2>&1

rem ---------- restart ----------
if defined ESURFING_UPLINK_NO_START (
  echo ESURFING_UPLINK_NO_START is set, not restarting the daemon.
  goto :report
)
schtasks /query /tn esurfing-uplink >nul 2>&1
if errorlevel 1 (
  echo Restarting through the startup shortcut path ...
  start "" wscript.exe //nologo "%DEST%\esurfing-uplink-launch.vbs" "%CFG%"
) else (
  echo Restarting scheduled task "esurfing-uplink" ...
  schtasks /run /tn esurfing-uplink >nul 2>&1
)
call :settle

:report
echo.
for /f "delims=" %%v in ('"%DEST%\esurfing-uplink.exe" version 2^>nul') do set "NEWVER=%%v"
for /f "delims=" %%v in ('"%SRC%" version 2^>nul') do set "SRCVER=%%v"
echo   installed: !NEWVER!
echo   package  : !SRCVER!
if /i "!NEWVER!"=="!SRCVER!" (
  echo   result   : up to date
) else (
  echo   result   : STILL OLD - the binary was not replaced
  echo              check that "%DEST%" is writable, then run upgrade.cmd again
)
echo.
echo Verifying the connection ^(this may take a few seconds^) ...
"%DEST%\esurfing-uplink.exe" -config "%CFG%" status
echo.
echo If "online" is not true yet, give it a minute: the daemon retries on its own.
echo Log: next to "%CFG%" as esurfing-uplink.log
goto :done

rem ================= helpers =================
:relaunch_elevated
if defined ESURFING_UPLINK_NO_ELEVATE (
  echo "%DEST%" needs administrator rights, and ESURFING_UPLINK_NO_ELEVATE is set.
  set "ELEV_EXPLAINED=1"
  exit /b 1
)
echo "%DEST%" is a protected location.
echo Asking for administrator rights - please confirm the UAC prompt ...
set "HELPER=!SCRATCH!\esurfing-uplink-upgrade-!RANDOM!!RANDOM!.cmd"
> "!HELPER!" echo @echo off
>>"!HELPER!" echo call "%~f0" /elevated
rem Never spawn a second elevated copy: the child inherits this marker, so a
rem refused or silently non-elevated UAC cannot turn into a window storm.
set "ESURFING_UPLINK_ELEVATED=1"
powershell -NoProfile -ExecutionPolicy Bypass -Command "$p = Start-Process -FilePath '!HELPER!' -Verb RunAs -Wait -PassThru; exit $p.ExitCode"
set "RC=%ERRORLEVEL%"
del /f /q "!HELPER!" >nul 2>&1
exit /b %RC%

:wait_daemon
rem %1 = image to watch (default esurfing-uplink.exe). The daemon answers a
rem stop before its sessions are ended, so give it twenty seconds: a kill in
rem the middle of a term leaves the terminal bound to the gateway for about
rem three minutes.
set "IMG=%~1"
if not defined IMG set "IMG=esurfing-uplink.exe"
set "W=0"
:wait_daemon_loop
tasklist /fi "imagename eq %IMG%" 2>nul | find /i "%IMG%" >nul
if errorlevel 1 goto :eof
set /a W+=1
if %W% GEQ 20 goto wait_daemon_kill
ping -n 2 127.0.0.1 >nul
goto wait_daemon_loop
:wait_daemon_kill
taskkill /f /im "%IMG%" >nul 2>&1
goto :eof

:settle
ping -n 3 127.0.0.1 >nul
goto :eof

:copyfail
echo.
echo ERROR: could not replace "%DEST%\esurfing-uplink.exe".
echo        The previous binary is kept as esurfing-uplink.exe.old.
echo        If this directory is under Program Files, run upgrade.cmd as administrator.
goto :fail

:fail
echo.
if not defined ESURFING_UPLINK_NO_PAUSE pause
exit /b 1

:done
echo.
if not defined ESURFING_UPLINK_NO_PAUSE pause
exit /b 0
