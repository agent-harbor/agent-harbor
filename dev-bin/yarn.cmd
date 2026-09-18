@echo off
REM Copyright 2026 Schelling Point Labs Inc
REM SPDX-License-Identifier: AGPL-3.0-only

REM Windows mirror of dev-bin/yarn. See that file for why the yarn release is
REM vendored in-repo and dispatched through a shim instead of being
REM materialised by Corepack at environment setup.

setlocal
set "REPO_ROOT=%~dp0.."
set "AH_YARN_RELEASE=%REPO_ROOT%\.yarn\releases\yarn-4.13.0.cjs"

if not exist "%AH_YARN_RELEASE%" (
  echo dev-bin/yarn.cmd: missing %AH_YARN_RELEASE% 1>&2
  echo   The pinned yarn release is vendored in this repository; restore it 1>&2
  echo   with "git checkout -- .yarn/releases". 1>&2
  exit /b 127
)

node "%AH_YARN_RELEASE%" %*
