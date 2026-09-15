@echo off
rem Windows-executable shim for the POSIX `agy` mock in this directory.
rem
rem The mock AntiGravity CLI beside this file is an extension-less Python
rem script with a `#!/usr/bin/env python3` shebang. Windows has no shebang
rem support: `CreateProcess` on such a file fails with ERROR_BAD_EXE_FORMAT
rem (193, "%1 is not a valid Win32 application"), so pointing
rem `AH_ANTIGRAVITY_BINARY` straight at it cannot work. Rust's
rem `std::process::Command` does, however, run `.bat`/`.cmd` programs through
rem `cmd.exe` (the CVE-2024-24576 hardening added that dispatch together with
rem batch-aware argument quoting), so a `.cmd` shim is a program the
rem production launch path can spawn unchanged.
rem See https://blog.rust-lang.org/2024/04/09/cve-2024-24576.html
setlocal
rem Resolve the interpreter off PATH rather than hard-coding a location: the
rem dev shell, the scoop shims and the repo-local venv all provide it under
rem different prefixes. `%%~$PATH:I` is cmd's PATH search for a `for` variable.
set "AGY_MOCK_PYTHON="
for %%I in (python3.exe) do if not "%%~$PATH:I"=="" set "AGY_MOCK_PYTHON=%%~$PATH:I"
if "%AGY_MOCK_PYTHON%"=="" for %%I in (python.exe) do if not "%%~$PATH:I"=="" set "AGY_MOCK_PYTHON=%%~$PATH:I"
if "%AGY_MOCK_PYTHON%"=="" (
    echo agy mock shim: neither python3.exe nor python.exe is on PATH 1>&2
    exit /b 127
)
rem `%~dp0` keeps the sibling script addressable however the shim was invoked.
"%AGY_MOCK_PYTHON%" "%~dp0agy" %*
exit /b %ERRORLEVEL%
