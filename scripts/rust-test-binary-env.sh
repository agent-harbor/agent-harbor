#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Inject paths for workspace binaries that integration tests spawn directly.
#
# Cargo only sets CARGO_BIN_EXE_<name> automatically for binary targets in the
# package currently under test. Several ah-cli integration tests intentionally
# exercise thin wrapper binaries from sibling packages as part of the public
# CLI contract. The test recipes build those binaries ahead of time; this
# wrapper makes their paths visible to assert_cmd and to bespoke helpers.

set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "usage: $0 <command> [args...]" >&2
  exit 64
fi

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  # Absolute-path detection has to cover Unix (`/...`) and Windows
  # (`X:\...` or `X:/...`), plus MSYS-mangled Unix-style Windows paths
  # (`/c/...`). Otherwise a Windows absolute CARGO_TARGET_DIR looks
  # relative and gets doubled onto the repo root
  # (`D:\ah\...\C:\Users\...`).
  case "$CARGO_TARGET_DIR" in
  /* | [A-Za-z]:[/\\]*) target_root="$CARGO_TARGET_DIR" ;;
  *) target_root="$repo_root/$CARGO_TARGET_DIR" ;;
  esac
else
  target_root="$repo_root/target"
fi
target_debug="$target_root/debug"

# Windows binaries need the `.exe` suffix. Cargo emits them that way, and
# the shared workspace_binaries resolver validates that CARGO_BIN_EXE_<name>
# points at an executable file — a bare `ah` path fails
# `is_executable_file(...)` and every acp-client-runs-scenario test that
# needs `ah`/`llm-api-proxy`/etc. fails with "resolve workspace ah binary".
exe_suffix=""
is_windows=0
case "${OS:-}${MSYSTEM:-}${OSTYPE:-}" in
*[Ww]indows* | MINGW* | MSYS* | msys* | cygwin* | win32*)
  exe_suffix=".exe"
  is_windows=1
  ;;
esac

# Under MSYS / Git Bash `pwd` yields POSIX-style paths (`/d/ah/...`) that
# Rust processes (and Cargo test helpers) cannot resolve back to a real
# file — they expect Windows-native paths (`D:\ah\...`). Convert once here
# so every `CARGO_BIN_EXE_*` line below carries a natively resolvable
# path. `cygpath -w` ships with both MSYS and Cygwin. We ensure the
# suffix is composed after conversion so the trailing `.exe` component
# uses the same `\` separator as the rest of the Windows-native path.
if [[ "$is_windows" -eq 1 ]] && command -v cygpath >/dev/null 2>&1; then
  target_debug=$(cygpath -w "$target_debug")
  sep='\'
else
  sep='/'
fi

# The tests build and drive their own Git repositories, so they must not
# inherit the variables that point Git at some *other* repository (git(1),
# "The Git Repository": https://git-scm.com/docs/git#_the_git_repository).
# A Git hook exports GIT_DIR (and GIT_INDEX_FILE in pre-commit) and a
# `git bisect run` script inherits its caller's environment; a fixture's
# `git init` in a temporary directory then re-initializes the exported
# repository — a bisect of this checkout set `core.bare=true` in its
# `.git/config` that way. The shared fixtures in `ah_repo::test_helpers`
# remove them per command too; this covers every other test that runs Git.
exec env \
  -u GIT_DIR \
  -u GIT_WORK_TREE \
  -u GIT_INDEX_FILE \
  -u GIT_OBJECT_DIRECTORY \
  -u GIT_ALTERNATE_OBJECT_DIRECTORIES \
  -u GIT_COMMON_DIR \
  -u GIT_NAMESPACE \
  -u GIT_CEILING_DIRECTORIES \
  "AH_CLI_BINARY=${target_debug}${sep}ah${exe_suffix}" \
  "CARGO_BIN_EXE_ah=${target_debug}${sep}ah${exe_suffix}" \
  "CARGO_BIN_EXE_mock-agent=${target_debug}${sep}mock-agent${exe_suffix}" \
  "CARGO_BIN_EXE_extensions_fixture_mcp=${target_debug}${sep}extensions_fixture_mcp${exe_suffix}" \
  "LLM_API_PROXY_BIN=${target_debug}${sep}llm-api-proxy${exe_suffix}" \
  "CARGO_BIN_EXE_llm-api-proxy=${target_debug}${sep}llm-api-proxy${exe_suffix}" \
  "CARGO_BIN_EXE_ah-access-pointd=${target_debug}${sep}ah-access-pointd${exe_suffix}" \
  "CARGO_BIN_EXE_ah-fleetctl=${target_debug}${sep}ah-fleetctl${exe_suffix}" \
  "CARGO_BIN_EXE_ah-followerd=${target_debug}${sep}ah-followerd${exe_suffix}" \
  "CARGO_BIN_EXE_ah-fs-snapshots-daemon=${target_debug}${sep}ah-fs-snapshots-daemon${exe_suffix}" \
  "CARGO_BIN_EXE_ah-fs-snapshots-daemonctl=${target_debug}${sep}ah-fs-snapshots-daemonctl${exe_suffix}" \
  "$@"
