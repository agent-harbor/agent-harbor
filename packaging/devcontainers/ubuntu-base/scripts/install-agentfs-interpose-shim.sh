#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Install the AgentFS interpose preload shim at the canonical Linux path used
# by `ah` when launching agentfs-interpose sessions.

set -euo pipefail

AH_AGENTFS_INTERPOSE_SHIM_PATH="${AH_AGENTFS_INTERPOSE_SHIM_PATH:-}"
TARGET_DIR_LIB="/usr/local/lib"
TARGET_DIR_MARKER="/usr/local/share/agentfs"
TARGET_FILE="${TARGET_DIR_LIB}/libagentfs_interpose_shim.so"

mkdir -p "${TARGET_DIR_LIB}" "${TARGET_DIR_MARKER}"

if [[ -n "${AH_AGENTFS_INTERPOSE_SHIM_PATH}" && -f "${AH_AGENTFS_INTERPOSE_SHIM_PATH}" ]]; then
  echo "[SC31 agentfs-interpose-shim] installing from ${AH_AGENTFS_INTERPOSE_SHIM_PATH}"
  install -m 0644 "${AH_AGENTFS_INTERPOSE_SHIM_PATH}" "${TARGET_FILE}"
  rm -f "${TARGET_DIR_MARKER}/INTERPOSE_SHIM_MISSING"
  exit 0
fi

echo "[SC31 agentfs-interpose-shim] no AH_AGENTFS_INTERPOSE_SHIM_PATH provided"
cat >"${TARGET_DIR_MARKER}/INTERPOSE_SHIM_MISSING" <<EOF
The AgentFS interpose shim was not provided at image build time.

AgentFS daemon-backed sessions can still start, but Linux LD_PRELOAD path
interposition will be unavailable until this image is rebuilt with:
  --build-arg AH_AGENTFS_INTERPOSE_SHIM_PATH=/path/to/libagentfs_interpose_shim.so

Spec: specs/Public/AgentFS.md
EOF
