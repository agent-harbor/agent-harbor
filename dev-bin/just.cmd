@echo off
REM Copyright 2026 Schelling Point Labs Inc
REM SPDX-License-Identifier: AGPL-3.0-only

REM Windows mirror of dev-bin/just (the launcher that locates the real just binary).

setlocal

set "SELF_DIR=%~dp0"
set "REAL_JUST="

for /f "delims=" %%G in ('where just.exe 2^>nul') do (
  if not defined REAL_JUST (
    if /I not "%%~dpG"=="%SELF_DIR%" (
      set "REAL_JUST=%%G"
    )
  )
)

if not defined REAL_JUST (
  echo ERROR: could not find real just.exe in PATH 1>&2
  exit /b 127
)

"%REAL_JUST%" %*
exit /b %ERRORLEVEL%
