@echo off
REM Copyright 2026 Schelling Point Labs Inc
REM SPDX-License-Identifier: AGPL-3.0-only
REM
REM Deterministic fix for Cygwin/MSYS2 bash fork failures inside the
REM AgentHarborFS WinFsp overlay sandbox.  Rebases every msys-*.dll in the
REM developer's Git-Bash / MSYS2 install so the runtime's preferred
REM load addresses no longer collide with WinFsp's kernel-side
REM per-IRP allocations.  See:
REM   specs/AgentHarborFS/Cygwin-Binary-Rebasing.md
REM for the spec, the why, and the rebase-check companion script.
REM
REM This script MUST run from a fresh cmd.exe with NO Cygwin / MSYS2
REM processes alive (rebase requires write access to the DLLs).
REM
REM Usage:
REM   1. Close every bash window, Windows Terminal bash tab, mintty,
REM      etc.  (rebase.exe will refuse to run otherwise.)
REM   2. Press Win+R, type "cmd", press Enter -- clean cmd.exe.
REM   3. Run:
REM        D:\ah\dev\agent-harbor\scripts\winfsp-rebaseall.bat
REM      Or from inside `just`:
REM        just winfsp-rebaseall
REM   4. Verify with:
REM        just winfsp-rebase-check
REM
REM If any process still has this install's msys-*.dll loaded (step 1
REM skipped, or another concurrent session on this machine is using the
REM SAME Git-Bash install), this script lists exactly those processes and
REM asks for confirmation before killing them -- pass /y (or
REM `just winfsp-rebaseall /y`) to confirm non-interactively. It never
REM kills a process that does not actually have the DLL loaded; see
REM scripts/winfsp-rebaseall-kill-scope.ps1.

setlocal enabledelayedexpansion

REM --- Locate Git Bash root --------------------------------------------------
REM Prefer the explicit env var, else `where bash.exe`, else the canonical
REM scoop default.  We want the `<git-root>\usr\bin` that contains
REM `dash.exe` + `rebase.exe`.
set "GIT_BASH_ROOT="
if defined GIT_BASH_INSTALL_ROOT set "GIT_BASH_ROOT=%GIT_BASH_INSTALL_ROOT%"
if "%GIT_BASH_ROOT%"=="" (
  for /f "delims=" %%P in ('where bash.exe 2^>nul') do (
    if "%GIT_BASH_ROOT%"=="" (
      set "BASH_PATH=%%P"
      REM Trim "\usr\bin\bash.exe" from the path; this is brittle if Git
      REM gets repackaged but matches every shipping Git-for-Windows
      REM today (scoop, winget, official installer).
      for %%G in ("!BASH_PATH:\usr\bin\bash.exe=!") do set "GIT_BASH_ROOT=%%~G"
    )
  )
)
if "%GIT_BASH_ROOT%"=="" set "GIT_BASH_ROOT=C:\Users\%USERNAME%\scoop\apps\git\current"

set "DASH=%GIT_BASH_ROOT%\usr\bin\dash.exe"
if not exist "%DASH%" (
  echo FAIL: %DASH% not found.
  echo Set GIT_BASH_INSTALL_ROOT to the Git Bash install dir and re-run.
  REM `endlocal ^& exit /b N` on ONE line, inside a parenthesized block, does
  REM NOT terminate the script on this cmd.exe (verified empirically: the
  REM block's `)` is consumed but execution falls through to the next
  REM statement anyway, with every SETLOCAL'd variable cleared by the
  REM `endlocal` that already ran -- silently defeating every FAIL/abort
  REM path below). `endlocal` and `exit /b` on separate lines does not have
  REM this problem; every exit point in this script uses that form.
  endlocal
  exit /b 2
)

echo Git Bash root: %GIT_BASH_ROOT%
echo dash:          %DASH%
echo.

REM --- Sanity-kill any leftover Cygwin processes -----------------------------
REM Scoped by evidence, not by bare image name: only processes that have a
REM module actually loaded from %GIT_BASH_ROOT%\usr\bin are candidates (see
REM scripts/winfsp-rebaseall-kill-scope.ps1 for why a name-only match is
REM wrong -- agent-harbor-pm issues/2026-10-29-winfsp-rebaseall-taskkills-
REM msys-processes-host-wide.md). A match can still legitimately belong to
REM another concurrent session on this host if it is using this SAME
REM install, so killing it is never silent: it is listed and confirmed
REM first, non-interactively only with the explicit /y flag.
echo Checking for processes with %GIT_BASH_ROOT%\usr\bin DLLs loaded...
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0winfsp-rebaseall-kill-scope.ps1" -GitBashRoot "%GIT_BASH_ROOT%"
set "SCOPE_RC=%errorlevel%"

if "%SCOPE_RC%"=="0" goto :after_kill
if not "%SCOPE_RC%"=="10" (
  echo FAIL: could not determine which processes hold %GIT_BASH_ROOT%\usr\bin DLLs ^(exit %SCOPE_RC%^).
  endlocal
  exit /b 2
)

if /I "%~1"=="/y" goto :do_kill

echo.
echo The process(es) listed above have %GIT_BASH_ROOT%\usr\bin DLLs loaded
echo and must exit before rebaseall can rewrite them. This may be ANOTHER
echo session's shell on this machine using the same Git-Bash install, not
echo just this one's -- killing it is a disruptive, cross-session action.
echo.
set "REBASEALL_CONFIRM="
set /p "REBASEALL_CONFIRM=Kill the process(es) listed above and continue? [y/N] "
if /I not "!REBASEALL_CONFIRM!"=="y" (
  echo.
  echo Aborting: close the listed processes yourself and re-run, or
  echo re-run as `winfsp-rebaseall.bat /y` to confirm non-interactively.
  endlocal
  exit /b 3
)

:do_kill
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0winfsp-rebaseall-kill-scope.ps1" -GitBashRoot "%GIT_BASH_ROOT%" -Force
if errorlevel 1 (
  echo FAIL: could not kill every process holding %GIT_BASH_ROOT%\usr\bin DLLs.
  endlocal
  exit /b 1
)
timeout /T 2 /NOBREAK >nul

:after_kill

echo Current msys-2.0.dll base address:
"%DASH%" -c "/usr/bin/rebase -i /usr/bin/msys-2.0.dll"
echo.

REM --- The actual rebase -----------------------------------------------------
echo Running rebaseall (this takes ~30 s)...
"%DASH%" -c "/usr/bin/rebaseall -v"
if errorlevel 1 (
  echo.
  echo FAIL: rebaseall returned %errorlevel%.
  echo Common cause: another Cygwin process is still alive.  Find it
  echo with `tasklist ^| findstr /I msys` or Process Explorer and
  echo close it, then re-run this script.
  endlocal
  exit /b 1
)

echo.
echo New msys-2.0.dll base address:
"%DASH%" -c "/usr/bin/rebase -i /usr/bin/msys-2.0.dll"
echo.
echo OK: rebaseall completed.  Re-launch bash and re-run the WinFsp
echo bench to confirm Cygwin fork no longer fails on the overlay.
echo Run `just winfsp-rebase-check` for the marker check.
endlocal
exit /b 0
