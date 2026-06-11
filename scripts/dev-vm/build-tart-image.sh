#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# LR3 deliverable: build a Tart-formatted dev image carrying the new
# in-image services so the LR3+LR4 vm-sessions flow can boot a fresh VM
# end-to-end.
#
# Spec: specs/Public/Legacy-Retirement-Integration.plan.org §LR3
#
# What it does (when run for real on a Mac with Tart + sudo):
#   1. Clone a fresh macOS Tahoe base into the working image name.
#   2. Boot once with SSH; install the AH binary into /usr/local/bin/ah.
#   3. Drop com.agent-harbor.bootstrap.plist into
#      /Library/LaunchDaemons/ (the BI2-shipped plist).
#   4. Drop com.agent-harbor.enrollment-daemon.plist into the same
#      dir (NEW, LR3 — runs `ah server enrollment-agent
#      --state-dir /var/lib/ah/enrollment-daemon`).
#   5. Reset the default admin:admin password to a randomly-generated
#      one + scrub ~admin/.ssh/authorized_keys (BI3 hygiene).
#   6. Trigger first-boot SSH host-key regeneration.
#   7. Shut down + finalize the image as `ah-test-runner-macos-v2`
#      (deliberately distinct from the legacy `ah-test-runner-macos`).
#   8. Run BI4's credential guard against the finalized image; fail
#      the build if anything is detected.
#
# The script accepts `--dry-run` which logs every step it WOULD run
# without touching the host. The smoke test
# (`build-tart-image.test.sh`) drives `--dry-run` and asserts each
# expected step is logged.
#
# Why best-effort for LR3: a real run requires a Mac host with Tart +
# admin sudo + a configured Apple developer environment (for FSKit
# entitlements). The script is fully written for the real path but
# LR3 ships only the dry-run smoke test; LR4's live verification
# exercises a real run.

set -euo pipefail

# ---------------------------------------------------------------------------
# Defaults + CLI parsing
# ---------------------------------------------------------------------------

readonly DEFAULT_BASE_IMAGE="ghcr.io/cirruslabs/macos-tahoe-base:latest"
readonly DEFAULT_TARGET_IMAGE="ah-test-runner-macos-v2"
readonly DEFAULT_AH_BINARY="${AH_BINARY_PATH:-./target/release/ah}"
readonly DEFAULT_BOOTSTRAP_PLIST="${BOOTSTRAP_PLIST_PATH:-./packaging/macos/com.agent-harbor.bootstrap.plist}"
readonly DEFAULT_ENROLLMENT_PLIST_NEW="${ENROLLMENT_PLIST_PATH:-./scripts/dev-vm/install-ah-enrollment-daemon.plist}"
readonly DEFAULT_BI4_GUARD_BIN="${BI4_GUARD_BIN:-./target/release/ah-image-credential-guard}"

DRY_RUN=0
BASE_IMAGE="${DEFAULT_BASE_IMAGE}"
TARGET_IMAGE="${DEFAULT_TARGET_IMAGE}"
AH_BINARY="${DEFAULT_AH_BINARY}"
BOOTSTRAP_PLIST="${DEFAULT_BOOTSTRAP_PLIST}"
ENROLLMENT_PLIST="${DEFAULT_ENROLLMENT_PLIST_NEW}"
BI4_GUARD="${DEFAULT_BI4_GUARD_BIN}"

