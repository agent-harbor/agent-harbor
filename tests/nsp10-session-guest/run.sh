#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# NSP10 e2e_nsp10_provisioning_script_builds_a_guest_that_enrolls.
#
# The AWS session base image template's provisioning scripts
# (infra/packer/aws-session-base.pkr.hcl) run on a real local Linux VM booted
# from a plain base image (Canonical's Ubuntu 24.04 cloud image, the base the
# template builds the AMI from), in the template's order:
#
#   install-ah.sh                    the `ah` CLI as /usr/bin/ah
#   install-ah-session-services.sh   accounts, sudoers bridge, the bootstrap
#                                    unit and the enrollment agent
#   harden-ssh.sh, cleanup.sh        hardening; cloud-init state, host keys
#                                    and the build's SSH key removed
#
# The VM is shut down and its disk is the guest image. A locally started
# server (`ah server start`, REST and fleet listeners) then launches a session
# from that image through `POST /api/v1/vm-sessions/launch` with the QEMU/KVM
# cloud-init launcher: the guest's bootstrap unit reads the BI1 payload from
# its cloud-init carrier, the enrollment agent enrolls with the server, and the
# server runs the session's agent in the guest. The session's output is
# asserted to come from commands executed in the guest (vacuity guard).
#
# Mocks (allowed_mocks): the agent is `nsp10-probe` (tests/nsp10-session-guest),
# a shell script standing in for an LLM agent because a real one needs a
# model, which is non-deterministic and costs money; the enrollment agent runs
# it exactly as it runs an agent's CLI. Everything else is real: the cloud
# image, QEMU/KVM, cloud-init, systemd, the scripts, the server, enrollment.
#
# Deviation from the AMI build, stated: the guest gets the `ah` of this build
# (AH_BIN), which is linked against the Nix store, so its runtime libraries
# are copied into the guest at their store paths before install-ah.sh runs;
# the AMI build installs a static release binary instead.
#
# Usage (inside the dev shell, which provides qemu, cloud-localds and curl):
#   AH_BIN=<path to a built ah> tests/nsp10-session-guest/run.sh
#
# Env:
#   AH_BIN           the `ah` to run on the host and install in the guest
#   NSP10_VM_DIR     working directory for images and logs (default: a fresh
#                    mktemp -d); the base image is cached there
#   NSP10_KEEP_VM_DIR=1  keep the guest image and logs after a pass

set -euo pipefail

# cspell:ignore gssh gscp keygen objcopy getsockname

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
TEMPLATE="$REPO/infra/packer/aws-session-base.pkr.hcl"
PACKER_SCRIPTS="$REPO/infra/packer/scripts"
SERVICES_DIR="$REPO/packaging/sc27-base-images/ubuntu"

BASE_IMAGE_URL="https://cloud-images.ubuntu.com/releases/noble/release-20261017/ubuntu-24.04-server-cloudimg-amd64.img"
BASE_IMAGE_SHA256="04e8f2461a16a44e78a370284471f29616cdd9baf1893df25807b71f985b6c94"

AH_BIN="${AH_BIN:?set AH_BIN to the ah binary to test}"
WORK="${NSP10_VM_DIR:-$(mktemp -d)}"
mkdir -p "$WORK"
LOG="$WORK/e2e.log"
: >"$LOG"

log() { printf '[nsp10-vm] %s\n' "$*" | tee -a "$LOG" >&2; }
fail() {
  printf '[nsp10-vm:FAIL] %s\n' "$*" | tee -a "$LOG" >&2
  printf 'log: %s (%s bytes); work dir: %s\n' "$LOG" "$(stat -c %s "$LOG")" "$WORK" >&2
  exit 1
}

QEMU_PID=""
DAEMON_PID=""
cleanup_processes() {
  if [ -n "$DAEMON_PID" ] && kill -0 "$DAEMON_PID" 2>/dev/null; then
    kill "$DAEMON_PID" 2>/dev/null || true
    wait "$DAEMON_PID" 2>/dev/null || true
  fi
  if [ -n "$QEMU_PID" ] && kill -0 "$QEMU_PID" 2>/dev/null; then
    kill "$QEMU_PID" 2>/dev/null || true
  fi
}
trap cleanup_processes EXIT

free_port() {
  python3 -I -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'
}

for tool in qemu-system-x86_64 qemu-img cloud-localds curl ssh scp ssh-keygen python3 objcopy ldd; do
  command -v "$tool" >/dev/null 2>&1 || fail "missing tool: $tool"
