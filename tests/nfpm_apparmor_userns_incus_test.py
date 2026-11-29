#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The nFPM agent-harbor app starts under its AppArmor profile on Ubuntu 24.04 (BPP-M2p).

Ubuntu 24.04 sets kernel.apparmor_restrict_unprivileged_userns=1: an
unconfined program may not create a user namespace, and Chromium's sandbox
needs one. The agent-harbor package installs an AppArmor profile
(packaging/nfpm/desktop/apparmor/agent-harbor, loaded by
packaging/nfpm/scripts/postinstall.sh) that leaves the app unconfined and
allows `userns`, as electron-builder's own profile did. A container cannot
show this: it has no AppArmor of its own to load the profile into
(scripts/verify-electron-linux.sh --deb checks only that the parser accepts
it). This test boots a real Ubuntu 24.04 kernel in an Incus virtual machine
that it creates and always deletes, and checks there, in order:

1. the restriction is on, and an ordinary unconfined user cannot create a user
   namespace (the control that makes the rest meaningful);
2. agent-harbor, agent-harbor-fs and agent-harbor-ai-tools install from the
   given directory with recommends off, and the profile is installed in
   /etc/apparmor.d and loaded into the kernel;
3. postinstall.sh left chrome-sandbox 0755 (root may create namespaces, so
   the namespace sandbox is the one in use);
4. an ordinary user starts the app with /usr/bin/agent-harbor-gui under a
   headless sway, with the sandbox; after 15 seconds its Electron process
   runs from the activated payload, labelled `agent-harbor (unconfined)`, and
   one of its children is in a user namespace of its own (the sandbox);
5. the negative control: with the profile unloaded, the same start fails
   (the app exits, or no child gets a namespace), so step 4 passed because of
   the profile.

Opt-in: AH_NFPM_APPARMOR_INCUS_TEST=1 and AH_NFPM_APPARMOR_INCUS_PACKAGES=<dir>
holding the three .deb files (nFPM names), a build that carries the real
Electron app (scripts/build-lightweight-packages.sh deb all). It needs a host
with Incus and KVM (`just test-nfpm-apparmor-userns-incus <dir>`).

