#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Install the AgentHarborFS interpose preload shim at the canonical Linux path used
# by `ah` when launching agentharborfs-interpose sessions.

set -euo pipefail

AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH="${AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH:-}"
TARGET_DIR_LIB="/usr/local/lib"
TARGET_DIR_MARKER="/usr/local/share/agentharborfs"
TARGET_FILE="${TARGET_DIR_LIB}/libagentharborfs_interpose_shim.so"

mkdir -p "${TARGET_DIR_LIB}" "${TARGET_DIR_MARKER}"

if [[ -n "${AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH}" && -f "${AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH}" ]]; then
  echo "[SC31 agentharborfs-interpose-shim] installing from ${AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH}"
  install -m 0644 "${AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH}" "${TARGET_FILE}"
  rm -f "${TARGET_DIR_MARKER}/INTERPOSE_SHIM_MISSING"
  exit 0
fi

echo "[SC31 agentharborfs-interpose-shim] no AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH provided"
cat >"${TARGET_DIR_MARKER}/INTERPOSE_SHIM_MISSING" <<EOF
The AgentHarborFS interpose shim was not provided at image build time.

AgentHarborFS daemon-backed sessions can still start, but Linux LD_PRELOAD path
interposition will be unavailable until this image is rebuilt with:
  --build-arg AH_AGENTHARBORFS_INTERPOSE_SHIM_PATH=/path/to/libagentharborfs_interpose_shim.so

Spec: specs/Public/AgentHarborFS.md
EOF
