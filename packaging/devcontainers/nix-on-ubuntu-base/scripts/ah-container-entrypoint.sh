#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 ah-container-entrypoint.sh — baked into the Layer-2
# `agent-harbor-nix-base` image so downstream layers (agents-base,
# project) don't have to redeclare it.
#
# This is the in-container PID-1 child under tini. Its job:
#   1. If `AH_BOOTSTRAP_PAYLOAD_BASE64` is set, run
#      `ah server bootstrap-from-carrier` once (idempotent).
#   2. If `ah server enrollment-agent` is available and the operator
#      did NOT pass an explicit CMD, exec it as the long-lived
#      in-container daemon.
#   3. Otherwise exec whatever CMD was passed (e.g. `bash -l` for
#      interactive `devcontainer exec`).
#
# This mirrors the substance of
# `scripts/dev-vm/stages/devcontainer-install-ah-daemon.sh` but is
# baked at build time so projects building on top of nix-base don't
# need to repeat the install.

set -euo pipefail

# Phase 1: SC10 carrier bootstrap. A missing `ah` binary (which
# happens when no Layer-3 has copied it in yet) is not fatal for plain
# interactive shells; malformed carriers still fail once `ah` exists.
if [[ -n "${AH_BOOTSTRAP_PAYLOAD_BASE64:-}" ]] && command -v ah >/dev/null 2>&1; then
  ah server bootstrap-from-carrier --allow-missing-carrier
fi

# SC31: fork the in-VM AgentHarborFS control-plane daemon if the image
# bake installed it. The dispatcher (`InVmLocalServices::
# execute_agent`) reads `AGENTHARBORFS_INTERPOSE_SOCKET` to find the
# control socket; when the daemon is absent the dispatcher falls
# back to its existing git-backed branch path.
if command -v agentharborfs-daemon >/dev/null 2>&1; then
  mkdir -p /var/lib/agentharborfs-daemon/backstore 2>/dev/null || true
  export AGENTHARBORFS_INTERPOSE_SOCKET=/var/lib/agentharborfs-daemon/agentharborfs.sock
  rm -f "$AGENTHARBORFS_INTERPOSE_SOCKET" 2>/dev/null || true
  agentharborfs-daemon "$AGENTHARBORFS_INTERPOSE_SOCKET" \
    --backstore-mode HostFs \
    --backstore-root /var/lib/agentharborfs-daemon/backstore \
    >/var/log/agentharborfs-daemon.log 2>&1 &
fi

# Phase 2: dispatch.
if [[ $# -gt 0 ]]; then
  # Operator passed a CMD (interactive shell, `devcontainer exec`, etc.).
  exec "$@"
fi

# No CMD — start the enrollment-agent if available. Otherwise drop
# into a login shell so the container doesn't immediately exit (this
# preserves the "open a shell to debug" workflow when an operator
# `docker run -it` against the image without a CMD).
if command -v ah >/dev/null 2>&1 && ah server enrollment-agent --help >/dev/null 2>&1; then
  exec ah server enrollment-agent --idle-shutdown never
fi

exec bash -l
