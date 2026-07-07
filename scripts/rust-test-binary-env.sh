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
  case "$CARGO_TARGET_DIR" in
  /*) target_root="$CARGO_TARGET_DIR" ;;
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
case "${OS:-}${MSYSTEM:-}${OSTYPE:-}" in
*[Ww]indows* | MINGW* | MSYS* | msys* | cygwin* | win32*) exe_suffix=".exe" ;;
esac

exec env \
  "AH_CLI_BINARY=$target_debug/ah$exe_suffix" \
  "CARGO_BIN_EXE_ah=$target_debug/ah$exe_suffix" \
  "CARGO_BIN_EXE_mock-agent=$target_debug/mock-agent$exe_suffix" \
  "LLM_API_PROXY_BIN=$target_debug/llm-api-proxy$exe_suffix" \
  "CARGO_BIN_EXE_llm-api-proxy=$target_debug/llm-api-proxy$exe_suffix" \
  "CARGO_BIN_EXE_ah-access-pointd=$target_debug/ah-access-pointd$exe_suffix" \
  "CARGO_BIN_EXE_ah-fleetctl=$target_debug/ah-fleetctl$exe_suffix" \
  "CARGO_BIN_EXE_ah-followerd=$target_debug/ah-followerd$exe_suffix" \
  "CARGO_BIN_EXE_ah-fs-snapshots-daemon=$target_debug/ah-fs-snapshots-daemon$exe_suffix" \
  "CARGO_BIN_EXE_ah-fs-snapshots-daemonctl=$target_debug/ah-fs-snapshots-daemonctl$exe_suffix" \
  "$@"
