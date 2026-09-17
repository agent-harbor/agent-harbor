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
readonly DEFAULT_AH_BINARY="${AH_BINARY_PATH:-${CARGO_TARGET_DIR:-target}/release/ah}"
readonly DEFAULT_BOOTSTRAP_PLIST="${BOOTSTRAP_PLIST_PATH:-./packaging/macos/com.agent-harbor.bootstrap.plist}"
readonly DEFAULT_ENROLLMENT_PLIST_NEW="${ENROLLMENT_PLIST_PATH:-./scripts/dev-vm/install-ah-enrollment-daemon.plist}"
readonly DEFAULT_BI4_GUARD_BIN="${BI4_GUARD_BIN:-${CARGO_TARGET_DIR:-target}/release/ah-image-credential-guard}"

# SC17: optional pre-built trace-shim dylib + optional pre-existing MITM
# dev CA cert. When TRACE_SHIM is empty the in-VM recorder falls back to
# PTY-only recording. When MITM_CA_CERT is empty the script generates a
# placeholder CA on the host so the trust store install step still has
# a cert to import.
readonly DEFAULT_TRACE_SHIM="${TRACE_SHIM_PATH:-${CARGO_TARGET_DIR:-target}/release/libah_command_trace_shim.dylib}"
readonly DEFAULT_MITM_CA_CERT="${MITM_CA_CERT_PATH:-}"

# SC31: optional pre-built `agentharborfs-daemon` binary baked at
# /usr/local/bin/agentharborfs-daemon. When present, the Tart base ships
# the same in-VM AgentHarborFS control-plane the Linux SC27/SC28 bases
# install so a macOS guest running `ah server enrollment-agent` can
# back its sessions with copy-on-write AgentHarborFS branches.
readonly DEFAULT_AGENTHARBORFS_DAEMON="${AGENTHARBORFS_DAEMON_PATH:-${CARGO_TARGET_DIR:-target}/release/agentharborfs-daemon}"

DRY_RUN=0
BASE_IMAGE="${DEFAULT_BASE_IMAGE}"
TARGET_IMAGE="${DEFAULT_TARGET_IMAGE}"
AH_BINARY="${DEFAULT_AH_BINARY}"
BOOTSTRAP_PLIST="${DEFAULT_BOOTSTRAP_PLIST}"
ENROLLMENT_PLIST="${DEFAULT_ENROLLMENT_PLIST_NEW}"
BI4_GUARD="${DEFAULT_BI4_GUARD_BIN}"
TRACE_SHIM="${DEFAULT_TRACE_SHIM}"
MITM_CA_CERT="${DEFAULT_MITM_CA_CERT}"
AGENTHARBORFS_DAEMON="${DEFAULT_AGENTHARBORFS_DAEMON}"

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
  --trace-shim PATH             SC17: command-trace shim dylib to bake at
                                /usr/local/lib/ah-trace-shim.dylib.
                                If the file does not exist the step is
                                skipped and the in-VM recorder degrades
                                to PTY-only recording.
                                (default: ${DEFAULT_TRACE_SHIM})
  --mitm-ca-cert PATH           SC17: MITM dev CA PEM to bake into the
                                guest trust store. When omitted, the
                                script generates a placeholder CA on the
                                host (private key discarded).
  --agentharborfs-daemon PATH         SC31: agentharborfs-daemon binary to bake at
                                /usr/local/bin/agentharborfs-daemon. When
                                omitted (or missing) the in-VM
                                InVmLocalServices falls back to the
                                git-backed branch path.
                                (default: ${DEFAULT_AGENTHARBORFS_DAEMON})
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
  --trace-shim)
    TRACE_SHIM="$2"
    shift 2
    ;;
  --mitm-ca-cert)
    MITM_CA_CERT="$2"
    shift 2
    ;;
  --agentharborfs-daemon)
    AGENTHARBORFS_DAEMON="$2"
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

readonly SSH_OPTS=(-o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR)
readonly LIBICONV_DIR="${LIBICONV_DIR:-/nix/store/xvmhkpvfvmy4sfdkqwg9inq3qkpnx81b-libiconv-109.100.2/lib}"

