
@echo off
setlocal EnableExtensions EnableDelayedExpansion
title esurfing-uplink installer
cd /d "%~dp0"

rem shift also moves %0, so remember this file's own location before parsing flags
set "HERE=%CD%\"
set "SELF=%~f0"

rem ---------- flags ----------
rem /system         install machine-wide (needs administrator; raises a UAC prompt once)
rem /quiet          never pause, for scripted runs
rem /no-start       do not start the daemon after installing
set "ASK_SYSTEM="
set "QUIET="
:parse
if "%~1"=="" goto :parsed
if /i "%~1"=="/system" set "ASK_SYSTEM=1"
if /i "%~1"=="/quiet" set "QUIET=1"
if /i "%~1"=="/no-start" set "ESURFING_UPLINK_NO_START=1"
if /i "%~1"=="/?" goto :usage
shift
goto :parse
:parsed
rem Scratch space for the elevation helper. %%TEMP%% can be a protected path
rem (C:\\Windows\\TEMP) for a non-administrator account, so prefer the per-user temp dir.
set "SCRATCH=%LOCALAPPDATA%\\Temp"
if not exist "%SCRATCH%" set "SCRATCH=%TEMP%"
if not exist "%SCRATCH%" set "SCRATCH=%HERE%"

set "SRC=%HERE%esurfing-uplink.exe"
if not exist "%SRC%" set "SRC=%HERE%..\dist\esurfing-uplink-windows-amd64.exe"
if not exist "%SRC%" (
  echo ERROR: esurfing-uplink.exe was not found next to this script.
  goto :fail
)

rem ---------- who am I ----------
rem A batch file cannot raise a UAC prompt by itself, so this script never tries:
rem   elevated   -> scheduled task that runs at boot, before anyone signs in
rem   not elevated -> per-user install plus a startup shortcut (no prompt at all)
set "IS_ADMIN="
net session >nul 2>&1 && set "IS_ADMIN=1"

if defined ASK_SYSTEM if not defined IS_ADMIN (
  if defined ESURFING_UPLINK_ELEVATED (
    echo ERROR: still not elevated after the UAC prompt. Open a console with
    echo        "Run as administrator" and run install.cmd /system again.
    goto :fail
  )
  rem One UAC prompt, exactly once: the helper marks the child so a refused or
  rem silently ignored elevation cannot start an endless chain of windows.
  echo Requesting administrator rights for a machine-wide install ...
  set "HELPER=!SCRATCH!\esurfing-uplink-install-elevated.cmd"
  > "!HELPER!" echo @echo off
  >> "!HELPER!" echo set "ESURFING_UPLINK_ELEVATED=1"
  if defined QUIET >> "!HELPER!" echo set "QUIET=1"
  >> "!HELPER!" echo call "%SELF%" /system
  >> "!HELPER!" echo set "RC=%%errorlevel%%"
  >> "!HELPER!" echo del /f /q "%%~f0" ^>nul 2^>^&1
  >> "!HELPER!" echo exit /b %%RC%%
  powershell -NoProfile -ExecutionPolicy Bypass -Command "$p = Start-Process -FilePath '!HELPER!' -Verb RunAs -Wait -PassThru; exit $p.ExitCode"
  set "RC=!ERRORLEVEL!"
  del /f /q "!HELPER!" >nul 2>&1
  if not "!RC!"=="0" (
    echo.
    echo The elevated run did not happen ^(no UAC prompt, or it was declined^).
    echo Open a console with "Run as administrator" and run:  install.cmd /system
  )
  exit /b !RC!
)

if defined IS_ADMIN (
  set "DEST=%ProgramFiles%\esurfing-uplink"
) else (
  set "DEST=%LOCALAPPDATA%\esurfing-uplink"
)
if defined ESURFING_UPLINK_DEST set "DEST=%ESURFING_UPLINK_DEST%"
set "CFG=%ProgramData%\esurfing-uplink\config.json"
if defined ESURFING_UPLINK_CFG set "CFG=%ESURFING_UPLINK_CFG%"
set "STARTUP=%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup"
if defined ESURFING_UPLINK_STARTUP set "STARTUP=%ESURFING_UPLINK_STARTUP%"

echo.
echo   program : "%DEST%\esurfing-uplink.exe"
echo   config  : "%CFG%"
if defined IS_ADMIN (
  echo   startup : scheduled task "esurfing-uplink" ^(runs at boot as SYSTEM^)
) else (
  echo   startup : "%STARTUP%\esurfing-uplink.lnk"
)
echo.

