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
REM Also makes `cargo <external subcommand>` resolve through PATH rather than
REM `%CARGO_HOME%\bin` first; see the block after the cargo.exe lookup.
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

REM Make cargo's external-subcommand lookup follow PATH. `cargo clippy`,
REM `cargo fmt`, `cargo nextest` and `cargo sort` run the first
REM `cargo-<name>.exe` cargo finds, and cargo searches `%CARGO_HOME%\bin`
REM BEFORE PATH unless PATH already holds that exact directory. With a rustup
REM install beside this environment that directory holds rustup proxies for
REM its DEFAULT toolchain, so `cargo clippy` silently ran a newer clippy than
REM the pinned one. Appending the exact spelling LAST lets PATH order decide.
REM The full rationale, with links to cargo's `search_directories`, is in the
REM bash twin, dev-bin/cargo.
REM
REM The home is resolved the way cargo's `home` crate does it: CARGO_HOME, else
REM %USERPROFILE%\.cargo. The membership test compares with a case-SENSITIVE
REM `if ==`, like cargo's own path equality, so a near-miss spelling is
REM appended rather than wrongly treated as already present.
set "AH_CARGO_HOME_BIN=%USERPROFILE%\.cargo\bin"
if defined CARGO_HOME set "AH_CARGO_HOME_BIN=%CARGO_HOME%\bin"
set "AH_CARGO_HOME_BIN_ON_PATH="
for %%D in ("%PATH:;=" "%") do if "%%~D"=="%AH_CARGO_HOME_BIN%" set "AH_CARGO_HOME_BIN_ON_PATH=1"
if not defined AH_CARGO_HOME_BIN_ON_PATH set "PATH=%PATH%;%AH_CARGO_HOME_BIN%"
set "AH_CARGO_HOME_BIN_ON_PATH="
set "AH_CARGO_HOME_BIN="

REM Intercept `cargo test` (and `cargo t` shorthand), wherever the subcommand
REM stands: after a `+toolchain` selector and after cargo's global options
REM (`cargo +nightly test`, `cargo -q test`), as in the bash twin. cmd.exe also
REM splits `--color=always` at the `=`; the value then follows as the next
REM word, which the value-skip below consumes.
call :ah_subcommand %*
if /I "%AH_CARGO_SUBCOMMAND%"=="test" goto :block
if /I "%AH_CARGO_SUBCOMMAND%"=="t"    goto :block
goto :forward

:ah_subcommand
set "AH_CARGO_SUBCOMMAND="
:ah_subcommand_next
if "%~1"=="" exit /b 0
set "AH_CARGO_WORD=%~1"
if "%AH_CARGO_WORD%"=="--color"   goto :ah_subcommand_skip_value
if "%AH_CARGO_WORD%"=="--config"  goto :ah_subcommand_skip_value
if "%AH_CARGO_WORD%"=="-C"        goto :ah_subcommand_skip_value
if "%AH_CARGO_WORD%"=="-Z"        goto :ah_subcommand_skip_value
if "%AH_CARGO_WORD%"=="--explain" goto :ah_subcommand_skip_value
if "%AH_CARGO_WORD:~0,1%"=="+" goto :ah_subcommand_skip
if "%AH_CARGO_WORD:~0,1%"=="-" goto :ah_subcommand_skip
set "AH_CARGO_SUBCOMMAND=%AH_CARGO_WORD%"
exit /b 0
:ah_subcommand_skip_value
shift
:ah_subcommand_skip
shift
goto :ah_subcommand_next

:block
REM A test run selects the checkout's test snapshots daemon itself; the dev
REM env does not (specs/FS-Snapshots/FS-Snapshots-Overview.md, "Development
REM Mode"). `cargo test` runs no nextest setup script, so an admitted one
REM selects it here.
if "%AH_TEST_RESOURCE_GUARD%"=="1" (
  set "AH_DEV_MODE=1"
  goto :forward
)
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
