#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Prerequisites of the FUSE harnesses (`just ci-fuse-harness`, `just
# ci-pjdfstest`, every `scripts/test-fuse-*.sh`).
#
# Prints one line per capability and exits non-zero if any is missing, so "this
# runner cannot mount FUSE" is one readable line rather than a harness dying at
# its first mount with `fusermount3: mount failed: Permission denied`.
#
# With --provision it supplies the two things a fresh runner can lack but its
# own passwordless sudo can fix: the `user_allow_other` line in /etc/fuse.conf,
# and the /dev/fuse node. It only acts when sudo works non-interactively.
#
# Why `user_allow_other` matters: several harnesses mount as the unprivileged
# runner user and then reach the mount through `sudo` (the control-plane harness
# runs the control CLI with `sudo -E`, and pjdfstest runs `prove` under sudo).
# Without `allow_other` a FUSE mount is reachable only by the mounting user —
# root included — so those steps cannot see their own mount. fusermount3 refuses
# `allow_other` for a non-root user unless /etc/fuse.conf opts in:
#
#   fusermount3: option allow_other only allowed if 'user_allow_other' is set
#                in /etc/fuse.conf
#
# Measured on the ephemeral Incus runner image (vmh-linux-runner, Debian
# bookworm): /dev/fuse is present and fusermount3 is setuid root, so the runner
# user CAN mount FUSE — but the shipped /etc/fuse.conf has `user_allow_other`
# commented out, which is the only thing standing between those runners and a
# green FUSE suite. Enabling it in the image recipe would be the better
# long-term home for this; --provision makes the suite runnable today.
set -uo pipefail

provision=0
[[ "${1:-}" == "--provision" ]] && provision=1

missing=0
report() { # report <ok|MISSING> <name> <detail>
  printf '%-8s %-30s %s\n' "$1" "$2" "$3"
  [[ "$1" == ok ]] || missing=1
}

have_sudo() { sudo -n true 2>/dev/null; }

if ((provision)); then
  if [[ ! -e /dev/fuse ]] && have_sudo; then
    sudo -n modprobe fuse 2>/dev/null || true
    [[ -e /dev/fuse ]] || sudo -n mknod /dev/fuse c 10 229 2>/dev/null || true
    [[ -e /dev/fuse ]] && sudo -n chmod 666 /dev/fuse 2>/dev/null || true
  fi
  if ! grep -q '^user_allow_other' /etc/fuse.conf 2>/dev/null; then
    if have_sudo; then
      sudo -n sh -c "printf 'user_allow_other\n' >> /etc/fuse.conf" 2>/dev/null || true
    fi
  fi
fi

if [[ -c /dev/fuse ]]; then
  report ok "/dev/fuse" "$(stat -c '%A %u:%g' /dev/fuse)"
else
  report MISSING "/dev/fuse" "absent (try --provision on a runner with sudo)"
fi

# `fusermount3` must be able to escalate. On NixOS only the setuid wrapper in
# /run/wrappers/bin can; the plain store binary is 0555 and fails with EPERM.
# The dev shell prepends that directory (nix/devshell.nix), so report which one
# a harness would actually get.
fm="$(command -v fusermount3 2>/dev/null || true)"
if [[ -z "$fm" ]]; then
  report MISSING "fusermount3" "not on PATH"
elif [[ -u "$fm" ]]; then
  report ok "fusermount3 setuid" "$fm"
else
  report MISSING "fusermount3 setuid" "$fm is not setuid ($(stat -c %A "$fm"))"
fi

if grep -q '^user_allow_other' /etc/fuse.conf 2>/dev/null; then
  report ok "user_allow_other" "/etc/fuse.conf"
else
  report MISSING "user_allow_other" "not set in /etc/fuse.conf (try --provision)"
fi

# The decisive check: actually mount FUSE, as this user, with the options the
# host passes. Everything above can look right and the mount still be refused —
# the systemd sandbox on the persistent NixOS runners denies it with EACCES no
# matter where the mountpoint lives, because its
# `CapabilityBoundingSet=CAP_SYS_ADMIN` strips the DAC bypass fusermount3
# needs. See
# issues/2026-10-12-fuse-mounts-are-impossible-inside-the-systemd-runners-sandbox.md
if ! command -v python3 >/dev/null 2>&1; then
  # Never skip the decisive check silently: a green report that never tried to
  # mount is exactly the vacuous pass this script exists to prevent.
  report MISSING "mount probe" "python3 not on PATH, cannot run the mount probe"
elif [[ ! -c /dev/fuse || -z "$fm" ]]; then
  report MISSING "mount probe" "not attempted: /dev/fuse or fusermount3 missing (see above)"
else
  probe_out="$(
    python3 - "$fm" <<'PY' 2>&1
import os, socket, subprocess, sys, tempfile
fm = sys.argv[1]
d = tempfile.mkdtemp(prefix="fuse-prereq-")
a, b = socket.socketpair()
env = dict(os.environ, _FUSE_COMMFD=str(b.fileno()))
try:
    p = subprocess.run(
        [fm, "-o", "fsname=agentharborfs,subtype=agentharborfs,"
                   "default_permissions,allow_other", "--", d],
        env=env, pass_fds=(b.fileno(),), capture_output=True, text=True, timeout=25)
except Exception as exc:  # noqa: BLE001 - reported, not raised
    print("probe could not run: %s" % exc); raise SystemExit(1)
if p.returncode == 0:
    subprocess.run([fm, "-u", d], capture_output=True)
    try: os.rmdir(d)
    except OSError: pass
    raise SystemExit(0)
print((p.stderr.strip().splitlines() or ["unknown failure"])[-1])
try: os.rmdir(d)
except OSError: pass
raise SystemExit(1)
PY
  )" && report ok "mount FUSE as $(id -un)" "allow_other accepted" ||
    report MISSING "mount FUSE as $(id -un)" "$probe_out"
fi

if ((missing)); then
  echo "FUSE prerequisites are missing; the fuse harnesses cannot mount here." >&2
  exit 1
fi
