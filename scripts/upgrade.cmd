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
for %%a in (%*) do (
  if /i "%%~a"=="/dry-run" set "DRYRUN=1"
  if /i "%%~a"=="/no-start" set "ESURFING_UPLINK_NO_START=1"
  if /i "%%~a"=="/elevated" set "ESURFING_UPLINK_ELEVATED=1"
)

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
  if defined ESURFING_UPLINK_ELEVATED (
    echo ERROR: the elevated copy is not running with administrator rights.
    goto :fail
  )
  call :relaunch_elevated
  exit /b !ERRORLEVEL!
)

for /f "delims=" %%v in ('"%DEST%\esurfing-uplink.exe" version 2^>nul') do set "OLDVER=%%v"
echo   current : !OLDVER!
if defined DRYRUN (
  echo.
  echo dry run: nothing was changed.
  goto :done
)
echo.

rem Check before disconnecting a working client. A disabled boot task is
rem intentional on machines where the operator starts the client by hand.
set "BOOT_TASK="
schtasks /query /tn esurfing-uplink >nul 2>&1
if not errorlevel 1 set "BOOT_TASK=1"
if defined BOOT_TASK if not defined ESURFING_UPLINK_NO_START (
  cscript //nologo "%~dp0_task-settings.vbs" /check-start
  if errorlevel 1 (
    echo Cannot confirm the task can restart. The running client was left alone.
    echo For a manual upgrade, run upgrade.cmd /no-start and then:
    echo   "%DEST%\esurfing-uplink.exe" -config "%CFG%" ui
    goto :fail
  )
)

rem ---------- stop ----------
echo Stopping esurfing-uplink ...
rem Ask it to stop first: a graceful exit ends the portal session, while a kill
rem leaves the gateway holding this terminal for about three minutes.
if exist "%DEST%\esurfing-uplink.exe" "%DEST%\esurfing-uplink.exe" -config "%CFG%" stop >nul 2>&1
call :wait_daemon
rem Only touch the task once the daemon is gone: ending a task is a hard kill.
if defined BOOT_TASK schtasks /end /tn esurfing-uplink >nul 2>&1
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

rem Migrate the boot task even when the caller requested no immediate restart.
if defined IS_ADMIN if defined BOOT_TASK (
  cscript //nologo "%~dp0_task-settings.vbs" /apply
  if errorlevel 1 echo WARNING: could not set the task power, runtime and recovery options.
)

rem ---------- restart ----------
if defined ESURFING_UPLINK_NO_START (
  echo ESURFING_UPLINK_NO_START is set, not restarting the daemon.
  goto :report
)
if not defined BOOT_TASK (
  echo Restarting through the startup shortcut path ...
  start "" wscript.exe //nologo "%DEST%\esurfing-uplink-launch.vbs" "%CFG%"
) else (
  echo Restarting scheduled task "esurfing-uplink" ...
  schtasks /run /tn esurfing-uplink
  if errorlevel 1 goto :startfail
)
for /l %%i in (1,1,10) do (
  "%DEST%\esurfing-uplink.exe" -config "%CFG%" status --check-panel >nul 2>&1
  if not errorlevel 1 goto :report
  ping -n 2 127.0.0.1 >nul
)
:startfail
echo ERROR: the binary was replaced but the new control panel did not start.
echo Check the boot task and the daemon log. To start manually:
echo   "%DEST%\esurfing-uplink.exe" -config "%CFG%" ui
goto :fail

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
  goto :fail
)
if defined ESURFING_UPLINK_NO_START (
  echo To start manually:
  echo   "%DEST%\esurfing-uplink.exe" -config "%CFG%" ui
  goto :done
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
  exit /b 1
)
echo "%DEST%" is a protected location.
echo Asking for administrator rights - please confirm the UAC prompt ...
set "HELPER=!SCRATCH!\esurfing-uplink-upgrade-!RANDOM!!RANDOM!.cmd"
> "!HELPER!" echo @echo off
set "START_FLAG="
if defined ESURFING_UPLINK_NO_START set "START_FLAG=/no-start"
>>"!HELPER!" echo call "%~f0" /elevated !START_FLAG!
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
