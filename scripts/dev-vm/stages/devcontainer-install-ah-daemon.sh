#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC10 stage script — installs the `ah` binary into a devcontainer
# project image and wires the in-container bootstrap entrypoint.
#
# This stage is intended to be invoked from a `.ah/vm-recipe.toml`
# whose `[base] kind = "devcontainer"` block targets a Linux base
# image (`debian:12-slim`,
# `mcr.microsoft.com/devcontainers/base:ubuntu-24.04`, etc.). After
# the stage runs, `docker commit` snapshots the container into a
# project image that:
#
#   1. has `/usr/local/bin/ah` installed (statically linked when the
#      host build is reproducible, dynamically linked when the host
#      provides matching libc / openssl).
#   2. ships a `tini`-based supervisor entry point that runs
#      `/usr/local/bin/ah server bootstrap-from-carrier` first, then
#      execs `/usr/local/bin/ah server enrollment-agent` as PID-1.
#   3. has the SC10 carrier env-var (`AH_BOOTSTRAP_PAYLOAD_BASE64`)
#      read at container boot, so a host-side
#      `DevcontainerSessionLauncher` invocation that passes
#      `--env AH_BOOTSTRAP_PAYLOAD_BASE64=<…>` boots the container
#      and dials back to the host's fleet QUIC port end-to-end with
#      no further per-launch setup.
#
# The stage relies on the recipe driver having mounted the host
# repo at `/mnt/host-ah` (the canonical share tag used by the
# agent-harbor recipe). Recipes that use a different share tag MUST
# set `AH_HOST_SHARE_ROOT` to the in-container mount root.
#
# Env vars consumed:
#
#   AH_HOST_SHARE_ROOT   — in-container mount root for the host
#                          repo share (default: `/mnt/host-ah`).
#   AH_BIN_SOURCE        — host-relative path to the pre-built `ah`
#                          binary under the share root
#                          (default: `target/release/ah`).
#   AH_PID_1_STRATEGY    — `"tini"` (default) wraps the bootstrap +
#                          enrollment-agent under `tini`;
#                          `"systemd"` drops a unit file (requires a
#                          systemd-enabled base image and is not the
#                          common case for devcontainers).

set -euo pipefail

SHARE_ROOT="${AH_HOST_SHARE_ROOT:-/mnt/host-ah}"
TARGET_ROOT="${CARGO_TARGET_DIR:-target}"
AH_BIN_REL="${AH_BIN_SOURCE:-$TARGET_ROOT/release/ah}"
PID_1_STRATEGY="${AH_PID_1_STRATEGY:-tini}"
RUNTIME_NIX_DEVSHELL="${AH_AGENT_NIX_DEVSHELL:-${AH_NIX_DEVSHELL:-}}"
RUNTIME_NIX_DEVELOP="${AH_AGENT_NIX_DEVELOP:-auto}"

case "$RUNTIME_NIX_DEVSHELL" in
"" | *[!A-Za-z0-9_.:-]*)
  if [[ -n "$RUNTIME_NIX_DEVSHELL" ]]; then
    echo "devcontainer-install-ah-daemon: invalid AH_AGENT_NIX_DEVSHELL/AH_NIX_DEVSHELL='$RUNTIME_NIX_DEVSHELL'" >&2
    exit 2
  fi
  ;;
esac
case "$RUNTIME_NIX_DEVELOP" in
"" | *[!A-Za-z0-9_.:-]*)
  echo "devcontainer-install-ah-daemon: invalid AH_AGENT_NIX_DEVELOP='$RUNTIME_NIX_DEVELOP'" >&2
  exit 2
  ;;
esac

AH_BIN_SRC="$SHARE_ROOT/$AH_BIN_REL"
AH_BIN_DEST="/usr/local/bin/ah"

if [[ ! -f "$AH_BIN_SRC" ]]; then
  echo "devcontainer-install-ah-daemon: $AH_BIN_SRC not found"
  echo "  — recipes that use this stage must pre-build the ah binary on"
  echo "    the host and mount the repo via [[stage.share]]."
  exit 1
