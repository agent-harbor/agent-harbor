#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 scenario: devcontainer-direct
# Verifies the SC10 path stays alive — the unified
# `vm-sessions/launch` continues to route `--sandbox-type
# devcontainer` to the in-host devcontainer launcher (no remote
# orchestration; runs entirely on ah-host).
#
# This is the SC10 in-process test pattern lifted into the Incus
# substrate so SC15's "everything works end-to-end" claim isn't
# limited to the cloud-cluster lanes.
#
# No `--vm-orchestrator` here: that flag is only read by the VM
# executor, so passing it with `--sandbox-type devcontainer` is now
# refused as an unhonourable execution-target request.

SC15_SCENARIO_NAME="devcontainer-direct"
SCENARIO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
source "$SCENARIO_DIR/lib.sh"

scenario_assert_instance_up ah-host

# The devcontainer path needs docker on the ah-host instance.
# `common.nix` doesn't enable docker; for this scenario we add it
# via `incus config set ... raw.lxc=...`, but if the docker daemon
# isn't running we SKIP rather than fail.
if ! INCUS_PROJECT="$PROJECT" incus exec ah-host -- sh -c 'command -v docker >/dev/null && docker info >/dev/null 2>&1'; then
  scenario_log "SKIP — docker daemon not available on ah-host"
  exit 77
fi

scenario_log "launching session via devcontainer adapter"
status_json="$(INCUS_PROJECT="$PROJECT" incus exec ah-host -- \
  "$AH_BIN" codex \
  --sandbox-type devcontainer \
  "say hello and exit" \
  --output-format json 2>&1)" || true

scenario_assert_status_agent_exited "$status_json"
scenario_assert_ahr_landed ah-host

scenario_log "PASS"
