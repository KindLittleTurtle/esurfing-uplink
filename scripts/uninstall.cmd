@echo off
setlocal EnableExtensions EnableDelayedExpansion
title esurfing-uplink uninstaller
cd /d "%~dp0"
rem Scratch space for the elevation helper. %TEMP% can be a protected path
rem (C:\Windows\TEMP) for a non-administrator account, so prefer the per-user temp dir.
set "SCRATCH=%LOCALAPPDATA%\Temp"
if not exist "%SCRATCH%" set "SCRATCH=%TEMP%"
if not exist "%SCRATCH%" set "SCRATCH=%~dp0"

rem usage: uninstall.cmd [/dry-run] [/purge] [/yes]
rem   /dry-run  print what would be removed and change nothing (no administrator needed)
rem   /purge    also delete the stored account and password
rem   /yes      do not ask for confirmation
rem A machine-wide install needs an administrator console; this script asks for the UAC
rem prompt itself in that case (one PowerShell Start-Process hop, no second script file).

set "PURGE="
set "YES="
set "DRY="
:parse
if "%~1"=="" goto :parsed
if /i "%~1"=="/purge" set "PURGE=1"
if /i "%~1"=="/y" set "YES=1"
if /i "%~1"=="/yes" set "YES=1"
if /i "%~1"=="/dry-run" set "DRY=1"
if /i "%~1"=="/elevated" set "ELEVATED_RUN=1"
if /i "%~1"=="/?" goto :help
if /i "%~1"=="/help" goto :help
shift
goto :parse

:help
echo usage: uninstall.cmd [/dry-run] [/purge] [/yes]
echo.
echo   /dry-run  print what would be removed and change nothing
echo   /purge    also delete the stored account and password
echo   /yes      do not ask for confirmation
goto :done

:parsed
if defined ESURFING_UPLINK_CFG (
  for %%F in ("%ESURFING_UPLINK_CFG%") do set "CFGDIR=%%~dpF"
) else (
  set "CFGDIR=%ProgramData%\esurfing-uplink\"
)
set "STARTUP=%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup"
set "STARTUP_ALL=%ProgramData%\Microsoft\Windows\Start Menu\Programs\Startup"
set "LEGACY_TASK=campusnet"
if defined ESURFING_UPLINK_LEGACY_TASK set "LEGACY_TASK=%ESURFING_UPLINK_LEGACY_TASK%"

rem ---------- which installations exist ----------
set "DIR1="
set "DIR2="
if defined ESURFING_UPLINK_DEST (
  set "DIR1=%ESURFING_UPLINK_DEST%"
) else (
  if exist "%ProgramFiles%\esurfing-uplink\esurfing-uplink.exe" set "DIR1=%ProgramFiles%\esurfing-uplink"
  if exist "%LOCALAPPDATA%\esurfing-uplink\esurfing-uplink.exe" if not defined DIR1 set "DIR1=%LOCALAPPDATA%\esurfing-uplink"
)

set "IS_ADMIN="
fltmc >nul 2>&1 && set "IS_ADMIN=1"
if not defined IS_ADMIN net session >nul 2>&1 && set "IS_ADMIN=1"

rem ---------- will this need administrator rights ----------
rem Decide by behaviour: copying a scratch file into the program directory fails when the
rem directory belongs to another account. A redirect probe would leak "Access is denied."
set "MACHINE_WIDE="
if defined DIR1 if /i not "%DIR1%"=="%LOCALAPPDATA%\esurfing-uplink" set "MACHINE_WIDE=1"
set "NEED_ELEVATE="
if not defined DRY if defined MACHINE_WIDE if not defined IS_ADMIN (
  type nul > "!SCRATCH!\esurfing-uplink-probe.tmp" 2>nul
  copy /y "!SCRATCH!\esurfing-uplink-probe.tmp" "%DIR1%\.esurfing-uplink-probe.tmp" >nul 2>&1
  if errorlevel 1 set "NEED_ELEVATE=1"
  del /f /q "%DIR1%\.esurfing-uplink-probe.tmp" "!SCRATCH!\esurfing-uplink-probe.tmp" >nul 2>&1
)

if defined NEED_ELEVATE (
  if defined ESURFING_UPLINK_ELEVATED (
    echo ERROR: removing a machine-wide install needs administrator rights.
    echo        Open Command Prompt with "Run as administrator" and run uninstall.cmd again.
    goto :fail
  )
  if defined ESURFING_UPLINK_NO_ELEVATE (
    echo Removing a machine-wide install needs administrator rights.
    echo Open Command Prompt with "Run as administrator" and run uninstall.cmd again.
    goto :fail
  )
  set "ELEV_ARGS="
  if defined PURGE set "ELEV_ARGS=!ELEV_ARGS! /purge"
  if defined YES set "ELEV_ARGS=!ELEV_ARGS! /yes"
  set "HELPER=!SCRATCH!\esurfing-uplink-uninstall-!RANDOM!!RANDOM!.cmd"
  > "!HELPER!" echo @echo off
  >>"!HELPER!" echo set "ESURFING_UPLINK_ELEVATED=1"
  >>"!HELPER!" echo call "%~f0" /elevated!ELEV_ARGS!
  >>"!HELPER!" echo set "RC=%%errorlevel%%"
  >>"!HELPER!" echo del /f /q "%%~f0" ^>nul 2^>^&1
  >>"!HELPER!" echo exit /b %%RC%%
  echo This installation is machine-wide.
  echo Asking for administrator rights once - please confirm the UAC prompt ...
  set "ESURFING_UPLINK_ELEVATED=1"
  powershell -NoProfile -ExecutionPolicy Bypass -Command "$p = Start-Process -FilePath '!HELPER!' -Verb RunAs -Wait -PassThru; exit $p.ExitCode"
  set "RC=!ERRORLEVEL!"
  del /f /q "!HELPER!" >nul 2>&1
  exit /b !RC!
)

