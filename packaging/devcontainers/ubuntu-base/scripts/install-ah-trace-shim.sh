#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC17 — install the command-trace shim binary at the canonical path
# the in-VM `PassthroughRecorder` probes at agent-spawn time.
#
# Background: see specs/Public/Command-Execution-Tracing.md and
# specs/Public/SC8-In-VM-Recording.md §"Failure modes & gaps".
#
# Canonical install paths (these are baked into the recorder's probe
# logic in crates/ah-cli/src/server/in_vm_local_services.rs):
#
#   Linux  : /usr/local/lib/ah-trace-shim.so
#   macOS  : /usr/local/lib/ah-trace-shim.dylib  (used by the Tart base
#            image only; this script is Linux-side)
#
# The recorder activates the shim by setting LD_PRELOAD (Linux) or
# DYLD_INSERT_LIBRARIES (macOS) on the spawned agent's environment.
#
# Source resolution:
#   1. AH_TRACE_SHIM_PATH=<path> overrides; the script copies the file
#      verbatim. This is the production path: the project Dockerfile or
#      `ah vm build` driver passes the freshly built shim in as a build
#      arg.
#   2. Otherwise the script writes a marker at
#      /usr/local/share/ah-mitm/SHIM_MISSING describing the gap so the
#      in-VM recorder can fall back to PTY-only recording with a clean
#      log line (the contract requires PTY-only to still work when the
#      shim is absent — see SC8-In-VM-Recording.md §Failure modes).
#
# This script is intentionally idempotent so the layered Docker build
# can re-run it without churn.

set -euo pipefail

AH_TRACE_SHIM_PATH="${AH_TRACE_SHIM_PATH:-}"
TARGET_DIR_LIB="/usr/local/lib"
TARGET_DIR_MARKER="/usr/local/share/ah-mitm"
TARGET_FILE="${TARGET_DIR_LIB}/ah-trace-shim.so"

mkdir -p "${TARGET_DIR_LIB}" "${TARGET_DIR_MARKER}"

if [[ -n "${AH_TRACE_SHIM_PATH}" && -f "${AH_TRACE_SHIM_PATH}" ]]; then
  echo "[SC17 trace-shim] installing from ${AH_TRACE_SHIM_PATH}"
  install -m 0644 "${AH_TRACE_SHIM_PATH}" "${TARGET_FILE}"
  rm -f "${TARGET_DIR_MARKER}/SHIM_MISSING"
  exit 0
fi

echo "[SC17 trace-shim] no AH_TRACE_SHIM_PATH provided; recording stack will run PTY-only"
cat >"${TARGET_DIR_MARKER}/SHIM_MISSING" <<EOF
The command-trace shim binary was not provided at image build time.

The in-VM PassthroughRecorder will skip the shim observer and emit a
monitoring capability event with tool_boundary_source: session-file.
PTY + LLM-proxy + session-file observers continue to run.

To install the shim, rebuild this image with:
  --build-arg AH_TRACE_SHIM_PATH=/path/to/libah_command_trace_shim.so

Spec: specs/Public/Command-Execution-Tracing.md
EOF