fi

echo "devcontainer-install-ah-daemon: installing $AH_BIN_SRC → $AH_BIN_DEST"
install -D -m 0755 "$AH_BIN_SRC" "$AH_BIN_DEST"

# Sanity-check: the binary should at least respond to --version.
if ! "$AH_BIN_DEST" --version >/dev/null 2>&1; then
  echo "devcontainer-install-ah-daemon: WARN: '$AH_BIN_DEST --version' failed"
  echo "  — likely a libc / openssl mismatch between host and container."
  echo "  Consider building the host binary against a matching base image,"
  echo "  or using a musl static build."
fi

case "$PID_1_STRATEGY" in
tini)
  # Install tini if not already present (Debian / Ubuntu packages
  # ship it as `tini`; Alpine as `tini-static`).
  if ! command -v tini >/dev/null 2>&1; then
    echo "devcontainer-install-ah-daemon: installing tini"
    if command -v apt-get >/dev/null 2>&1; then
      DEBIAN_FRONTEND=noninteractive apt-get update -qq
      DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends tini
    elif command -v apk >/dev/null 2>&1; then
      apk add --no-cache tini
    else
      echo "  no package manager detected; copying tini-shim placeholder"
    fi
  fi

  # Drop the bootstrap entrypoint. tini forwards signals to the
  # exec'd child and reaps zombies, which is exactly what we want
  # for a long-lived enrollment-agent.
  install -D -m 0755 /dev/stdin /usr/local/bin/ah-container-entrypoint.sh <<'SHIM'
#!/usr/bin/env bash
# SC10 container entrypoint — runs bootstrap-from-carrier once, then
# execs enrollment-agent as the long-lived in-container daemon.
set -euo pipefail

# Phase 1: idempotent bootstrap. Missing carriers are allowed for
# host-driven recipe sessions; malformed carriers still fail the
# entrypoint instead of being silently ignored.
if [[ -n "${AH_BOOTSTRAP_PAYLOAD_BASE64:-}" ]]; then
  AH_BOOTSTRAP_SKIP_DAEMON_TRIGGER=1 \
    /usr/local/bin/ah server bootstrap-from-carrier --allow-missing-carrier
fi

# Phase 2: enrollment-agent as PID-1 (under tini). Drop the root identity used
# only for carrier staging before starting the long-lived network daemon.
exec sudo -n -u ah-enroll -- env \
  HOME=/var/lib/ah/enrollment-daemon \
  XDG_DATA_HOME=/var/lib/ah/enrollment-daemon/.local/share \
  XDG_STATE_HOME=/var/lib/ah/enrollment-daemon/.local/state \
  XDG_CACHE_HOME=/var/lib/ah/enrollment-daemon/.cache \
  PATH="$PATH" \
  SSL_CERT_FILE="${SSL_CERT_FILE:-}" \
  NIX_SSL_CERT_FILE="${NIX_SSL_CERT_FILE:-}" \
  NIX_CONFIG="${NIX_CONFIG:-}" \
  AH_NIX_DEVSHELL="${AH_NIX_DEVSHELL:-}" \
  AH_AGENT_NIX_DEVELOP="${AH_AGENT_NIX_DEVELOP:-}" \
  AGENTHARBORFS_INTERPOSE_SOCKET="${AGENTHARBORFS_INTERPOSE_SOCKET:-}" \
  AH_EXTRAS_BUNDLE_BASE64="${AH_EXTRAS_BUNDLE_BASE64:-}" \
  /usr/local/bin/ah server enrollment-agent \
  --state-dir /var/lib/ah/enrollment-daemon \
  --idle-shutdown never