rem ---------- what will be removed ----------
echo This removes the esurfing-uplink client, its autostart entry and its PATH entry.
if defined IS_ADMIN (echo   administrator rights : yes) else (echo   administrator rights : no)
if defined DIR1 echo   program directory  : "%DIR1%"
if not defined DIR1 echo   program directory  : not found
echo   config directory   : "%CFGDIR%"
if not defined PURGE echo   the stored account is kept ^(add /purge to delete it too^).
if defined DRY echo   dry run: nothing will be changed.
echo.
if not defined DRY if not defined YES (
  set /p CONFIRM=Continue? [y/N]: 
  if /i not "!CONFIRM!"=="y" (
    echo Cancelled.
    goto :done
  )
)

echo.
echo Stopping esurfing-uplink ...
if defined DRY (
  echo   would stop every esurfing-uplink.exe
) else (
  rem Graceful first: it ends the portal session, so the network really goes down
  rem instead of lingering for three minutes. DIR1 and CFGDIR are defined above;
  rem the config path is CFGDIR + config.json (CFGDIR keeps its trailing backslash).
  if exist "%DIR1%\esurfing-uplink.exe" "%DIR1%\esurfing-uplink.exe" -config "%CFGDIR%config.json" stop >nul 2>&1
  call :wait_daemon
)

echo Retiring leftovers of the previous name ...
if defined DRY (
  echo   would remove the task "!LEGACY_TASK!" and its startup shortcuts, if present
) else (
  rem The previous name held sessions too; ask it to end them before it dies.
  set "LEGACY_EXE="
  if exist "%ProgramFiles%\gzusnet\gzusnet.exe" set "LEGACY_EXE=%ProgramFiles%\gzusnet\gzusnet.exe"
  if not defined LEGACY_EXE if exist "%LOCALAPPDATA%\gzusnet\gzusnet.exe" set "LEGACY_EXE=%LOCALAPPDATA%\gzusnet\gzusnet.exe"
  if defined LEGACY_EXE if exist "%ProgramData%\gzusnet\config.json" "%LEGACY_EXE%" -config "%ProgramData%\gzusnet\config.json" stop >nul 2>&1
  call :wait_daemon "!LEGACY_TASK!.exe"
  call :delete_task "!LEGACY_TASK!"
  del /f /q "%STARTUP%\!LEGACY_TASK!.lnk" >nul 2>&1
  del /f /q "%STARTUP_ALL%\!LEGACY_TASK!.lnk" >nul 2>&1
  taskkill /f /im "!LEGACY_TASK!.exe" >nul 2>&1
)

echo Removing autostart ...
if defined DRY (
  echo   would delete the scheduled task "esurfing-uplink" and the startup shortcuts
) else (
  call :delete_task esurfing-uplink
  del /f /q "%STARTUP%\esurfing-uplink.lnk" >nul 2>&1
  del /f /q "%STARTUP_ALL%\esurfing-uplink.lnk" >nul 2>&1
)

echo Removing the PATH entry and the program directory ...
if defined DIR1 (
  call :remove_dir "%DIR1%"
) else (
  call :remove_dir "%ProgramFiles%\esurfing-uplink"
  call :remove_dir "%LOCALAPPDATA%\esurfing-uplink"
)

if defined PURGE (
  echo Removing the configuration ...
  if defined DRY (
    echo   would delete "%CFGDIR%"
  ) else (
    rd /s /q "%CFGDIR%" 2>nul
  )
)

echo Restoring the vendor service startup type ...
if defined DRY (
  echo   would set ESurfingSvr to start= auto
) else (
  sc config ESurfingSvr start= auto >nul 2>&1
)

echo.
echo Done.
echo A daemon that was asked to stop ends its portal sessions before it exits.
echo If one had to be killed, the gateway frees its terminal about three
echo minutes later.
goto :done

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

:remove_dir
if not exist "%~1" goto :eof
if defined DRY (
  echo   would delete "%~1"
  goto :eof
)
if exist "%~1\esurfing-uplink.exe" "%~1\esurfing-uplink.exe" path remove >nul 2>&1
rd /s /q "%~1" 2>nul
if exist "%~1" echo   WARNING: could not delete "%~1" ^(needs administrator^).
goto :eof

:delete_task
rem Deleting a task that is not registered also returns errorlevel 1, so the only
rem trustworthy answer is a re-query: if it is gone afterwards, it is gone.
schtasks /query /tn "%~1" >nul 2>&1
if errorlevel 1 (
  echo     scheduled task "%~1" : not present
  goto :eof
)
schtasks /end /tn "%~1" >nul 2>&1
schtasks /delete /f /tn "%~1" >nul 2>&1
schtasks /query /tn "%~1" >nul 2>&1
if errorlevel 1 (
  echo     scheduled task "%~1" : removed
) else (
  echo     WARNING: the "%~1" task is still registered ^(needs administrator rights^).
)
goto :eof

:done
echo.
if not defined YES if not defined DRY pause
exit /b 0
:fail
echo.
if not defined YES if not defined DRY pause
exit /b 1
