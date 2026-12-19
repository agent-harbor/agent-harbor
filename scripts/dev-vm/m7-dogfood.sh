#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M7 dogfood: Interpose mode_t fix.
#
# This script is the operator-facing entry point for milestone M7 of
# specs/Dev-VM-Sessions.md ("Path forward" step 7). It runs
# Claude Code inside the dev VM, tasking it with diagnosing and fixing
# the Interpose mode_t reading bug that CV1-AWS research identified as
# the largest single failure cluster (52 tests) in the Mac AgentHarborFS
# Sandbox suite — see docs/archive/milestone-status/2026-03-11-Mac-AgentHarborFS-Sandbox-Tests.md and
# crates/agentharborfs-interpose-shim/src/unix/mod.rs.
#
# IMPORTANT — what this script is NOT:
#   * It is NOT autonomous. The M6 smoke procedure
#     (specs/Dev-VM-Sessions.smoke-procedure.md) MUST have been
#     completed manually first. That procedure requires:
#       - macOS FSKit dev-mode-on (csrutil + reboot)
#       - The `ah-test-runner-macos` Tart VM provisioned via
#         scripts/dev-vm/prepare.sh Stages 1+2.
#       - Real Claude Code OAuth credentials at
#         ~/.claude/.credentials.json on the host.
#   * It does NOT run by itself in CI. Each prerequisite check below
#     fails fast with an actionable hint if the operator has skipped a
#     prep step.
#
# What it DOES do:
#   1. Validate that every external prereq is in place (Tart VM, FSKit
#      dev-mode, credentials, host daemon up).
#   2. Compose the EXACT dogfood prompt that Claude Code receives. The
#      prompt is reproduced verbatim in
#      crates/ah-cli/tests/agent_start_vm_dogfood_dry_run.rs so the
#      automated dry-run test catches accidental edits in either side.
#   3. Invoke `ah agent start` with the dev-VM sandbox + Tart
#      orchestrator + Claude Code agent.
#   4. After the agent exits, copy the AHR file from the VM to the
#      host's session-view path (a redundant safety net — the M3/M4
#      streaming pipeline should have already mirrored it).
#   5. Print the `ah session view <id>` command for the operator.
#
# Usage:
#   ./scripts/dev-vm/m7-dogfood.sh
#
# Environment overrides:
#   AH_M7_VM_NAME       — Tart VM to use (default: ah-test-runner-macos)
#   AH_M7_SSH_KEY       — SSH identity file (default: ~/.ssh/ah-test-vm)
#   AH_M7_DRY_RUN       — when set to 1, print the planned `ah agent
#                         start` invocation and the dogfood prompt
#                         WITHOUT actually invoking the agent. Useful
#                         for double-checking the prompt before burning
#                         OAuth tokens / API budget.
#   AH_DAEMON_URL       — pre-set host-daemon URL; bypasses
#                         `ah daemon port` discovery.

set -Eeuo pipefail

# ---------------------------------------------------------------------------
# Tunables — keep in sync with M6 smoke procedure defaults.
# ---------------------------------------------------------------------------
VM_NAME="${AH_M7_VM_NAME:-ah-test-runner-macos}"
SSH_KEY="${AH_M7_SSH_KEY:-$HOME/.ssh/ah-test-vm}"
DRY_RUN="${AH_M7_DRY_RUN:-0}"

# The host-side cache root the dashboard reads from.
HOST_SESSIONS_DIR="$HOME/Library/Caches/agent-harbor/sessions"

# Where the in-VM agent writes its AHR before the host daemon picks it
# up (matches `~/Library/Caches/agent-harbor/sessions/<id>/events.ahr`
# on the VM's filesystem).
GUEST_SESSIONS_DIR='$HOME/Library/Caches/agent-harbor/sessions'