rem ---------- stop, copy ----------
echo Stopping a running esurfing-uplink ...
rem A graceful stop ends the portal session too; a hard kill leaves the gateway
rem holding this terminal for about three minutes.
if exist "%DEST%\esurfing-uplink.exe" "%DEST%\esurfing-uplink.exe" -config "%CFG%" stop >nul 2>&1
call :wait_daemon
call :settle
if not exist "%DEST%" mkdir "%DEST%" >nul 2>&1
set "TRY=0"
:copy
set /a TRY+=1
copy /y "%SRC%" "%DEST%\esurfing-uplink.exe" >nul 2>&1
if errorlevel 1 (
  if %TRY% GEQ 8 goto :copyfail
  ping -n 2 127.0.0.1 >nul
  goto :copy
)
copy /y "%HERE%esurfing-uplink-launch.vbs" "%DEST%\esurfing-uplink-launch.vbs" >nul 2>&1
if exist "%DEST%\esurfing-uplink.exe.old" del /f /q "%DEST%\esurfing-uplink.exe.old" >nul 2>&1

rem ---------- migrate from the previous name (campusnet) ----------
rem Two clients logging into the same line fight over the terminal binding, so the old
rem one has to go. This runs only after the new copy exists, so a failed copy never
rem leaves the machine without a working client. Every removal is checked: a silent
rem "removed" for a task this console may not delete is the worst possible outcome.
set "LEGACY_TASK=campusnet"
if defined ESURFING_UPLINK_LEGACY_TASK set "LEGACY_TASK=%ESURFING_UPLINK_LEGACY_TASK%"
set "LEGACY_FOUND="
schtasks /query /tn "!LEGACY_TASK!" >nul 2>&1 && set "LEGACY_FOUND=1"
if not defined ESURFING_UPLINK_LEGACY_CFG if exist "%ProgramData%\!LEGACY_TASK!\config.json" set "LEGACY_FOUND=1"
if exist "%STARTUP%\!LEGACY_TASK!.lnk" set "LEGACY_FOUND=1"
if exist "%ProgramData%\Microsoft\Windows\Start Menu\Programs\Startup\!LEGACY_TASK!.lnk" set "LEGACY_FOUND=1"

if defined LEGACY_FOUND (
  echo   previous install "!LEGACY_TASK!" found - retiring it so only one client logs in
  call :delete_task "!LEGACY_TASK!" "the old client will keep logging in"
  taskkill /f /im "!LEGACY_TASK!.exe" >nul 2>&1
  if errorlevel 128 (
    echo     old process              : was not running
  ) else if errorlevel 1 (
    echo     WARNING: could not stop "!LEGACY_TASK!.exe"; stop it by hand, or the old
    echo              client will keep logging in and fight this one over the line.
  ) else (
    echo     old process              : stopped
  )
  del /f /q "%STARTUP%\!LEGACY_TASK!.lnk" >nul 2>&1
  del /f /q "%ProgramData%\Microsoft\Windows\Start Menu\Programs\Startup\!LEGACY_TASK!.lnk" >nul 2>&1
  if exist "%STARTUP%\!LEGACY_TASK!.lnk" (
    echo     WARNING: could not delete the old startup shortcut
  ) else (
    echo     startup shortcut         : removed
  )
  echo     old config               : "%ProgramData%\!LEGACY_TASK!" ^(kept, unused by esurfing-uplink^)
  echo     old program files        : "%ProgramFiles%\!LEGACY_TASK!" ^(kept; delete after a day if all is well^)
  echo.
)


rem ---------- no account on install ----------
rem Accounts are per instance now: one adapter, one account, many of them. An installer
rem cannot know which adapter gets which phone number, so it installs an empty state and
rem says what to run next.

rem ---------- PATH ----------
"%DEST%\esurfing-uplink.exe" path add
if errorlevel 1 echo WARNING: could not add "%DEST%" to PATH, call "esurfing-uplink" by full path.