The VM is driven over SSH, not `incus exec`: `incus exec` needs incusd to put
incus-agent on the VM's config drive, and an incusd without it (NixOS's
incus-lts 7.0.0 on home-pc logs "incus-agent not found, skipping its
inclusion in the VM config drive") gives a VM that `incus exec` cannot enter,
and whose cloud-init finds no `cloud-init.*` keys either. So the run hands
cloud-init a NoCloud seed instead, an ISO labelled `cidata` attached as a
disk (made with cloud-utils' cloud-localds; NoCloud:
https://docs.cloud-init.io/en/latest/reference/datasources/nocloud.html).
It installs openssh-server (the `/cloud` image has none), a one-time SSH key
made for the run, and a static address on the
Incus bridge, because the bridge's DHCP may be filtered by the host's
firewall (as in tests/linux_appimage_runtime_incus.py). Nothing on the host
changes but the VM itself. Processes in the VM are ended by PID: only the
ones this test started.

No mocks: the real packages, a real kernel with AppArmor, the real profile.
"""

from __future__ import annotations

import ipaddress
import json
import os
from pathlib import Path
import random
import shlex
import shutil
import signal
import subprocess
import tempfile
import time
import unittest
import uuid

IMAGE = "images:ubuntu/24.04/cloud"
LIMITS = {"limits.cpu": "4", "limits.memory": "8GiB", "security.secureboot": "false"}
PACKAGE_NAMES = ("agent-harbor", "agent-harbor-fs", "agent-harbor-ai-tools")
DNS_FALLBACK = "1.1.1.1"

# Run as root in the VM, with the packages in /tmp/pkg. Every check fails the
# run with a FAILED line; the evidence lines start with EVIDENCE.
GUEST_SCRIPT = r'''
set -euo pipefail
fail() { echo "FAILED: $*" >&2; exit 1; }
evidence() { echo "EVIDENCE $*"; }
export DEBIAN_FRONTEND=noninteractive

echo "[1/5] The kernel restricts unprivileged user namespaces..."
# The image is minimal: AppArmor's userspace (apparmor_parser, which
# postinstall.sh loads the profile with, and aa-enabled), sway and the CA
# certificates are installed first, as an Ubuntu 24.04 desktop has them.
apt-get -o Acquire::ForceIPv4=true -qq update
apt-get -o Acquire::ForceIPv4=true install -y -qq --no-install-recommends apparmor sway ca-certificates >/dev/null
sysctl -w kernel.apparmor_restrict_unprivileged_userns=1 >/dev/null
[ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns)" = 1 ] || fail "the restriction is off"
aa-enabled -q || fail "AppArmor is not enabled"
id gui-check >/dev/null 2>&1 || useradd -m gui-check
if runuser -u gui-check -- unshare --user --map-root-user true 2>/dev/null; then
  fail "an unconfined user created a user namespace: the restriction is not in effect, the test would prove nothing"
fi
evidence "restrict_unprivileged_userns=1 kernel=$(uname -r)"

echo "[2/5] Installing agent-harbor, agent-harbor-fs and agent-harbor-ai-tools..."
apt-get -o Acquire::ForceIPv4=true install -y -qq --no-install-recommends /tmp/pkg/*.deb
ah --version
[ -f /etc/apparmor.d/agent-harbor ] || fail "postinstall.sh did not install /etc/apparmor.d/agent-harbor"
grep -qx 'agent-harbor (unconfined)' /sys/kernel/security/apparmor/profiles ||
  fail "the agent-harbor profile is not loaded: $(grep agent-harbor /sys/kernel/security/apparmor/profiles || true)"
evidence "profile loaded: agent-harbor (unconfined)"

echo "[3/5] chrome-sandbox mode..."
root="$(sed -n "s/.*\"root\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p" /var/lib/agent-harbor/current.json 2>/dev/null | head -n 1)"
[ -n "$root" ] || root="$(readlink -f /var/lib/agent-harbor/current)"
app="${root}/opt/agent-harbor/electron"
got="$(stat -c "%a %U" "${app}/chrome-sandbox")"
[ "$got" = "755 root" ] || fail "${app}/chrome-sandbox is ${got}, not 755 root"
evidence "chrome-sandbox ${got}"

runtime=/run/gui-check-runtime
mkdir -p "$runtime" && chown gui-check "$runtime" && chmod 700 "$runtime"
as_user() {
  runuser -u gui-check -- env XDG_RUNTIME_DIR="$runtime" WLR_BACKENDS=headless WLR_RENDERER=pixman \
    WLR_LIBINPUT_NO_DEVICES=1 "$@"
}
as_user sway -c /dev/null >/tmp/sway.log 2>&1 &
sway_pid=$!
for _ in $(seq 1 50); do [ -S "${runtime}/wayland-1" ] && break; sleep 0.2; done
[ -S "${runtime}/wayland-1" ] || { cat /tmp/sway.log; fail "sway did not start"; }

# Chromium rewrites its children's command lines into one space-separated
# string (its SetProcessTitle), so the executable is the first word.
argv0() { tr "\0" " " <"$1/cmdline" 2>/dev/null | cut -d " " -f 1; }
ptype() { tr "\0" " " <"$1/cmdline" 2>/dev/null | grep -o -m1 -- "--type=[a-z-]*" || echo browser; }
# The Electron executable: agent-harbor-gui.bin behind the dispatcher script,
# or agent-harbor-gui itself in an app built before the dispatcher.
is_electron() { case "$(argv0 "$1")" in "${app}/agent-harbor-gui.bin" | "${app}/agent-harbor-gui") return 0 ;; esac; return 1; }
# Start the app; print "<pid> <label> <sandboxed children>" of its Electron
# process after 15 seconds, or "exited <status>".
start_app() {
  local log="$1" gui status=0 proc main="" label children=0 own_ns
  as_user env WAYLAND_DISPLAY=wayland-1 /usr/bin/agent-harbor-gui --ozone-platform=wayland --disable-gpu \
    >"$log" 2>&1 &
  gui=$!
  sleep 15
  if ! kill -0 "$gui" 2>/dev/null; then
    wait "$gui" || status=$?
    echo "exited ${status}"
    return 0
  fi
  for proc in /proc/[0-9]*; do
    is_electron "$proc" || continue
    [ "$(ptype "$proc")" = browser ] && main="${proc#/proc/}"
  done
  if [ -z "$main" ]; then
    ps -eo pid,ppid,user,args | grep -i -E "agent-harbor|electron" | grep -v grep | cut -c1-240 >&2
    echo "nomain"
    kill "$gui" 2>/dev/null || true
    return 0
  fi
  label="$(tr -d "\0" <"/proc/${main}/attr/current" | sed 's/ *$//')"
  own_ns="$(readlink "/proc/${main}/ns/user")"
  for proc in /proc/[0-9]*; do
    is_electron "$proc" || continue
    ns="$(readlink "$proc/ns/user" 2>/dev/null || echo unreadable)"
    echo "process ${proc#/proc/} $(ptype "$proc") ${ns}" \
      "$(tr -d "\0" <"$proc/attr/current" 2>/dev/null)" >&2
    [ "$ns" != "$own_ns" ] && children=$((children + 1))
  done
  echo "${main} ${label// /_} ${children}"
  # End the app: the process this script started and the Electron processes
  # under it, by PID.
  kill "$gui" "$main" 2>/dev/null || true
  for _ in $(seq 1 25); do kill -0 "$main" 2>/dev/null || break; sleep 0.2; done
}

echo "[4/5] Starting the app with the profile loaded..."
read -r main label sandboxed <<<"$(start_app /tmp/gui.log)"
if [ "$main" = exited ] || [ "$main" = nomain ]; then
  tail -n 60 /tmp/gui.log
  fail "the app did not keep running under the profile (${main} ${label:-})"
fi
[ "$label" = "agent-harbor_(unconfined)" ] || fail "the app runs as '${label}', not under the agent-harbor profile"
[ "$sandboxed" -ge 1 ] || { tail -n 60 /tmp/gui.log; fail "no Electron child runs in a user namespace of its own"; }
evidence "with the profile: pid ${main}, label agent-harbor (unconfined), ${sandboxed} sandboxed children"

echo "[5/5] Negative control: the same start with the profile unloaded..."
apparmor_parser -R /etc/apparmor.d/agent-harbor
! grep -q '^agent-harbor ' /sys/kernel/security/apparmor/profiles || fail "the profile is still loaded"
read -r main label sandboxed <<<"$(start_app /tmp/gui-control.log)"
apparmor_parser -r /etc/apparmor.d/agent-harbor
if [ "$main" != exited ] && [ "$main" != nomain ] && [ "${sandboxed:-0}" -ge 1 ]; then
  fail "without the profile the app still started with a sandboxed child: the profile is not what made step 4 pass"
fi
evidence "without the profile: ${main} ${label:-} $(grep -m1 -i -E 'sandbox|namespace' /tmp/gui-control.log || true)"
kill "$sway_pid" 2>/dev/null || true
echo "PASSED"
'''


def incus(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(["incus", *args], capture_output=True, text=True)
    if check and result.returncode:
        raise RuntimeError(f"incus {shlex.join(args)} failed ({result.returncode}): {result.stderr.strip()}")
    return result


def free_bridge_address() -> tuple[str, str, str]:
    """A free address on the default profile's bridge: (address/prefix, gateway, network name)."""
    profile = json.loads(incus("query", "/1.0/profiles/default").stdout)
    network = profile["devices"]["eth0"]["network"]
    gateway_cidr = incus("network", "get", network, "ipv4.address").stdout.strip()
    interface = ipaddress.ip_interface(gateway_cidr)
    leased = {row.split(",")[2] for row in incus("network", "list-leases", network, "-f", "csv").stdout.splitlines()
              if row.count(",") >= 2}
    hosts = [str(host) for host in interface.network.hosts()][-56:-6]
    random.shuffle(hosts)
    for host in hosts:
        if host in leased or host == str(interface.ip):
            continue
        # Nothing on the bridge may already answer at this address.
        if subprocess.run(["ping", "-c1", "-W1", host], capture_output=True).returncode:
            return f"{host}/{interface.network.prefixlen}", str(interface.ip), network
    raise RuntimeError(f"no free address on {network}")


class AppArmorUsernsIncusTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        if os.environ.get("AH_NFPM_APPARMOR_INCUS_TEST") != "1":
            raise unittest.SkipTest("opt-in: AH_NFPM_APPARMOR_INCUS_TEST=1 (needs Incus with KVM)")
        source = Path(os.environ.get("AH_NFPM_APPARMOR_INCUS_PACKAGES", ""))
        if not source.is_dir():
            raise AssertionError("AH_NFPM_APPARMOR_INCUS_PACKAGES must name the directory of the three .deb files")
        cls.packages = []
        for name in PACKAGE_NAMES:
            found = sorted(source.glob(f"{name}_[0-9]*_amd64.deb"))
            if len(found) != 1:
                raise AssertionError(f"expected one {name} .deb in {source}, found {[p.name for p in found]}")
            cls.packages += found
        for tool in ("incus", "ssh", "scp", "ssh-keygen", "ping", "cloud-localds"):
            if not shutil.which(tool):
                raise AssertionError(f"{tool} is not on PATH")

    def test_the_app_starts_under_the_shipped_profile(self) -> None:
        work = Path(tempfile.mkdtemp(prefix="nfpm-apparmor-incus-"))
        self.addCleanup(shutil.rmtree, work, True)
        name = f"ah-bpp-m2p-apparmor-{uuid.uuid4().hex[:8]}"
        key = work / "key"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)], check=True)
        address, gateway, _network = free_bridge_address()
        host = address.split("/")[0]
        # The `/cloud` image has cloud-init but no SSH server: cloud-init
        # installs it (over the static address below) before its final stage.
        user_data = ("#cloud-config\npackage_update: true\npackages: [openssh-server]\nusers:\n  - name: tester\n    sudo: ALL=(ALL) NOPASSWD:ALL\n"
                     f"    shell: /bin/bash\n    ssh_authorized_keys:\n      - {key.with_suffix('.pub').read_text().strip()}\n")
        network_config = (f"version: 2\nethernets:\n  primary:\n    match:\n      name: \"en*\"\n"
                          f"    addresses: [{address}]\n    routes:\n      - to: default\n        via: {gateway}\n"
                          f"    nameservers:\n      addresses: [{gateway}, {DNS_FALLBACK}]\n")
        ssh = ["-i", str(key), "-o", "StrictHostKeyChecking=no", "-o", f"UserKnownHostsFile={work / 'known_hosts'}",
               "-o", "ConnectTimeout=5", "-o", "BatchMode=yes"]

        def interrupted(signum, _frame):
            raise SystemExit(128 + signum)

        previous = {signum: signal.signal(signum, interrupted) for signum in (signal.SIGINT, signal.SIGTERM,
                                                                              signal.SIGHUP)}
        created = False
        try:
            for file_name, text in (("user-data", user_data), ("network-config", network_config),
                                    ("meta-data", f"instance-id: {name}\nlocal-hostname: {name}\n")):
                (work / file_name).write_text(text)
            seed = work / "seed.iso"
            subprocess.run(["cloud-localds", "-N", str(work / "network-config"), str(seed), str(work / "user-data"),
                            str(work / "meta-data")], check=True, capture_output=True)
            limits = [option for key_, value in LIMITS.items() for option in ("-c", f"{key_}={value}")]
            incus("init", IMAGE, name, "--vm", *limits)
            created = True
            incus("config", "device", "add", name, "cidata", "disk", f"source={seed}")
            incus("start", name)
            deadline = time.monotonic() + 600
            while subprocess.run(["ssh", *ssh, f"tester@{host}", "cloud-init", "status", "--wait"],
                                 capture_output=True).returncode:
                if time.monotonic() > deadline:
                    raise AssertionError(f"the VM did not accept SSH at {host} within 600 s")
                time.sleep(5)
            subprocess.run(["ssh", *ssh, f"tester@{host}", "mkdir", "-p", "/tmp/pkg"], check=True)
            subprocess.run(["scp", "-q", *ssh, *map(str, self.packages), f"tester@{host}:/tmp/pkg/"], check=True)
            result = subprocess.run(["ssh", *ssh, f"tester@{host}", "sudo", "bash", "-s"], input=GUEST_SCRIPT,
                                    capture_output=True, text=True, timeout=1800)
            evidence = Path(os.environ.get("AH_NFPM_APPARMOR_INCUS_EVIDENCE", work))
            evidence.mkdir(parents=True, exist_ok=True)
            (evidence / "guest.log").write_text(result.stdout + result.stderr)
            print("\n".join(line for line in result.stdout.splitlines() if line.startswith(("[", "EVIDENCE"))))
            print(result.stderr[-4000:])
            self.assertEqual(result.returncode, 0, result.stderr[-4000:])
            self.assertIn("PASSED", result.stdout)
            self.assertIn("EVIDENCE profile loaded: agent-harbor (unconfined)", result.stdout)
        finally:
            if created:
                incus("delete", "--force", name, check=False)
            for signum, handler in previous.items():
                signal.signal(signum, handler)
            self.assertNotEqual(incus("info", name, check=False).returncode, 0, f"the VM {name} was not deleted")


if __name__ == "__main__":
    unittest.main(verbosity=2)