done
[ -r /dev/kvm ] && [ -w /dev/kvm ] || fail "/dev/kvm is not usable"

# The scripts this test runs are the ones the template runs.
for script in install-ah.sh harden-ssh.sh cleanup.sh; do
  grep -q "scripts/$script" "$TEMPLATE" || fail "the template does not run scripts/$script"
done
grep -q 'install-ah-session-services.sh' "$TEMPLATE" || fail "the template does not run install-ah-session-services.sh"

log "work dir: $WORK"

# ---------------------------------------------------------------------------
# 1. The plain base image.
# ---------------------------------------------------------------------------
BASE="$WORK/ubuntu-24.04-server-cloudimg-amd64.img"
if [ ! -f "$BASE" ]; then
  log "downloading $BASE_IMAGE_URL"
  curl -fsSL -o "$BASE.part" "$BASE_IMAGE_URL"
  mv "$BASE.part" "$BASE"
fi
echo "$BASE_IMAGE_SHA256  $BASE" | sha256sum -c - >>"$LOG" 2>&1 || fail "base image checksum mismatch"

# ---------------------------------------------------------------------------
# 2. Boot it and run the provisioning scripts.
# ---------------------------------------------------------------------------
IMAGE="$WORK/nsp10-session-guest.qcow2"
if [ "${NSP10_REUSE_GUEST_IMAGE:-0}" = 1 ] && [ -f "$IMAGE" ]; then
  # Iterating on the session half only; a recorded run builds the image.
  log "reusing the guest image $IMAGE (NSP10_REUSE_GUEST_IMAGE=1)"
else
  BUILD="$WORK/build"
  mkdir -p "$BUILD"
  ssh-keygen -q -t ed25519 -N '' -f "$BUILD/key" <<<y >/dev/null 2>&1 || true
  cat >"$BUILD/user-data" <<EOF
#cloud-config
users:
  - default
ssh_authorized_keys:
  - $(cat "$BUILD/key.pub")