# ---------------------------------------------------------------------------
# The EXACT dogfood prompt.
#
# CONTRACT: this string is kept in lock-step with the const in
# crates/ah-cli/tests/agent_start_vm_dogfood_dry_run.rs::DOGFOOD_PROMPT.
# The test `dogfood_prompt_matches_script` reads THIS file and asserts
# the const equals the value of $DOGFOOD_PROMPT extracted between the
# two markers below. Do not reflow the marker lines.
#
# Why this exact text:
#   * Names BOTH spec + source file so the agent reads context first.
#   * Pins the failing test name (test_basic_open::case_1_interpose) so
#     "green" is a verifiable, deterministic gate.
#   * Cites the CV1-AWS research finding (mode_t is u16 on macOS, the
#     caller passes 0o644 as a C variadic int — observed slot is 0o104).
#   * Points at the variadic-ABI source of truth (stackable_hooks) so
#     the agent doesn't guess at the calling convention.
#   * Names the most likely fix shape (c_int parameter type) without
#     mandating it — leaves room for the agent to discover a better
#     option (e.g. promoting via va_arg explicitly).
#   * Demands the fix land on a NEW branch so the human reviewer has a
#     clean diff to inspect before merging.
# ---------------------------------------------------------------------------
read -r -d '' DOGFOOD_PROMPT <<'EOF_DOGFOOD_PROMPT_BEGIN' || true
You are working inside the agent-harbor repo at ~/agent-harbor on the
ah-test-runner-macos dev VM. Your task is to diagnose and fix a bug
that causes test_basic_open::case_1_interpose to fail under
crates/agentharborfs (the largest failure cluster in CV1-AWS research, 52
tests).

Required reading before you touch any code:

1. specs/Dev-VM-Sessions.md — explains the host-daemon-driven
   session you are running inside.
2. crates/agentharborfs-interpose-shim/src/unix/mod.rs — the shim that
   defines the variadic open/openat/openat64/creat hooks.
3. The variadic ABI documentation in the stackable_hooks crate (under
   third_party/ or vendor/, depending on how it landed). On
   darwin-aarch64 the System V AAPCS variadic-int slot is 32 bits, but
   our hook today reads `mode_t` (u16 on macOS) which yields the wrong
   value when callers pass `open(path, O_CREAT, 0o644)`.

The observed symptom: the caller passes mode=0o644 (octal 644) but the
hook's `mode_t` (a 16-bit type on macOS) receives 0o104 instead. This
is the textbook variadic-promotion bug — `int` arguments to variadic
functions are passed in `int`-sized slots regardless of the declared
parameter type.

Steps:

1. Read the three files above and confirm the failure mode by running
   `cargo nextest run -p agentharborfs --test shared_fs_tests
   test_basic_open::case_1_interpose` once before changing anything.
2. Cross-reference stackable_hooks's variadic-ABI handling so your fix
   matches the framework's contract.
3. Apply the fix. The most likely shape is changing the hook
   signatures (`my_open`, `my_open64`, `my_openat`, `my_openat64`,
   `my_creat`) from `mode: mode_t` to `mode: c_int`, with an explicit
   `as mode_t` narrowing inside the body when forwarding to the real
   syscall. If you discover a more correct fix, take it and explain
   why in the commit message.
4. Re-run the targeted test until it is green:
   `cargo nextest run -p agentharborfs --test shared_fs_tests
   test_basic_open::case_1_interpose`
5. Create a new branch `m7-dogfood-interpose-mode-t-fix` and commit
   the fix with a message that:
     - names the variadic-ABI root cause,
     - cites CV1-AWS as the source of the diagnosis,
     - lists the hook signatures that changed.

Do NOT push. Do NOT rebase onto main. A human reviewer will inspect
the commit before merging.
EOF_DOGFOOD_PROMPT_BEGIN

# ---------------------------------------------------------------------------
# Helpers.
# ---------------------------------------------------------------------------

log() { printf '\033[1;36m[m7-dogfood]\033[0m %s\n' "$*" >&2; }
warn() { printf '\033[1;33m[m7-dogfood] WARN:\033[0m %s\n' "$*" >&2; }
die() {
  printf '\033[1;31m[m7-dogfood] FATAL:\033[0m %s\n' "$*" >&2
  exit 1
}

# ---------------------------------------------------------------------------
# Step 1 — Prereq validation.
# ---------------------------------------------------------------------------
# Each check is a hard gate. The script never proceeds with a missing
# prereq because the cost of a half-configured run (burned OAuth
# tokens, corrupt AHR state, partial commits inside the VM) is high.

log "Step 1/5 — validating external prereqs"

