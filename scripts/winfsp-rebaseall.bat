@echo off
REM Copyright 2026 Schelling Point Labs Inc
REM SPDX-License-Identifier: AGPL-3.0-only
REM
REM Deterministic fix for Cygwin/MSYS2 bash fork failures inside the
REM AgentHarborFS WinFsp overlay sandbox.  Rebases every msys-*.dll in the
REM developer's Git-Bash / MSYS2 install so the runtime's preferred
REM load addresses no longer collide with WinFsp's kernel-side
REM per-IRP allocations.  See:
REM   specs/Public/AgentHarborFS/Cygwin-Binary-Rebasing.md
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
  endlocal ^& exit /b 2
)

echo Git Bash root: %GIT_BASH_ROOT%
echo dash:          %DASH%
echo.

REM --- Sanity-kill any leftover Cygwin processes -----------------------------
echo Killing leftover bash/msys processes (if any)...
taskkill /F /IM bash.exe        >nul 2>&1
taskkill /F /IM mintty.exe      >nul 2>&1
taskkill /F /IM dash.exe        >nul 2>&1
taskkill /F /IM sh.exe          >nul 2>&1
taskkill /F /IM ssh-agent.exe   >nul 2>&1
taskkill /F /IM ssh-pageant.exe >nul 2>&1
timeout /T 2 /NOBREAK >nul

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
  endlocal ^& exit /b 1
)

echo.
echo New msys-2.0.dll base address:
"%DASH%" -c "/usr/bin/rebase -i /usr/bin/msys-2.0.dll"
echo.
echo OK: rebaseall completed.  Re-launch bash and re-run the WinFsp
echo bench to confirm Cygwin fork no longer fails on the overlay.
echo Run `just winfsp-rebase-check` for the marker check.
endlocal ^& exit /b 0