package_update: false
package_upgrade: false
EOF
  printf 'instance-id: nsp10-build\nlocal-hostname: nsp10-build\n' >"$BUILD/meta-data"
  cloud-localds "$BUILD/seed.iso" "$BUILD/user-data" "$BUILD/meta-data"
  GUEST="$WORK/guest-build.qcow2"
  qemu-img create -q -f qcow2 -F qcow2 -b "$BASE" "$GUEST" 12G

  SSH_PORT="$(free_port)"
  log "booting the plain base image (ssh on 127.0.0.1:$SSH_PORT)"
  qemu-system-x86_64 -enable-kvm -cpu host -m 2048 -smp 2 \
    -drive "file=$GUEST,if=virtio,format=qcow2" \
    -drive "file=$BUILD/seed.iso,media=cdrom" \
    -nic "user,hostfwd=tcp:127.0.0.1:$SSH_PORT-:22" \
    -display none -serial "file:$BUILD/serial.log" &
  QEMU_PID=$!

  SSH_OPTS=(-i "$BUILD/key" -p "$SSH_PORT" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null
    -o LogLevel=ERROR -o ConnectTimeout=5)
  gssh() { ssh "${SSH_OPTS[@]}" ubuntu@127.0.0.1 "$@"; }
  gscp() { scp -i "$BUILD/key" -P "$SSH_PORT" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR "$@"; }

  deadline=$((SECONDS + 600))
  until gssh true 2>/dev/null; do
    kill -0 "$QEMU_PID" 2>/dev/null || fail "the build VM exited before SSH came up (serial: $BUILD/serial.log)"
    [ $SECONDS -lt $deadline ] || fail "the build VM's SSH did not come up in 600 s"
    sleep 5
  done
  log "build VM is up"

  # Stage: the scripts and units the template uploads, the `ah` binary, and
  # (test-only) its Nix-store runtime libraries and the probe agent.
  STAGE="$BUILD/stage"
  mkdir -p "$STAGE"
  cp "$PACKER_SCRIPTS/install-ah.sh" "$PACKER_SCRIPTS/harden-ssh.sh" "$PACKER_SCRIPTS/cleanup.sh" "$STAGE/"
  cp "$SERVICES_DIR/install-ah-session-services.sh" "$SERVICES_DIR/ah-server-enrollment-agent.service" \
    "$SERVICES_DIR/ah-bootstrap-from-carrier.service" "$SERVICES_DIR/install-imds-firewall.sh" \
    "$SERVICES_DIR/ah-imds-firewall.service" "$STAGE/"
  objcopy --strip-debug "$AH_BIN" "$STAGE/ah"
  cp "$HERE/nsp10-probe" "$STAGE/"
  # Every library the dynamic loader resolves, and the loader itself under the
  # path the binary names (ldd prints it as `<requested> => <resolved>`).
  mapfile -t libs < <(env -u LD_PRELOAD ldd "$AH_BIN" |
    awk '$1 ~ /^\// {print $1} $2 == "=>" && $3 ~ /^\// {print $3}' | sort -u)
  tar --dereference -cf "$STAGE/ah-runtime-libs.tar" "${libs[@]}" 2>>"$LOG"
  gssh 'mkdir -p /tmp/ah-session-services'
  gscp "$STAGE"/* ubuntu@127.0.0.1:/tmp/ah-session-services/ >>"$LOG" 2>&1

  log "running the provisioning scripts"
  {
    gssh 'sudo cloud-init status --wait || true'
    # Test-only: the runtime libraries of this build's (Nix-linked) `ah`.
    gssh 'sudo tar -xf /tmp/ah-session-services/ah-runtime-libs.tar -C /'
    # The template's steps, in its order.
    gssh 'cd /tmp/ah-session-services && sudo -E env AH_VERSION=2026.11.15 AH_BINARY=/tmp/ah-session-services/ah bash install-ah.sh'
    gssh 'sudo bash /tmp/ah-session-services/install-ah-session-services.sh /tmp/ah-session-services'
    # Test-only: the stand-in agent.
    gssh 'sudo install -m 0755 /tmp/ah-session-services/nsp10-probe /usr/local/bin/nsp10-probe'
    gssh 'sudo bash /tmp/ah-session-services/harden-ssh.sh'
    # cleanup.sh removes the key this session logged in with, so it runs last,
    # in the same connection as the power-off (Packer stops the instance
    # through the EC2 API instead).
    gssh 'sudo cp /tmp/ah-session-services/cleanup.sh /run/ah-cleanup.sh &&
        sudo rm -rf /tmp/ah-session-services &&
        sudo env AH_SKIP_ZERO_FREE=1 AH_BUILD_SSH_USER=ubuntu bash /run/ah-cleanup.sh &&
        sudo systemctl poweroff --no-block'
  } >>"$LOG" 2>&1 || fail "a provisioning script failed"
  for _ in $(seq 1 120); do
    kill -0 "$QEMU_PID" 2>/dev/null || break
    sleep 2
  done
  kill -0 "$QEMU_PID" 2>/dev/null && fail "the build VM did not power off"
  wait "$QEMU_PID" 2>/dev/null || true
  QEMU_PID=""
  qemu-img convert -O qcow2 "$GUEST" "$IMAGE"
  rm -f "$GUEST"
  log "guest image: $IMAGE ($(du -h "$IMAGE" | cut -f1))"
fi

# ---------------------------------------------------------------------------
# 3. A local server, and a session launched from the image.
# ---------------------------------------------------------------------------
SRV="$WORK/server"
mkdir -p "$SRV/home" "$SRV/sockets"
REST_PORT="$(free_port)"
FLEET_PORT="$(free_port)"
log "starting ah server (REST 127.0.0.1:$REST_PORT, fleet 127.0.0.1:$FLEET_PORT)"
env -u AWS_ACCESS_KEY_ID -u AWS_SECRET_ACCESS_KEY -u AWS_SESSION_TOKEN -u AWS_PROFILE \
  HOME="$SRV/home" XDG_CONFIG_HOME="$SRV/home/.config" XDG_DATA_HOME="$SRV/home/.local/share" \
  XDG_STATE_HOME="$SRV/home/.local/state" XDG_CACHE_HOME="$SRV/home/.cache" \
  AH_HOME="$SRV/ah-home" AH_DAEMON_PID_FILE="$SRV/daemon.pid" AH_DAEMON_CONTROL_SOCK="$SRV/sockets/control.sock" \
  AH_DAEMON_DB_PATH="$SRV/daemon.db" AH_SOCKET_DIR="$SRV/sockets" AH_EC2_METADATA_DISABLED=true \
  AWS_EC2_METADATA_DISABLED=true \
  "$AH_BIN" server start --rest-port "$REST_PORT" --fleet-listen "127.0.0.1:$FLEET_PORT" \
  --acp-standard-agents=false --acp-agent-cmd /bin/echo --acp-uds "$SRV/sockets/acp.sock" \
  >"$SRV/server.log" 2>&1 &
DAEMON_PID=$!
deadline=$((SECONDS + 180))
until curl -fsS "http://127.0.0.1:$REST_PORT/api/v1/healthz" >/dev/null 2>&1; do
  kill -0 "$DAEMON_PID" 2>/dev/null || fail "ah server exited (log: $SRV/server.log)"
  [ $SECONDS -lt $deadline ] || fail "ah server did not answer in 180 s (log: $SRV/server.log)"
  sleep 1
done
log "server is up"

VM_NAME="nsp10-guest-$(date +%s)"
# The guest reaches the host's loopback listeners at QEMU's user-network
# gateway, 10.0.2.2.
cat >"$SRV/launch.json" <<EOF
{
  "vm_orchestrator": "qemu",
  "vm_name": "$VM_NAME",
  "allow_kvm": true,
  "base_image": "$IMAGE",
  "memory_mb": 2048,
  "cpus": 2,
  "agent": "nsp10-probe",
  "prompt": "nsp10 run a command in the guest",
  "server_url": "http://10.0.2.2:$REST_PORT",
  "owner_rest_base_url": "http://127.0.0.1:$REST_PORT",
  "fleet_url": "https://10.0.2.2:$FLEET_PORT",
  "enrollment_timeout_ms": 900000,
  "output_files": ["nsp10-probe.out"]
}
EOF
log "launching a session from the guest image"
status=0
curl -sS --max-time 1500 -H 'Content-Type: application/json' -o "$SRV/launch-response.json" \
  -w '%{http_code}' --data @"$SRV/launch.json" \
  "http://127.0.0.1:$REST_PORT/api/v1/vm-sessions/launch" >"$SRV/launch-http-code" 2>>"$LOG" || status=$?
log "vm-sessions/launch: curl exit $status, HTTP $(cat "$SRV/launch-http-code" 2>/dev/null)"
cat "$SRV/launch-response.json" >>"$LOG" 2>/dev/null || true
echo >>"$LOG"
[ "$status" = 0 ] || fail "the launch request failed (curl exit $status)"

python3 -I - "$SRV/launch-response.json" "$IMAGE" >>"$LOG" 2>&1 <<'EOF' || fail "the session did not run the probe in the guest (see the log)"
import base64, json, sys
response = json.load(open(sys.argv[1]))
print("response:", json.dumps({k: v for k, v in response.items() if k not in ("stdout", "output_files")}, indent=1))
print("stdout:", response.get("stdout") or "")
files = {f.get("path"): f for f in response.get("output_files") or []}
print("output files:", sorted(files))
probe = files.get("nsp10-probe.out") or {}
assert not probe.get("error"), f"collecting nsp10-probe.out failed: {probe.get('error')}"
stdout = base64.b64decode(probe.get("content_base64") or "").decode("utf-8", "replace")
print("nsp10-probe.out:", stdout)
assert response.get("status") == "agent_exited", f"status {response.get('status')}: {response.get('detail')}"
assert response.get("exit_code") == 0, f"exit code {response.get('exit_code')}"
assert response.get("executor_id"), "the guest enrolled as an executor"
# Vacuity guard: the output is produced by commands run in the guest, and
# returned by the session (collected from the agent's working directory).
assert "NSP10-PROBE-BEGIN" in stdout and "NSP10-PROBE-END" in stdout, "the probe's output came back"
assert "os: Ubuntu 24.04" in stdout, "the probe ran in the Ubuntu guest, not on the host"
assert "user: agent" in stdout, "the agent ran as the guest's agent account"
assert "bootstrap-unit: active" in stdout, "the bootstrap unit ran in the guest"
assert "enrollment-agent: active" in stdout, "the enrollment agent runs in the guest"
print("PASS")
EOF

grep -q '^PASS$' "$LOG" || fail "no PASS recorded"
log "e2e_nsp10_provisioning_script_builds_a_guest_that_enrolls: PASS"
if [ "${NSP10_KEEP_VM_DIR:-0}" != 1 ] && [ -z "${NSP10_VM_DIR:-}" ]; then
  rm -f "$IMAGE"
fi
exit 0