rem ---------- autostart ----------
if defined IS_ADMIN (
  call :delete_task esurfing-uplink "install.cmd /system must run as administrator"
  schtasks /create /f /tn esurfing-uplink /tr "\"%DEST%\esurfing-uplink.exe\" -config \"%CFG%\" supervise" /sc onstart /ru SYSTEM /rl highest >nul
  if errorlevel 1 (
    echo WARNING: could not register the scheduled task, falling back to the startup folder.
  ) else (
    echo Registered scheduled task "esurfing-uplink" ^(boot, SYSTEM^).
    cscript //nologo "%HERE%_task-settings.vbs" /apply
    if errorlevel 1 echo WARNING: could not set the task power, runtime and recovery options.
    rem The panel listens on every interface; without a rule the Windows firewall
    rem drops inbound connections from the LAN even though the port is open.
    netsh advfirewall firewall show rule name="esurfing-uplink control panel" >nul 2>&1
    if errorlevel 1 (
      netsh advfirewall firewall add rule name="esurfing-uplink control panel" dir=in action=allow protocol=TCP localport=8765 >nul 2>&1
      if errorlevel 1 (
        echo WARNING: could not add the firewall rule for the control panel ^(port 8765^).
      ) else (
        echo Firewall : allowed inbound TCP 8765 so the panel opens from the LAN.
      )
    )
    if exist "%STARTUP%\esurfing-uplink.lnk" del /f /q "%STARTUP%\esurfing-uplink.lnk" >nul 2>&1
  )
) else (
  call :startupfolder
)

rem ---------- start now ----------
if defined ESURFING_UPLINK_NO_START (
  echo ESURFING_UPLINK_NO_START is set, not starting the daemon now.
) else (
  taskkill /f /im esurfing-uplink.exe >nul 2>&1
  call :settle
  if defined IS_ADMIN (
    rem A machine-wide install owns the boot task, so start that one: the daemon that
    rem runs now is then the same copy that runs at boot (SYSTEM), not a second one
    rem inside this administrator session.
    schtasks /run /tn esurfing-uplink >nul 2>&1
    if errorlevel 1 (
      echo WARNING: could not start the scheduled task; it will run at the next boot.
    ) else (
      echo Started the scheduled task "esurfing-uplink".
    )
  ) else (
    start "" wscript.exe //nologo "%DEST%\esurfing-uplink-launch.vbs" "%CFG%"
  )
  call :settle
)

echo.
echo Installed:
"%DEST%\esurfing-uplink.exe" version
echo.
echo   next     : add one instance per adapter, then the panel opens by itself
echo              esurfing-uplink instance add --name "Campus" --iface "Ethernet" --account 13800000000
echo              (or run "esurfing-uplink ui" and use the form in the browser)
echo   log      : next to the config file, as esurfing-uplink.log
echo   panel    : run "esurfing-uplink ui" to open the control panel
echo   status   : esurfing-uplink status
echo   uninstall: uninstall.cmd
echo.
if not defined IS_ADMIN echo NOTE: installed for this user only. Run install.cmd again as administrator to start at boot before sign-in.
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

:usage
echo usage: install.cmd [/system] [/quiet] [/no-start]
echo.
echo   /system         install machine-wide as SYSTEM, so the line comes up at boot
echo                   before anyone signs in (raises one UAC prompt)
echo   /quiet          never pause; for scripted or unattended runs
echo   /no-start       install without starting the daemon now
echo.
echo Without /system the client is installed for the current user only and starts
echo when that user signs in. No administrator rights are needed for that.
goto :done

:startupfolder
if not exist "%STARTUP%" mkdir "%STARTUP%" >nul 2>&1
wscript //nologo "%HERE%_shortcut.vbs" "%STARTUP%\esurfing-uplink.lnk" "%DEST%\esurfing-uplink-launch.vbs"
if errorlevel 1 (
  echo WARNING: could not create the startup shortcut. Start "esurfing-uplink daemon" yourself when needed.
) else (
  echo Added a startup shortcut: "%STARTUP%\esurfing-uplink.lnk"
)
goto :eof

:settle
ping -n 2 127.0.0.1 >nul
goto :eof

:noaccount
echo ERROR: an account is required.
goto :fail
:copyfail
echo ERROR: could not copy esurfing-uplink.exe into "%DEST%" ^(is it still running?^).
goto :fail
:fail
echo.
echo Installation failed. Nothing was changed beyond what is listed above.
if not defined QUIET pause
exit /b 1
:delete_task
rem Deleting a task that is not registered also returns errorlevel 1, so the only
rem trustworthy answer is a re-query: if it is gone afterwards, it is gone.
schtasks /query /tn "%~1" >nul 2>&1
if errorlevel 1 (
  echo     scheduled task           : not present
  goto :eof
)
schtasks /end /tn "%~1" >nul 2>&1
schtasks /delete /f /tn "%~1" >nul 2>&1
schtasks /query /tn "%~1" >nul 2>&1
if errorlevel 1 (
  echo     scheduled task           : removed
) else (
  echo     WARNING: the "%~1" task is still registered.
  echo              %~2.
)
goto :eof

:done
if not defined QUIET pause
exit /b 0