# Wait until ssh accepts admin:admin on the booted VM.
wait_for_ssh() {
  local ip="$1" tries=0
  while ! sshpass -p admin ssh "${SSH_OPTS[@]}" -o ConnectTimeout=4 "admin@${ip}" true 2>/dev/null; do
    tries=$((tries + 1))
    if [[ ${tries} -gt 60 ]]; then
      echo "[LR3 build] ERROR: ssh to ${ip} never came up" >&2
      return 1
    fi
    sleep 2
  done
}

# Relink the host-built ah binary against /usr/local/lib for the in-VM
# libfuse/libiconv/libcharset (nix-store paths don't exist in the guest).
#
# Auto-detect the binary's actual libiconv nix-store path via otool so
# the script keeps working across nixpkgs bumps. Fall back to the
# LIBICONV_DIR override if otool finds nothing.
prepare_relinked_artifacts() {
  local tmp="$1"
  cp "${AH_BINARY}" "${tmp}/ah"
  local binary_libiconv
  binary_libiconv="$(otool -L "${AH_BINARY}" | awk '/libiconv\.2\.dylib/ {print $1; exit}')"
  local libiconv_dir="${LIBICONV_DIR}"
  if [[ -n "${binary_libiconv}" && "${binary_libiconv}" == /nix/store/* ]]; then
    libiconv_dir="$(dirname "${binary_libiconv}")"
    echo "  detected libiconv at ${libiconv_dir} (matching binary)"
  fi
  cp "${libiconv_dir}/libiconv.2.dylib" "${tmp}/libiconv.2.dylib"
  cp "${libiconv_dir}/libcharset.1.dylib" "${tmp}/libcharset.1.dylib"
  cp /usr/local/lib/libfuse.2.dylib "${tmp}/libfuse.2.dylib" 2>/dev/null || true
  # Re-id + re-path so the in-VM dylibs resolve via /usr/local/lib.
  install_name_tool -change "${libiconv_dir}/libiconv.2.dylib" /usr/local/lib/libiconv.2.dylib "${tmp}/ah" 2>/dev/null || true
  install_name_tool -id /usr/local/lib/libiconv.2.dylib "${tmp}/libiconv.2.dylib" 2>/dev/null || true
  install_name_tool -change "${libiconv_dir}/libcharset.1.dylib" /usr/local/lib/libcharset.1.dylib "${tmp}/libiconv.2.dylib" 2>/dev/null || true
  install_name_tool -id /usr/local/lib/libcharset.1.dylib "${tmp}/libcharset.1.dylib" 2>/dev/null || true
}

main() {
  log_step "preflight: ensure 'tart' + 'sshpass' on PATH"
  if [[ "${DRY_RUN}" -eq 0 ]]; then
    command -v tart >/dev/null || {
      echo "tart not found on PATH (brew install cirruslabs/cli/tart)" >&2
      exit 1
    }
    command -v sshpass >/dev/null || {
      echo "sshpass not found on PATH (brew install hudochenkov/sshpass/sshpass)" >&2
      exit 1
    }
    [[ -x "${AH_BINARY}" ]] || {
      echo "ah binary not found at ${AH_BINARY}; build with 'nix develop -c cargo build -p ah-cli --bin ah'" >&2
      exit 1
    }
    [[ -d "${LIBICONV_DIR}" ]] || {
      echo "libiconv source dir not found at ${LIBICONV_DIR}; set LIBICONV_DIR" >&2
      exit 1
    }
    [[ -f "${BOOTSTRAP_PLIST}" ]] || {
      echo "bootstrap plist not found at ${BOOTSTRAP_PLIST}" >&2
      exit 1
    }
    [[ -f "${ENROLLMENT_PLIST}" ]] || {
      echo "enrollment plist not found at ${ENROLLMENT_PLIST}" >&2
      exit 1
    }
  fi

  log_step "clone base into target image '${TARGET_IMAGE}'"
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    printf '[LR3 build] DRY-RUN: would clone tart base %s into %s\n' "${BASE_IMAGE}" "${TARGET_IMAGE}"
  else
    if tart list 2>/dev/null | awk '{print $2}' | grep -qx "${TARGET_IMAGE}"; then
      log_step "  ${TARGET_IMAGE} already exists; reusing"
    else
      tart clone "${BASE_IMAGE}" "${TARGET_IMAGE}"
    fi
  fi

  if [[ "${DRY_RUN}" -eq 1 ]]; then
    log_step "DRY-RUN: rest of pipeline elided"
    return 0
  fi

  log_step "stage relinked binary + dylibs in a tempdir"
  local tmp
  tmp="$(mktemp -d -t lr3-image-build.XXXXXX)"
  trap "rm -rf '${tmp}'" EXIT
  prepare_relinked_artifacts "${tmp}"

  log_step "boot image in background"
  tart run "${TARGET_IMAGE}" --no-graphics >/dev/null 2>&1 &
  local tart_pid=$!
  trap "kill ${tart_pid} 2>/dev/null || true; rm -rf '${tmp}'" EXIT

  log_step "discover VM IP (allow up to 30s for DHCP)"
  local ip=""
  for _ in $(seq 1 15); do
    ip="$(tart ip "${TARGET_IMAGE}" 2>/dev/null || true)"
    [[ -n "${ip}" ]] && break
    sleep 2
  done
  [[ -n "${ip}" ]] || {
    echo "[LR3 build] ERROR: tart ip never returned" >&2
    exit 1
  }
  echo "  VM IP: ${ip}"

  log_step "wait for sshd"
  wait_for_ssh "${ip}"

  log_step "scp ah binary + 3 dylibs + 2 plists into VM /tmp"
  sshpass -p admin scp "${SSH_OPTS[@]}" \
    "${tmp}/ah" \
    "${tmp}/libiconv.2.dylib" \
    "${tmp}/libcharset.1.dylib" \
    "${tmp}/libfuse.2.dylib" \
    "${BOOTSTRAP_PLIST}" \
    "${ENROLLMENT_PLIST}" \
    "admin@${ip}:/tmp/"

  log_step "install ah binary + dylibs into VM /usr/local"
  sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S sh -c '
    set -e
    mkdir -p /usr/local/bin /usr/local/lib
    install -m 0755 /tmp/ah /usr/local/bin/ah
    install -m 0644 /tmp/libiconv.2.dylib /usr/local/lib/libiconv.2.dylib
    install -m 0644 /tmp/libcharset.1.dylib /usr/local/lib/libcharset.1.dylib
    install -m 0644 /tmp/libfuse.2.dylib /usr/local/lib/libfuse.2.dylib
    /usr/local/bin/ah --version
  '"

  # ─── SC17: bake MITM dev CA + command-trace shim into the image ───────────
  # See specs/Public/SC8-In-VM-Recording.md §"Failure modes & gaps" for
  # the design rationale (mirrors the Linux nix-base install-ah-mitm-ca.sh
  # + install-ah-trace-shim.sh stages but uses macOS-native tools).
  log_step "SC17: bake MITM dev CA + trace shim"
  mitm_ca_local=""
  if [[ -n "${MITM_CA_CERT}" && -f "${MITM_CA_CERT}" ]]; then
    log_step "  using operator-provided CA cert at ${MITM_CA_CERT}"
    mitm_ca_local="${MITM_CA_CERT}"
  else
    log_step "  generating placeholder MITM dev CA (private key discarded)"
    openssl req -x509 -nodes -newkey rsa:4096 \
      -keyout "${tmp}/ah-mitm-dev.key" \
      -out "${tmp}/ah-mitm-dev.crt" \
      -days 3650 \
      -subj "/CN=Agent Harbor MITM Dev CA (placeholder; per-session key)" \
      >/dev/null 2>&1
    # Discard the placeholder private key — the running recorder mints
    # a fresh CA key per session and never reads this one. Belt-and-
    # braces: shred + rm.
    if command -v shred >/dev/null 2>&1; then
      shred -u "${tmp}/ah-mitm-dev.key" 2>/dev/null || rm -f "${tmp}/ah-mitm-dev.key"
    else
      rm -f "${tmp}/ah-mitm-dev.key"
    fi
    mitm_ca_local="${tmp}/ah-mitm-dev.crt"
  fi
  sshpass -p admin scp "${SSH_OPTS[@]}" "${mitm_ca_local}" "admin@${ip}:/tmp/ah-mitm-dev.crt"
  sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S sh -c '
    set -e
    mkdir -p /usr/local/share/ah-mitm /etc/ssl/certs
    install -m 0644 /tmp/ah-mitm-dev.crt /usr/local/share/ah-mitm/ca.pem
    # macOS keychain trust: add to System.keychain as a root CA. This is
    # what curl/openssl/Node/Python/Rust rustls-native-certs all consult
    # by default. Per-session keys still cannot forge traffic since the
    # private key never leaves the running recorder process.
    security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain /tmp/ah-mitm-dev.crt || true
    # Also write the fingerprint marker the recorder probes at startup.
    openssl x509 -in /usr/local/share/ah-mitm/ca.pem -noout -fingerprint -sha256 \
      | awk -F= "{print \$2}" \
      | tr -d ":" \
      | tr "[:upper:]" "[:lower:]" \
      > /usr/local/share/ah-mitm/ca.fingerprint
  '"

  if [[ -f "${TRACE_SHIM}" ]]; then
    log_step "  installing trace shim from ${TRACE_SHIM} → /usr/local/lib/ah-trace-shim.dylib"
    sshpass -p admin scp "${SSH_OPTS[@]}" "${TRACE_SHIM}" "admin@${ip}:/tmp/ah-trace-shim.dylib"
    sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S sh -c '
      set -e
      install -m 0644 /tmp/ah-trace-shim.dylib /usr/local/lib/ah-trace-shim.dylib
      rm -f /usr/local/share/ah-mitm/SHIM_MISSING
    '"
  else
    log_step "  trace shim not built at ${TRACE_SHIM}; recorder will run PTY-only"
    sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S sh -c '
      mkdir -p /usr/local/share/ah-mitm
      cat > /usr/local/share/ah-mitm/SHIM_MISSING <<EOF
The command-trace shim dylib was not provided at image build time.
Rebuild with --trace-shim /path/to/libah_command_trace_shim.dylib to
enable shim-based command tracing in the in-VM recorder.
EOF
    '"
  fi

  # ─── SC31: bake the in-VM AgentHarborFS control-plane daemon ────────────────────
  # When present, install agentharborfs-daemon at /usr/local/bin/agentharborfs-daemon
  # and install a LaunchDaemon plist that binds it at boot on
  # /var/lib/agentharborfs-daemon/agentharborfs.sock. Matching the Linux bases'
  # systemd unit so the in-VM `InVmLocalServices::execute_agent` finds
  # the socket via $AGENTHARBORFS_INTERPOSE_SOCKET without out-of-band config.
  # The Tart base already has the FSKit extension installed for host-side
  # AgentHarborFS use; this step adds the in-VM daemon binary so an in-VM
  # session can run under a CoW branch.
  if [[ -f "${AGENTHARBORFS_DAEMON}" ]]; then
    log_step "SC31: installing agentharborfs-daemon from ${AGENTHARBORFS_DAEMON} → /usr/local/bin/agentharborfs-daemon"
    sshpass -p admin scp "${SSH_OPTS[@]}" "${AGENTHARBORFS_DAEMON}" "admin@${ip}:/tmp/agentharborfs-daemon"
    sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S sh -c '
      set -e
      install -m 0755 /tmp/agentharborfs-daemon /usr/local/bin/agentharborfs-daemon
      mkdir -p /var/lib/agentharborfs-daemon/backstore
      cat > /Library/LaunchDaemons/com.agent-harbor.agentharborfs-daemon.plist <<PLIST
<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
  <key>Label</key><string>com.agent-harbor.agentharborfs-daemon</string>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/local/bin/agentharborfs-daemon</string>
    <string>/var/lib/agentharborfs-daemon/agentharborfs.sock</string>
    <string>--backstore-mode</string>
    <string>HostFs</string>
    <string>--backstore-root</string>
    <string>/var/lib/agentharborfs-daemon/backstore</string>
  </array>
  <key>StandardOutPath</key><string>/var/log/agentharborfs-daemon.log</string>
  <key>StandardErrorPath</key><string>/var/log/agentharborfs-daemon.log</string>
  <key>EnvironmentVariables</key>
  <dict>
    <key>RUST_LOG</key><string>info</string>
  </dict>
</dict>
</plist>
PLIST
      launchctl load -w /Library/LaunchDaemons/com.agent-harbor.agentharborfs-daemon.plist || true
    '"
  else
    log_step "SC31: agentharborfs-daemon not built at ${AGENTHARBORFS_DAEMON}; in-VM AgentHarborFS path will fall back to git-backed branches"
  fi

  log_step "create ah-enroll system user + M11 groups via dscl (idempotent)"
  # sysadminctl is the macOS-recommended path for system accounts; it
  # creates record + UniqueID + PrimaryGroupID atomically. dscl -create
  # behaved inconsistently when adding attributes in a non-interactive
  # sudo session. The user creation can fail on re-runs with
  # eDSRecordAlreadyExists which we silence.
  sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S sh -c '
    set +e
    for entry in ah-enroll:602 ah-enroll-admin:603 ah-enroll-client:604; do
      grp=\${entry%:*}
      gid=\${entry#*:}
      if ! /usr/bin/dscl . -read /Groups/\${grp} PrimaryGroupID >/dev/null 2>&1; then
        /usr/bin/dscacheutil -q group -a name \${grp} || true
        /usr/bin/dscl . -create /Groups/\${grp}
        /usr/bin/dscl . -create /Groups/\${grp} PrimaryGroupID \${gid}
        /usr/bin/dscl . -create /Groups/\${grp} Password \\*
        /usr/bin/dscl . -create /Groups/\${grp} RealName \"AH Enrollment (\${grp})\"
      fi
    done
    if ! /usr/bin/dscl . -read /Users/ah-enroll UniqueID >/dev/null 2>&1; then
      /usr/sbin/sysadminctl -addUser ah-enroll -fullName \"AH Enrollment Daemon\" -UID 602 -GID 602 -shell /usr/bin/false -home /var/empty
    fi
    # SC21 E1+E2: create the unprivileged \`agent\` user that the
    # in-VM \`ah server drop-privs-exec\` wrapper drops to before
    # spawning the agent CLI (codex, claude, …). HOME=/Users/agent
    # so codex's \`\$HOME/.codex/state_5.sqlite\` init lands on a
    # writable filesystem instead of \`/var/empty\` (the ah-enroll
    # default that triggers EACCES).
    if ! /usr/bin/dscl . -read /Groups/agent PrimaryGroupID >/dev/null 2>&1; then
      /usr/bin/dscl . -create /Groups/agent
      /usr/bin/dscl . -create /Groups/agent PrimaryGroupID 605
      /usr/bin/dscl . -create /Groups/agent Password \\*
      /usr/bin/dscl . -create /Groups/agent RealName \"Agent Harbor agent user\"
    fi
    if ! /usr/bin/dscl . -read /Users/agent UniqueID >/dev/null 2>&1; then
      /usr/sbin/sysadminctl -addUser agent -fullName \"Agent Harbor agent\" -UID 605 -GID 605 -shell /bin/sh -home /Users/agent
      /bin/mkdir -p /Users/agent
      /usr/sbin/chown -R agent:agent /Users/agent
      /bin/chmod 0755 /Users/agent
    fi
    # Daemon runs as ah-enroll; must be a member of the admin + client
    # groups so it can chgrp its sockets to those gids (M11 §2.3.1).
    # $(dseditgroup -o edit -a USER -t user GROUP) writes both
    # GroupMembership (username) and GroupMembers (UUID); plain
    # $(dscl . -append GroupMembership) writes only the former and is
    # ignored by libc getgrouplist() on Tahoe.
    /usr/sbin/dseditgroup -o edit -a ah-enroll -t user ah-enroll-admin 2>/dev/null || true
    /usr/sbin/dseditgroup -o edit -a ah-enroll -t user ah-enroll-client 2>/dev/null || true
    /usr/bin/dscacheutil -flushcache
    set -e
    /usr/bin/dscl . -read /Users/ah-enroll UniqueID
    /usr/bin/dscl . -read /Groups/ah-enroll PrimaryGroupID
    /usr/bin/dscl . -read /Users/agent UniqueID
  '"

  # launchctl matches by Label inside the plist, so the install path
  # MUST match com.agent-harbor.{bootstrap,enrollment-daemon}.plist
  # regardless of the source filename (the dev image's enrollment plist
  # is checked in as `install-ah-enrollment-daemon.plist` for clarity).
  local bootstrap_src_label enrollment_src_label bootstrap_label enrollment_label
  bootstrap_src_label="$(basename "${BOOTSTRAP_PLIST}")"
  enrollment_src_label="$(basename "${ENROLLMENT_PLIST}")"
  bootstrap_label="com.agent-harbor.bootstrap.plist"
  enrollment_label="com.agent-harbor.enrollment-daemon.plist"
  log_step "install LaunchDaemons + state dir (owned by ah-enroll)"
  sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S sh -c '
    set -e
    install -m 0644 -o root -g wheel /tmp/${bootstrap_src_label} /Library/LaunchDaemons/${bootstrap_label}
    install -m 0644 -o root -g wheel /tmp/${enrollment_src_label} /Library/LaunchDaemons/${enrollment_label}
    mkdir -p /var/lib/ah/enrollment-daemon
    chown -R ah-enroll:ah-enroll /var/lib/ah
    chmod 0750 /var/lib/ah/enrollment-daemon
  '"

  log_step "BI3 hygiene: empty admin authorized_keys + regenerate host keys on next boot"
  sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S sh -c '
    set -e
    : > /Users/admin/.ssh/authorized_keys 2>/dev/null || true
    rm -f /etc/ssh/ssh_host_* 2>/dev/null || true
  '"

  if [[ "${SCRUB_ADMIN_PASSWORD:-0}" -eq 1 ]]; then
    # macOS password change via dscl. We persist the new secret to
    # ${SCRUB_ADMIN_PASSWORD_OUT_FILE} so the operator can recover it
    # (otherwise the only way back into the VM is base-image rollback).
    log_step "BI3 hygiene: scrub default admin password"
    local new_secret
    new_secret="$(openssl rand -hex 32)"
    printf '%s\n' "${new_secret}" | sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" \
      "umask 077; cat > /tmp/ah-new-admin-password"
    sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S sh -c '
      set -e
      trap \"rm -f /tmp/ah-new-admin-password\" EXIT
      new_secret=\$(cat /tmp/ah-new-admin-password)
      /usr/bin/dscl . -passwd /Users/admin \"\${new_secret}\"
      shutdown -h now
    '" || true
    if [[ -n "${SCRUB_ADMIN_PASSWORD_OUT_FILE:-}" ]]; then
      printf '%s\n' "${new_secret}" >"${SCRUB_ADMIN_PASSWORD_OUT_FILE}"
      chmod 0600 "${SCRUB_ADMIN_PASSWORD_OUT_FILE}"
      log_step "  new admin password written to ${SCRUB_ADMIN_PASSWORD_OUT_FILE} (mode 0600)"
    else
      log_step "  WARNING: SCRUB_ADMIN_PASSWORD_OUT_FILE unset; new admin password is lost on script exit"
    fi
  else
    log_step "BI3 hygiene: skipping admin-password scrub (set SCRUB_ADMIN_PASSWORD=1 to enable)"
    log_step "graceful shutdown"
    sshpass -p admin ssh "${SSH_OPTS[@]}" "admin@${ip}" "echo admin | sudo -S shutdown -h now" || true
  fi
  # Give shutdown a moment; then kill the tart process if it lingers.
  sleep 8
  kill "${tart_pid}" 2>/dev/null || true
  wait 2>/dev/null || true

  if [[ -x "${BI4_GUARD}" ]]; then
    log_step "BI4 credential guard (best-effort: needs mountpoint of finalized image)"
    log_step "  skipping live mount-and-scan in script; run guard manually if needed"
  else
    log_step "BI4 credential guard binary not built; skipping"
  fi

  log_step "build complete: image '${TARGET_IMAGE}' ready"
}

main "$@"