SHIM

  # Wire ENTRYPOINT so a `docker commit` snapshot uses it. The
  # recipe driver's `docker commit` step appends
  # `--change 'ENTRYPOINT ["tini","--","/usr/local/bin/ah-container-entrypoint.sh"]'`
  # so this stage doesn't need to mutate the image's metadata
  # directly — printing the recommended ENTRYPOINT to stdout is
  # enough for the driver to pick it up.
  echo "ENTRYPOINT_RECOMMENDATION: tini -- /usr/local/bin/ah-container-entrypoint.sh"
  ;;

systemd)
  install -D -m 0644 /dev/stdin /etc/systemd/system/ah-bootstrap.service <<'UNIT'
[Unit]
Description=Agent Harbor in-container bootstrap (SC10)
Before=ah-enrollment-daemon.service
After=network-online.target
Wants=network-online.target

[Service]
Type=oneshot
ExecStart=/usr/local/bin/ah server bootstrap-from-carrier --allow-missing-carrier
RemainAfterExit=yes
Environment=AH_BOOTSTRAP_JSON_PATH=/var/lib/ah/enrollment-daemon/bootstrap.json
Environment=HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime
Environment=XDG_DATA_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/share
Environment=XDG_STATE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.local/state
Environment=XDG_CACHE_HOME=/var/lib/ah/enrollment-daemon/bootstrap-runtime/.cache
NoNewPrivileges=yes
ProtectSystem=strict
# bootstrap-from-carrier writes the payload-selected creator key; the
# long-lived enrollment service below retains ProtectHome=tmpfs.
ProtectHome=no
PrivateTmp=yes
# The oneshot deletes /var/lib/ah/bootstrap.json after staging; unlink needs
# write access to the parent directory. The long-lived unit below remains
# restricted to /var/lib/ah/enrollment-daemon.
ReadWritePaths=/var/lib/ah

[Install]
WantedBy=multi-user.target
UNIT

  {
    cat <<UNIT
[Unit]
Description=Agent Harbor enrollment daemon (SC10)
After=ah-bootstrap.service
Requires=ah-bootstrap.service

[Service]
Type=simple
ExecStart=/usr/local/bin/ah server enrollment-agent --state-dir /var/lib/ah/enrollment-daemon --idle-shutdown never
Environment=PATH=/usr/local/bin:/home/agent/.nix-profile/bin:/home/agent/.local/bin:/nix/var/nix/profiles/default/bin:/run/current-system/sw/bin:/bin:/usr/bin
Environment=AH_AGENT_NIX_DEVELOP=$RUNTIME_NIX_DEVELOP
UNIT
    if [[ -n "$RUNTIME_NIX_DEVSHELL" ]]; then
      printf 'Environment=AH_NIX_DEVSHELL=%s\n' "$RUNTIME_NIX_DEVSHELL"
      printf 'Environment=AH_AGENT_NIX_DEVSHELL=%s\n' "$RUNTIME_NIX_DEVSHELL"
    fi
    cat <<'UNIT'
User=ah-enroll
Group=ah-enroll
SupplementaryGroups=ah-enroll-admin ah-enroll-client
StateDirectory=ah/enrollment-daemon
StateDirectoryMode=0750
WorkingDirectory=/var/lib/ah/enrollment-daemon
Restart=on-failure
RestartSec=2s
NoNewPrivileges=false
ProtectHome=tmpfs
ReadWritePaths=/var/lib/ah/enrollment-daemon /home/agent
BindPaths=/home/agent
SystemCallFilter=@system-service @chown
SystemCallFilter=~@resources
CapabilityBoundingSet=CAP_CHOWN CAP_DAC_OVERRIDE CAP_SETUID CAP_SETGID
AmbientCapabilities=CAP_CHOWN

[Install]
WantedBy=multi-user.target
UNIT
  } | install -D -m 0644 /dev/stdin /etc/systemd/system/ah-enrollment-daemon.service

  systemctl enable ah-bootstrap.service ah-enrollment-daemon.service || true
  ;;

*)
  echo "devcontainer-install-ah-daemon: unknown AH_PID_1_STRATEGY='$PID_1_STRATEGY'"
  exit 1
  ;;
esac

echo "devcontainer-install-ah-daemon: done."