# 1a. Tart binary on $PATH.
if ! command -v tart >/dev/null 2>&1; then
  die "tart not found on PATH. Install via: brew install cirruslabs/cli/tart"
fi

# 1b. Named VM exists.
if ! tart list --format json 2>/dev/null | grep -q "\"name\":\"${VM_NAME}\""; then
  die "Tart VM '${VM_NAME}' not found. Run scripts/dev-vm/prepare.sh first (M6 smoke procedure step 1)."
fi

# 1c. Named VM is running. Tart cannot hot-mount, so we cannot start
#     it from this script — recreating it would defeat the M6 prep
#     work. Bail and let the operator decide.
VM_STATE=$(tart list --format json 2>/dev/null | python3 -c "
import json, sys
for vm in json.load(sys.stdin):
    if vm.get('Name') == '${VM_NAME}':
        print(vm.get('State', 'unknown'))
        break
" 2>/dev/null || echo unknown)
if [[ "$VM_STATE" != "running" ]]; then
  die "Tart VM '${VM_NAME}' state is '${VM_STATE}', expected 'running'. Start it via: tart run ${VM_NAME} --no-graphics &"
fi

# 1d. FSKit dev-mode on (probe via systemextensionsctl).
#     The flag lives in the host's SIP-protected NVRAM; if it's off,
#     the in-VM AgentHarborFSKit extension will refuse to load and the
#     agentharborfs tests will all fail with "fsmodule not registered".
if ! systemextensionsctl developer 2>&1 | grep -qi "developer mode is on"; then
  die "FSKit dev-mode is OFF on the host. The Tart guest inherits this; the agentharborfs tests will not run. Enable per specs/Dev-VM-Sessions.smoke-procedure.md §Prerequisites (requires csrutil + reboot)."
fi

# 1e. Claude Code OAuth credentials present at the standard
#     ah-agents path on the host. The M5 credential-mount manifest
#     will project them into the VM at $HOME/.claude/.
if [[ ! -f "$HOME/.claude/.credentials.json" ]]; then
  die "Claude Code OAuth credentials missing at ~/.claude/.credentials.json. Run 'claude auth login' on the host first."
fi

# 1f. Host AH daemon up + reachable.
#     `ah daemon port` exits 0 with the port on stdout when the
#     daemon is up; on cold start it auto-spawns one. We capture the
#     port for the optional DRY_RUN echo at the end.
if ! AH_DAEMON_PORT=$(ah daemon port 2>/dev/null); then
  die "ah daemon port failed. Check 'ah daemon status' and 'tail -F ~/Library/Logs/agent-harbor/ah-daemon.log'."
fi
log "host AH daemon REST port: ${AH_DAEMON_PORT}"

# 1g. SSH identity file readable.
if [[ ! -r "$SSH_KEY" ]]; then
  die "SSH identity file '$SSH_KEY' is not readable. Override with AH_M7_SSH_KEY=<path>."
fi

log "all prereqs satisfied"

# ---------------------------------------------------------------------------
# Step 2 — Compose & echo the dogfood prompt for operator review.
# ---------------------------------------------------------------------------
# We deliberately echo the prompt every run so the operator sees what
# the agent will be asked, in case the script has drifted from
# expectations. The prompt is non-trivial (multi-paragraph,
# multi-step) so a silent invocation is too easy to mis-execute.

log "Step 2/5 — dogfood prompt"
printf '\n'
printf -- '--- BEGIN DOGFOOD PROMPT ---\n'
printf '%s\n' "$DOGFOOD_PROMPT"
printf -- '--- END DOGFOOD PROMPT ---\n'
printf '\n'

# ---------------------------------------------------------------------------
# Step 3 — Invoke `ah agent start` (or print the plan in DRY_RUN mode).
# ---------------------------------------------------------------------------
# The flags below match the M6 smoke procedure exactly, with `--agent
# claude-code` swapped in. We do NOT pass `--no-record` here — the
# whole point of the dogfood is to produce a populated AHR file for
# the human reviewer to inspect via `ah session view`.

AH_ARGS=(
  agent start
  --sandbox
  --sandbox-type vm
  --vm-orchestrator tart
  --vm-name "$VM_NAME"
  --agent claude-code
  --prompt "$DOGFOOD_PROMPT"
)

log "Step 3/5 — invoking ah agent start"
printf '\n  $ ah'
printf ' %q' "${AH_ARGS[@]}"
printf '\n\n'

if [[ "$DRY_RUN" == "1" ]]; then
  warn "AH_M7_DRY_RUN=1 — skipping actual invocation. Re-run without AH_M7_DRY_RUN to execute."
  exit 0
fi

# Hand stdin/stdout to the agent so the operator can see Claude
# Code's TUI in real time. The agent's exit status is propagated; a
# non-zero status here means the in-VM `ah agent start` failed (NOT
# that the agent's task failed — that is a `git log` inspection on
# the VM side).
if ! ah "${AH_ARGS[@]}"; then
  die "ah agent start exited non-zero. See ~/Library/Logs/agent-harbor/ah-daemon.log for details."
fi

# ---------------------------------------------------------------------------
# Step 4 — Mirror the AHR file from the VM to the host's session
#         cache (defensive — the streaming pipeline should already
#         have done this).
# ---------------------------------------------------------------------------
# We don't know the session id until the run completes. Strategy:
# the most recently mtime-touched session directory under
# $HOST_SESSIONS_DIR after the agent exits is ours. (If concurrent
# sessions are flying this gets wrong; that's acceptable for a manual
# dogfood scenario — the operator can also pass a known session id
# via the dashboard.)

log "Step 4/5 — locating session id + verifying AHR"

if [[ ! -d "$HOST_SESSIONS_DIR" ]]; then
  warn "Host sessions dir '$HOST_SESSIONS_DIR' does not exist. The streaming pipeline (M3) may not have produced any records."
  exit 0
fi

SESSION_ID=$(ls -1t "$HOST_SESSIONS_DIR" 2>/dev/null | head -1)
if [[ -z "$SESSION_ID" ]]; then
  warn "No sessions found under '$HOST_SESSIONS_DIR'. M3 streaming endpoints may not be wired."
  exit 0
fi
log "newest session id: $SESSION_ID"

HOST_AHR="$HOST_SESSIONS_DIR/$SESSION_ID/events.ahr"
if [[ ! -s "$HOST_AHR" ]]; then
  # Fallback: scp the AHR from the VM directly.
  VM_IP=$(tart ip "$VM_NAME" 2>/dev/null || echo "")
  if [[ -z "$VM_IP" ]]; then
    warn "events.ahr is missing or empty on the host AND we could not resolve the VM's IP. Inspect 'tail -F ~/Library/Logs/agent-harbor/ah-daemon.log' for streaming errors."
  else
    log "events.ahr empty on host — falling back to scp from VM"
    mkdir -p "$HOST_SESSIONS_DIR/$SESSION_ID"
    # The guest path is computed at agent runtime; we try the same
    # location the host uses.
    scp -i "$SSH_KEY" \
      -o StrictHostKeyChecking=no \
      -o UserKnownHostsFile=/dev/null \
      "admin@${VM_IP}:Library/Caches/agent-harbor/sessions/${SESSION_ID}/events.ahr" \
      "$HOST_AHR" ||
      warn "scp fallback failed — the agent may not have produced an AHR record under that session id"
  fi
fi

# ---------------------------------------------------------------------------
# Step 5 — Print the dashboard command for the operator.
# ---------------------------------------------------------------------------

log "Step 5/5 — operator next steps"

cat <<EOF_NEXT_STEPS

  Inspect the agent's full trajectory in the dashboard:

      ah session view ${SESSION_ID}

  Or replay the raw AHR records:

      ah session inspect --raw "${HOST_AHR}" | head -50

  To verify the fix landed on the VM side (it should be on branch
  m7-dogfood-interpose-mode-t-fix per the prompt):

      ssh -i ${SSH_KEY} admin@\$(tart ip ${VM_NAME}) \\
        'cd ~/agent-harbor && git log --oneline -5 m7-dogfood-interpose-mode-t-fix'

  And re-run the targeted test on the host (after pulling the
  branch over) to confirm it passes outside the agent loop:

      cargo nextest run -p agentharborfs --test shared_fs_tests \\
        test_basic_open::case_1_interpose

  A human reviewer MUST inspect the diff before merging.

EOF_NEXT_STEPS
