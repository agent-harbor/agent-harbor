@echo off
REM Copyright 2026 Schelling Point Labs Inc
REM SPDX-License-Identifier: AGPL-3.0-only

REM Windows mirror of dev-bin/cargo (the bash shim that blocks direct
REM `cargo test` invocations outside the resource-isolation wrapper).
REM
REM Interception model on Windows:
REM
REM   cmd.exe / PowerShell / Git Bash search PATH on the bare name `cargo`,
REM   consulting PATHEXT so .CMD wins over .EXE when both are present and
REM   `dev-bin` precedes `$CARGO_HOME\bin`. Native Win32 CreateProcess does
REM   NOT consult PATHEXT, so rustup / IDEs / build scripts that exec
REM   "cargo" directly keep hitting cargo.exe. That asymmetry is intentional:
REM   it catches interactive misuse without breaking production tooling.
REM
REM Allowed: `cargo build`, `cargo run`, `cargo clean`, anything that is not
REM `cargo test` (or its `t` alias).
REM
REM Blocked: `cargo test ...`  — bypasses scripts/run-test-suite.sh (resource
REM guard, worktree-derived TMUX_TEST_SOCKET, build-rust-test-binaries
REM prebuild). Use `just test-rust` instead.
REM
REM Bypass: set AH_TEST_RESOURCE_GUARD=1 (what scripts/run-test-suite.sh
REM exports for its inner invocations).

setlocal

REM Resolve the real cargo. `where cargo.exe` only finds .EXE matches because
REM the explicit extension overrides PATHEXT — our `cargo.cmd` is never a hit.
set "REAL_CARGO="
for /f "delims=" %%G in ('where cargo.exe 2^>nul') do (
  if not defined REAL_CARGO set "REAL_CARGO=%%G"
)

if not defined REAL_CARGO (
  echo ERROR: could not find real cargo.exe in PATH 1>&2
  exit /b 127
)

REM Intercept `cargo test` (and `cargo t` shorthand).
if /I "%~1"=="test" goto :block
if /I "%~1"=="t"    goto :block
goto :forward

:block
if "%AH_TEST_RESOURCE_GUARD%"=="1" goto :forward
echo. 1>&2
echo ========================================================================== 1>&2
echo ERROR: `cargo test` is disabled in this dev shell 1>&2
echo. 1>&2
echo   Use `cargo nextest run` through the resource-isolation wrapper: 1>&2
echo. 1>&2
echo     just test-rust                    ^# full test suite 1>&2
echo     just test-rust-package ^<pkg^>      ^# single package 1>&2
echo     just test-rust-single ^<filter^>    ^# single test 1>&2
echo. 1>&2
echo   To bypass (at your own risk): 1>&2
echo     set AH_TEST_RESOURCE_GUARD=1 ^&^& cargo test ... 1>&2
echo ========================================================================== 1>&2
echo. 1>&2
exit /b 1

:forward
"%REAL_CARGO%" %*
exit /b %ERRORLEVEL%