usage() {
  cat <<EOF
Usage: $0 [--dry-run] [options]

Options:
  --dry-run                     Log every step instead of executing it.
  --base-image NAME             Tart base image to clone from
                                (default: ${DEFAULT_BASE_IMAGE}).
  --target-image NAME           Output image name
                                (default: ${DEFAULT_TARGET_IMAGE}).
  --ah-binary PATH              Pre-built \`ah\` binary to install in the VM
                                (default: ${DEFAULT_AH_BINARY}).
  --bootstrap-plist PATH        com.agent-harbor.bootstrap.plist
                                (default: ${DEFAULT_BOOTSTRAP_PLIST}).
  --enrollment-plist PATH       com.agent-harbor.enrollment-daemon.plist
                                (default: ${DEFAULT_ENROLLMENT_PLIST_NEW}).
  --bi4-guard PATH              ah-image-credential-guard binary
                                (default: ${DEFAULT_BI4_GUARD_BIN}).
  -h, --help                    Show this message.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --dry-run)
    DRY_RUN=1
    shift
    ;;
  --base-image)
    BASE_IMAGE="$2"
    shift 2
    ;;
  --target-image)
    TARGET_IMAGE="$2"
    shift 2
    ;;
  --ah-binary)
    AH_BINARY="$2"
    shift 2
    ;;
  --bootstrap-plist)
    BOOTSTRAP_PLIST="$2"
    shift 2
    ;;
  --enrollment-plist)
    ENROLLMENT_PLIST="$2"
    shift 2
    ;;
  --bi4-guard)
    BI4_GUARD="$2"
    shift 2
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "unknown option: $1" >&2
    usage >&2
    exit 2
    ;;
  esac
done

# ---------------------------------------------------------------------------
# Logging — both dry-run and real-run go through the same `step()` so the
# smoke test can grep for canonical strings.
# ---------------------------------------------------------------------------

log_step() {
  printf '[LR3 build] STEP: %s\n' "$*"
}

run() {
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    printf '[LR3 build] DRY-RUN: would run: %s\n' "$*"
  else
    printf '[LR3 build] RUN: %s\n' "$*"
    eval "$@"
  fi
}

# ---------------------------------------------------------------------------
# Pipeline
# ---------------------------------------------------------------------------

main() {
  log_step "preflight: ensure 'tart' on PATH and the base image is present"
  if [[ "${DRY_RUN}" -eq 0 ]]; then
    command -v tart >/dev/null ||
      {
        echo "tart not found on PATH (brew install cirruslabs/cli/tart)"
        exit 1
      }
    [[ -x "${AH_BINARY}" ]] ||
      {
        echo "ah binary not found at ${AH_BINARY}; build with 'cargo build --release -p ah-cli --bin ah'"
        exit 1
      }
  fi
  run "tart pull '${BASE_IMAGE}' || true"

  log_step "clone base into target image '${TARGET_IMAGE}'"
  run "tart clone '${BASE_IMAGE}' '${TARGET_IMAGE}'"

  log_step "boot image in background to install AH binary + LaunchDaemons"
  run "tart run --no-graphics '${TARGET_IMAGE}' &"
  run "sleep 30"

  log_step "discover VM IP via 'tart ip'"
  run "TART_IP=\$(tart ip '${TARGET_IMAGE}') && echo \"  VM IP: \${TART_IP}\""

  log_step "scp AH binary + plists into the VM (admin:admin temporary creds)"
  run "scp -o StrictHostKeyChecking=no '${AH_BINARY}' admin@\${TART_IP}:/tmp/ah"
  run "scp -o StrictHostKeyChecking=no '${BOOTSTRAP_PLIST}' admin@\${TART_IP}:/tmp/com.agent-harbor.bootstrap.plist"
  run "scp -o StrictHostKeyChecking=no '${ENROLLMENT_PLIST}' admin@\${TART_IP}:/tmp/com.agent-harbor.enrollment-daemon.plist"

  log_step "install AH binary to /usr/local/bin/ah via sudo"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'sudo install -m 0755 /tmp/ah /usr/local/bin/ah'"

  log_step "install bootstrap LaunchDaemon (com.agent-harbor.bootstrap.plist)"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'sudo install -m 0644 /tmp/com.agent-harbor.bootstrap.plist /Library/LaunchDaemons/'"

  log_step "install enrollment-daemon LaunchDaemon (com.agent-harbor.enrollment-daemon.plist)"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'sudo install -m 0644 /tmp/com.agent-harbor.enrollment-daemon.plist /Library/LaunchDaemons/'"

  log_step "load both LaunchDaemons via launchctl"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'sudo launchctl load -w /Library/LaunchDaemons/com.agent-harbor.bootstrap.plist'"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'sudo launchctl load -w /Library/LaunchDaemons/com.agent-harbor.enrollment-daemon.plist'"

  log_step "create /var/lib/ah/enrollment-daemon state dir"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'sudo mkdir -p /var/lib/ah/enrollment-daemon && sudo chown root:wheel /var/lib/ah/enrollment-daemon && sudo chmod 0750 /var/lib/ah/enrollment-daemon'"

  log_step "hygiene: scrub default admin:admin password to a random secret"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'NEW=\$(openssl rand -hex 32) && echo \"\${NEW}\" | sudo passwd admin --stdin'"

  log_step "hygiene: empty ~admin/.ssh/authorized_keys"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'sudo truncate -s 0 /Users/admin/.ssh/authorized_keys || true'"

  log_step "hygiene: enable first-boot SSH host-key regeneration"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'sudo rm -f /etc/ssh/ssh_host_*'"

  log_step "graceful shutdown of the in-flight VM"
  run "ssh -o StrictHostKeyChecking=no admin@\${TART_IP} 'sudo shutdown -h now' || true"
  run "wait || true"

  log_step "BI4 credential guard against the finalized image"
  run "'${BI4_GUARD}' --image '${TARGET_IMAGE}'"

  log_step "build complete: image '${TARGET_IMAGE}' ready"
}

main "$@"
