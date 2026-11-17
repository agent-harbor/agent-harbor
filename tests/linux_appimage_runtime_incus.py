#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Run the real AppImage, with its own type-2 runtime, against a real systemd --user.

specs/Agent-Harbor-GUI.md § "Background Process Login Start From an AppImage",
Tests, "Real runtime" (BPP-M2i), and § "Our own AppImage runtime (design D)",
Tests, "Real runtime". home-pc's NixOS cannot run the image's Electron (no FHS
loader), and the operator's own `systemd --user` must never be used for a test,
so everything runs in a uniquely named, ephemeral Incus Ubuntu 24.04 system
container that this script creates and always deletes, also on failure or a
signal.

Before the container is created, the image's runtime is compared byte for byte
with our toolset's (`--toolset`, default .result/appimage-toolset): the image
must start with exactly `runtimes/runtime-x64`, our type2-runtime with the
teardown and extract-and-run cleanup fixes (scripts/appimage-toolset.py
verify-image).

Host side (default mode): create the container (unprivileged, limits.cpu=4,
limits.memory=8GiB, lowered CPU priority), give it an IPv4 route if the bridge's
DHCP does not answer (a static address on the bridge's subnet, set inside the
container only), install fuse3 (its setuid fusermount3; no libfuse 2: the
static runtime needs none, and the run checks that the container has no
libfuse.so.2; only the migration step installs libfuse 2, for the previous
build, whose runtime needs it, and removes it again before the build under
test starts), dbus-user-session, sway, waybar, zenity and Electron's libraries
with apt, push the image and these two scripts,
run this script with --inside as root in the container, pull its evidence and
delete the container. Nothing on the host is changed: no device, profile,
network, privilege or kernel setting. Unprivileged Incus containers already
carry /dev/fuse, and FUSE mounts work in them; the run fails with an explanation
when /dev/fuse is missing instead of adding it.

Container side (--inside): real logins. `runuser -l` under pam_systemd opens a
`user`-class Wayland session, which starts user@1000.service. Two kinds of
session are used, because rule 4 of the spec depends on which one the user has:

- The systemd-managed session (most of the run). Ubuntu 24.04 ships no
  systemd integration for sway (no sway-systemd, no uwsm), so this session is
  shaped like the one Ubuntu 24.04 does ship it for, GNOME (gnome-session-common
  46.0): a session leader like Ubuntu's run-systemd-session script starts a
  session target that BindsTo= and is Before= graphical-session.target, as
  gnome-session.target does, and the compositor (headless sway) and the panel
  (waybar, the StatusNotifier host) are user services PartOf= and Before= it,
  as GNOME Shell is. The compositor counts as started only once it has
  exported its display to the user manager. Logging out stops the session
  target, as GNOME's "Log Out" does. SESSION_UNITS and SESSION_SCRIPTS below
  hold the exact files.
- Ubuntu 24.04's own sway session: sway started by the login, whose stock
  /etc/sway/config.d/50-systemd-user.conf only imports the display, with
  waybar from its config. It never starts graphical-session.target, like Xfce,
  MATE, Cinnamon, Budgie, LXQt and i3 on that release. Logging out is
  `loginctl terminate-user`.

The GUI is started the way a launcher starts it, through `swaymsg exec`, with
the `--no-sandbox` of the image's .desktop entry. The user accepted the
licence before the test (the file AppRun checks exists) except where A15 is
tested. There is no audio device in the container, and the user manager's
environment.d sets AH_BACKGROUND_ALWAYS_ON_AUDIO=0. Processes are only ended
by PID: ones this script started, or their descendants.

What is checked, in order (each check and its evidence lands in evidence.json,
with unit text, `systemctl --user show`, journal, ps, mounts and extraction
listings per step):

1. FUSE mode. The GUI registers ExecStart=<image> --background-process (no
   `.mount_` path), ConditionFileIsExecutable=<image> and exactly
   APPIMAGELAUNCHER_DISABLE=1 and APPIMAGE_SILENT_INSTALL=1, and systemd reads
   back exactly those values; `install` prints "running: yes" (E2); the GUI
   starts no Tier 1 and every ah-background process is in the unit's cgroup,
   which holds one FUSE daemon; the tray item belongs to the unit's Tier 1; the
   GUI records the unit healthy. Tier 1 outlives the GUI. A second start exits
   0 with "already running". Licence (A15): with eulaAccepted removed, a start
   without APPIMAGE_SILENT_INSTALL shows zenity's licence dialog and, declined,
   exits 1 (the control), while the unit starts Tier 1 with no dialog, also at
   the next login. Re-login starts Tier 1 again (time to tray and the FUSE
   daemon's memory are measured; the page cache is warm). `systemctl --user
   stop` leaves no mount. An image without its execute bit, and a moved image,
   are skipped at login with no 203/EXEC, and a launch from the new place
   rewrites the unit.
2. Failed start (E2 detection). With the user manager's WAYLAND_DISPLAY pointing
   at no compositor, the unit's Tier 1 exits 1; `install` still reports
   "running: yes" (the unit is active when it asks), and at the end of the
   startup window the GUI records failed-to-start with exit code 1 against the
   image, read from `systemctl --user show`.
   Rule 4 (graphical session): the unit is PartOf= and After=
   graphical-session.target and installed into it (link under
   graphical-session.target.wants only); with --previous-image, the unit the
   previous build wrote at the same image path (default.target, no PartOf=;
   the previous build runs with libfuse 2 installed for that step only, its
   processes are ended after its unit's stop, and a dead mount its runtime
   leaves there is recorded, not counted: that runtime still has the
   teardown race) is rewritten and its default.target.wants link removed; every login start
   in the systemd-managed session succeeds the first time (NRestarts=0, no
   failure in the journal); every logout stops the unit before the
   compositor, without a failure.
3. Extract mode, with FUSE hidden inside the container (/dev/null bound over
   the container's /dev/fuse; the host's device is not touched). XDG_CACHE_HOME
   contains `%` and `$`, so the extraction base exercises the Environment=
   escaping (E3) through systemd itself. The GUI is started with the argument
   --appimage-extract-and-run, and later with APPIMAGE_EXTRACT_AND_RUN=1. The
   unit carries rule 6's six variables, the base is 0700, the runtime is the
   unit's main process and Tier 1 its child mapping the helper from the base,
   with NO_CLEANUP=1, APPIMAGE_EXTRACT_AND_RUN=1 and TMPDIR restored (unset).
   `install` prunes another image's unused extraction, keeps one a process
   uses, and prunes it once unused. The GUI quitting removes only its own
   extraction under /tmp. A second start exits 0 and keeps the extraction,
   which also survives logout and `systemctl --user stop`.

4. The fallback: in Ubuntu's own sway session the unit is installed into
   default.target and still starts at login; back in the systemd-managed
   session, the next start of the app moves it back.
5. The closing cycles (CLOSING_CYCLES, at least 10), in the systemd-managed
   session without the GUI: 4 logouts with `loginctl terminate-user`, each
   preceded by a login whose start must succeed the first time; 3
   `systemctl --user stop` of a healthy unit; and 3 rounds of
   `systemctl --user kill --kill-whom=all --signal=SIGTERM`, which send
   SIGTERM to Tier 1 and the FUSE daemon at once, the race of fact A19, after
   which Tier 1 is brought back for the next round. None may leave a dead
   FUSE mount (a `.mount_*` still listed with no process serving it,
   issues/2026-11-13-a-logout-can-leave-the-appimage-runtimes-fuse-mount-dead-in-tmp.org).

No dead mount is tolerated anywhere in the run: every logout, stop and kill
round is followed by the check, the GUI's own mounts in Ubuntu's sway session
included, and the run ends with it.

`--cycles-only` runs only the registration and the closing cycles of step 5
against the image, which must leave no dead mount; it isolates the dead-mount
verdict when an earlier step stops the full run.

The negative control (`--negative-control-runtime <unpatched runtime>`): the
same image with its runtime replaced by the given one (the same derivation
built without the teardown fix, `nix build .#appimage-runtime-x86_64.unpatched`)
runs only the registration and the closing cycles, and must leave at least one
dead mount over them; it counts each one and removes it with
`fusermount3 -u -z`. The control image is the test image's squashfs behind the
other runtime, so the runtime is the only difference.

Stand-ins, each because nothing real exists for it here: the systemd-managed
session's units, described above; the negative control's image, described
above (an unpatched build of the whole application would differ in more than
the runtime); the "other image" for
pruning is a copy of the image with bytes appended. The runtime and `install`
identify an extraction only by the MD5 of the image file, so a copy is another
image to both, and it is extracted by the real runtime (an older release would
need its own build). The failed start is a real Tier 1 that cannot reach a
compositor, caused through the user manager's environment. Sway's headless
backend stands in for a display. No mock replaces the runtime, AppRun, the
dispatcher, Electron, the helper, systemd or the StatusNotifier host.

Known outside BPP-M2i: the GUI shows its error page because `ah webui` exits 0
(issues/2026-10-22-the-gui-treats-the-normal-exit-of-ah-webui-as-a-crash.org),
so WebUI readiness is not required here; and Electron occasionally dies of
SIGILL at startup in this container
(issues/2026-11-13-the-electron-gui-sometimes-dies-of-sigill-in-its-allocator-at-startup.org);
the run then fails and names that issue.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import pwd
import random
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import linux_appimage_background_smoke as smoke  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
UBUNTU_IMAGE = "images:ubuntu/24.04"
CONTAINER_LIMITS = {"limits.cpu": "4", "limits.memory": "8GiB", "limits.cpu.priority": "1"}
PACKAGES = ["fuse3", "dbus-user-session", "sway", "waybar", "zenity", "libglib2.0-bin",
            "libnss3", "libgtk-3-0t64", "libgbm1", "libasound2t64", "libxss1", "libxtst6",
            "libatk-bridge2.0-0t64", "libdrm2", "libsecret-1-0", "libnotify4", "xdg-utils", "procps",
            "psmisc", "fonts-dejavu-core", "python3"]
# libfuse 2, which only the --previous-image build needs (see migration()).
LIBFUSE2_PACKAGE = "libfuse2t64"
CONTAINER_DIR = "/root/bpp"
CONTAINER_EVIDENCE = "/root/evidence"
SIGILL_ISSUE = "issues/2026-11-13-the-electron-gui-sometimes-dies-of-sigill-in-its-allocator-at-startup.org"
# The closing cycles: logouts (loginctl terminate-user), stops of a healthy
# unit, and `systemctl --user kill --kill-whom=all --signal=SIGTERM` rounds.
CLOSING_CYCLES = {"logouts": 4, "stops": 3, "kills": 3}
TOOLSET_LINK = ROOT / ".result/appimage-toolset"
# Priority for everything heavy the container runs; home-pc's desktop comes first.
LOW_PRIORITY = ["nice", "-n", "10", "ionice", "-c2", "-n7"]


# ---------------------------------------------------------------------------
# Host side
# ---------------------------------------------------------------------------

def incus(*args: str, check: bool = True, log=None) -> subprocess.CompletedProcess:
    result = subprocess.run(["incus", *args], text=True, capture_output=True)
    if log is not None:
        log.write(f"$ incus {shlex.join(args)}\n{result.stdout}{result.stderr}[exit {result.returncode}]\n")
        log.flush()
    if check and result.returncode:
        raise RuntimeError(f"incus {shlex.join(args)} failed ({result.returncode}): {result.stderr.strip()}")
    return result


def in_container(name: str, command: list[str], *, check: bool = True, log=None, environment=None):
    options = []
    for key, value in (environment or {}).items():
        options += ["--env", f"{key}={value}"]
    return incus("exec", name, *options, "--", *command, check=check, log=log)


def wait_until_booted(name: str, log) -> str:
    deadline = time.monotonic() + 180
    while time.monotonic() < deadline:
        state = in_container(name, ["systemctl", "is-system-running"], check=False, log=log).stdout.strip()
        if state in ("running", "degraded"):
            return state
        time.sleep(1)
    raise RuntimeError("the container's systemd did not finish booting within 180 s")


def ensure_network(name: str, dns_fallback: str, log) -> dict:
    """Give the container an IPv4 route and DNS, changing nothing outside it.

    The bridge's DHCP and DNS (dnsmasq on the host) may be filtered by the
    host's firewall, as on home-pc; then a free address on the bridge's subnet
    is set inside the container, and DNS falls back to `dns_fallback`."""
    record = {"method": "dhcp"}
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        if in_container(name, ["ip", "-4", "route", "show", "default"], log=log).stdout.strip():
            break
        time.sleep(1)
    else:
        instance = json.loads(incus("query", f"/1.0/instances/{name}", log=log).stdout)
        network = instance["expanded_devices"]["eth0"]["network"]
        gateway, prefix = incus("network", "get", network, "ipv4.address", log=log).stdout.strip().split("/")
        leased = {row.split(",")[2] for row in incus("network", "list-leases", network, "-f", "csv", log=log).stdout.splitlines()
                  if row.count(",") >= 2}
        stem = gateway.rsplit(".", 1)[0]
        candidates = [f"{stem}.{host}" for host in range(200, 251) if f"{stem}.{host}" not in leased]
        random.shuffle(candidates)
        for address in candidates:
            # Nothing on the bridge may already answer at this address.
            if subprocess.run(["ping", "-c1", "-W1", address], capture_output=True).returncode:
                break
        else:
            raise RuntimeError(f"no free address on {network}")
        in_container(name, ["ip", "addr", "add", f"{address}/{prefix}", "dev", "eth0"], log=log)
        in_container(name, ["ip", "route", "add", "default", "via", gateway], log=log)
        record = {"method": "static (bridge DHCP did not answer)", "network": network, "address": address,
                  "gateway": gateway}
    resolves = ["getent", "hosts", "archive.ubuntu.com"]
    if in_container(name, resolves, check=False, log=log).returncode:
        gateway = in_container(name, ["sh", "-c", "ip -4 route show default | awk '{print $3}'"], log=log).stdout.strip()
        for server in (gateway, dns_fallback):
            in_container(name, ["resolvectl", "dns", "eth0", server], log=log)
            in_container(name, ["resolvectl", "default-route", "eth0", "true"], log=log)
            if not in_container(name, resolves, check=False, log=log).returncode:
                record["dns"] = server
                break
        else:
            raise RuntimeError("the container cannot resolve archive.ubuntu.com")
    return record


def load_toolset_checker():
    """scripts/appimage-toolset.py, the post-build check, as a library."""
    import importlib.util

    spec = importlib.util.spec_from_file_location("appimage_toolset", ROOT / "scripts/appimage-toolset.py")
    module = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    sys.modules.setdefault("appimage_toolset", module)
    spec.loader.exec_module(module)
    return module


def check_image_runtime(image: Path, toolset: Path, control_runtime: Path | None, output: Path) -> tuple[Path, dict]:
    """Compare the image's runtime with our toolset's, byte for byte.

    For the negative control, write the control image (the image's squashfs
    behind `control_runtime`) to `output` and return it instead."""
    checker = load_toolset_checker()
    checker.verify_image(image, toolset, "x64")
    ours = (toolset / "runtimes/runtime-x64").read_bytes()
    record = {"toolset": str(toolset), "runtime_sha256": hashlib.sha256(ours).hexdigest(),
              "runtime_bytes": len(ours), "image_bytes": image.stat().st_size,
              "image_runtime": "byte for byte the toolset's runtime-x64"}
    if control_runtime is None:
        return image, record
    control = control_runtime.read_bytes()
    if control == ours:
        raise RuntimeError("the control runtime is our runtime; give the unpatched build")
    control_image = output / f"control-{image.name}"
    with image.open("rb") as source, control_image.open("wb") as target:
        target.write(control)
        source.seek(len(ours))
        shutil.copyfileobj(source, target)
    control_image.chmod(0o755)
    record.update({"control_runtime": str(control_runtime), "control_runtime_sha256": hashlib.sha256(control).hexdigest(),
                   "control_image": str(control_image)})
    return control_image, record


def run_host(image: Path, output: Path, dns_fallback: str, previous: Path | None = None,
             toolset: Path = TOOLSET_LINK, control_runtime: Path | None = None, cycles_only: bool = False) -> int:
    name = f"bpp-m2i-runtime-{uuid.uuid4().hex[:10]}"
    image, runtime_record = check_image_runtime(image, toolset.resolve(strict=True), control_runtime, output)
    with image.open("rb") as stream:
        image_sha256 = hashlib.file_digest(stream, "sha256").hexdigest()
    summary = {"container": name, "ubuntu_image": UBUNTU_IMAGE, "limits": CONTAINER_LIMITS, "privileged": False,
               "added_devices": [], "appimage": str(image), "appimage_sha256": image_sha256,
               "runtime": runtime_record, "negative_control": control_runtime is not None,
               "cycles_only": cycles_only or control_runtime is not None}
    if previous is not None:
        with previous.open("rb") as stream:
            summary["previous_appimage"] = str(previous)
            summary["previous_appimage_sha256"] = hashlib.file_digest(stream, "sha256").hexdigest()
    log = (output / "host.log").open("w")
    created = False
    inside_status = None

    def interrupted(signum, _frame):
        raise SystemExit(128 + signum)

    for signum in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, interrupted)
    try:
        limits = [option for key, value in CONTAINER_LIMITS.items() for option in ("-c", f"{key}={value}")]
        incus("init", UBUNTU_IMAGE, name, "--ephemeral", *limits, log=log)
        created = True
        incus("start", name, log=log)
        summary["boot_state"] = wait_until_booted(name, log)
        if in_container(name, ["test", "-c", "/dev/fuse"], check=False, log=log).returncode:
            raise RuntimeError("the unprivileged container has no /dev/fuse; this test adds no device and does "
                               "not raise privileges by itself (see the module docstring)")
        summary["privileged"] = incus("config", "get", name, "security.privileged", log=log).stdout.strip() == "true"
        summary["network"] = ensure_network(name, dns_fallback, log)
        apt = ("apt-get -o Acquire::ForceIPv4=true -q update && apt-get -o Acquire::ForceIPv4=true install -y -q "
               "--no-install-recommends " + " ".join(PACKAGES))
        with (output / "apt.log").open("w") as apt_log:
            result = subprocess.run(["incus", "exec", name, "--env", "DEBIAN_FRONTEND=noninteractive", "--",
                                     *LOW_PRIORITY, "sh", "-c", apt], stdout=apt_log, stderr=subprocess.STDOUT)
        if result.returncode:
            raise RuntimeError(f"apt failed ({result.returncode}); see {output / 'apt.log'}")
        account = in_container(name, ["getent", "passwd", "1000"], log=log).stdout.strip().split(":")
        user, home = account[0], account[5]
        container_image = f"{home}/Applications/{image.name}"
        in_container(name, ["runuser", "-u", user, "--", "mkdir", "-p", f"{home}/Applications"], log=log)
        incus("file", "push", "-q", str(image), f"{name}{container_image}", "--mode", "0755",
              "--uid", "1000", "--gid", "1000", log=log)
        container_previous = None
        if previous is not None:
            container_previous = f"{home}/Applications/.bpp-previous.AppImage"
            incus("file", "push", "-q", str(previous), f"{name}{container_previous}", "--mode", "0755",
                  "--uid", "1000", "--gid", "1000", log=log)
        in_container(name, ["mkdir", "-p", CONTAINER_DIR], log=log)
        for script in (Path(__file__).resolve(), Path(smoke.__file__).resolve()):
            incus("file", "push", "-q", str(script), f"{name}{CONTAINER_DIR}/{script.name}", log=log)
        with (output / "inside.log").open("w") as inside_log:
            inside_status = subprocess.run(
                ["incus", "exec", name, "--", *LOW_PRIORITY, "python3", "-I",
                 f"{CONTAINER_DIR}/{Path(__file__).name}", "--inside", "--image", container_image,
                 "--expected-sha256", image_sha256, "--evidence", CONTAINER_EVIDENCE,
                 *(["--previous-image", container_previous] if container_previous else []),
                 *(["--inside-negative-control"] if control_runtime is not None else []),
                 *(["--inside-cycles-only"] if cycles_only else [])],
                stdout=inside_log, stderr=subprocess.STDOUT).returncode
        summary["inside_exit_status"] = inside_status
    except BaseException as error:  # noqa: BLE001 - recorded, then re-raised after cleanup
        summary["error"] = f"{type(error).__name__}: {error}"
        raise
    finally:
        if created:
            try:
                incus("file", "pull", "-r", f"{name}{CONTAINER_EVIDENCE}", str(output), log=log)
            except RuntimeError as error:
                summary["evidence_pull_error"] = str(error)
            incus("delete", "--force", name, check=False, log=log)
        summary["container_deleted"] = incus("info", name, check=False, log=log).returncode != 0
        summary["leftover_instances"] = [row for row in incus("list", "-f", "csv", "-c", "n", log=log).stdout.split()
                                         if row == name]
        (output / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        log.close()
    if not summary["container_deleted"]:
        raise RuntimeError(f"the container {name} was not deleted")
    return inside_status or 0


# ---------------------------------------------------------------------------
# Container side
# ---------------------------------------------------------------------------

UNIT = smoke.UNIT_NAME
HELPER_SUFFIX = "/lib/ah-background/ah-background"
STATUS_FILE = ".config/agent-harbor-gui/background-process-status.json"
EULA_FILE = ".config/Agent Harbor/eulaAccepted"
GUI_ARGS = ["--no-sandbox", "--ozone-platform=wayland", "--disable-gpu"]
SWAY_SETTINGS = "output HEADLESS-1 mode 1280x800\nseat seat0 fallback true\nxwayland disable\ninclude /etc/sway/config.d/*\n"

# The systemd-managed desktop session (module docstring). Its units have the
# shape of Ubuntu 24.04's GNOME session (gnome-session-common 46.0): a session
# target that BindsTo= and is Before= graphical-session.target, like
# gnome-session.target, and the compositor and the shell's panel as user
# services that are PartOf= and Before= it, like org.gnome.Shell@wayland.service.
# The compositor is ready, as GNOME Shell is, only once it has exported its
# display to the user manager.
SESSION_UNITS = {
    "bpp-desktop.target": """[Unit]
Description=Test desktop session (shaped like gnome-session.target)
BindsTo=graphical-session.target
Before=graphical-session.target
Wants=graphical-session-pre.target
After=graphical-session-pre.target
Requires=bpp-compositor.service bpp-panel.service
After=bpp-compositor.service bpp-panel.service
""",
    "bpp-compositor.service": """[Unit]
Description=Test compositor, headless sway (in the place of org.gnome.Shell@wayland.service)
PartOf=graphical-session.target
Before=graphical-session.target
After=graphical-session-pre.target

[Service]
Type=exec
Environment=WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 XDG_CURRENT_DESKTOP=sway
ExecStart=/usr/bin/sway --unsupported-gpu -c %h/.config/sway/config-systemd
ExecStartPost=/usr/local/bin/bpp-export-display
ExecStopPost=/usr/bin/systemctl --user unset-environment WAYLAND_DISPLAY SWAYSOCK XDG_CURRENT_DESKTOP
""",
    "bpp-panel.service": """[Unit]
Description=Test panel, waybar (the StatusNotifier host)
PartOf=graphical-session.target
Before=graphical-session.target
Requires=bpp-compositor.service
After=bpp-compositor.service

[Service]
Type=exec
ExecStart=/usr/bin/waybar
ExecStartPost=/bin/sh -c 'until busctl --user status org.kde.StatusNotifierWatcher >/dev/null 2>&1; do sleep 0.1; done'
""",
}
SESSION_SCRIPTS = {
    # Ready when the compositor's sockets exist; exported as a shell does
    # before its session target is reached.
    "bpp-export-display": """#!/bin/sh
until sock=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.*.sock 2>/dev/null | head -n1) && [ -n "$sock" ] \\
  && display=$(cd "$XDG_RUNTIME_DIR" && ls wayland-* 2>/dev/null | grep -v '\\.lock$' | head -n1) && [ -n "$display" ]; do
  sleep 0.1
done
exec systemctl --user set-environment "WAYLAND_DISPLAY=$display" "SWAYSOCK=$sock" XDG_CURRENT_DESKTOP=sway
""",
    # The session leader, shaped like Ubuntu 24.04's
    # /usr/share/xfce4/scripts/run-systemd-session (xfce4-session 4.18.3):
    # start the session target, wait while it is active, then wait for the
    # graphical units to finish stopping. (That script also restarts
    # graphical-session-pre.target, which systemd 255 refuses to start by hand;
    # the session target pulls it in instead.)
    "bpp-session-leader": """#!/bin/sh
set -e
systemctl --user start bpp-desktop.target
while systemctl --user --quiet is-active bpp-desktop.target; do sleep 1; done
while [ -n "$(systemctl --user --no-legend --state=deactivating list-units)" ]; do sleep 0.2; done
""",
}


class CheckFailed(RuntimeError):
    pass


def run(command: list[str], *, check: bool = True, timeout: float = 300, env=None) -> subprocess.CompletedProcess:
    result = subprocess.run(command, text=True, capture_output=True, timeout=timeout, env=env)
    if check and result.returncode:
        raise RuntimeError(f"{shlex.join(command)} failed ({result.returncode}): {result.stderr.strip()[-2000:]}")
    return result


def read(path: str | Path, binary: bool = False):
    try:
        return Path(path).read_bytes() if binary else Path(path).read_text(errors="replace")
    except OSError:
        return None


def executable(pid: int) -> str | None:
    try:
        return os.readlink(f"/proc/{pid}/exe")
    except OSError:
        return None


def environ(pid: int) -> dict[str, str]:
    data = read(f"/proc/{pid}/environ", binary=True) or b""
    pairs = (item.decode(errors="replace").partition("=") for item in data.split(b"\0") if b"=" in item)
    return {key: value for key, _, value in pairs}


def cmdline(pid: int) -> list[str]:
    data = read(f"/proc/{pid}/cmdline", binary=True) or b""
    return [part.decode(errors="replace") for part in data.split(b"\0")[:-1]]


def cgroup(pid: int) -> str | None:
    text = read(f"/proc/{pid}/cgroup") or ""
    return next((line.partition("::")[2] for line in text.splitlines() if line.startswith("0::")), None)


def mapped_paths(pid: int) -> set[str]:
    # Fields 1-5 never contain spaces; the path (field 6) may ("/tmp/.mount_Agent XXXX").
    found = set()
    for line in (read(f"/proc/{pid}/maps") or "").splitlines():
        fields = line.split(maxsplit=5)
        if len(fields) == 6:
            found.add(fields[5].removesuffix(" (deleted)"))
    return found


def rss_kib(pid: int) -> int | None:
    match = re.search(r"^VmRSS:\s+(\d+) kB", read(f"/proc/{pid}/status") or "", re.M)
    return int(match.group(1)) if match else None


def md5_of(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "md5").hexdigest()


class Inside:
    """The checks, run as root in the container against user 1000's session."""

    def __init__(self, image: Path, evidence: Path, previous: Path | None = None, negative_control: bool = False):
        account = pwd.getpwuid(1000)
        self.user, self.home = account.pw_name, Path(account.pw_dir)
        self.image = image
        self.previous = previous
        self.out = evidence
        self.out.mkdir(parents=True, exist_ok=True)
        self.work = self.home / "bpp"
        self.evidence: dict = {"image": str(image), "checks": [], "observations": {}, "measurements": {}}
        self.session_env: dict[str, str] = {}
        self.logins = 0
        self.started = time.time()
        # The negative control counts dead mounts instead of failing on them.
        self.negative_control = negative_control
        self.evidence["dead_mounts"] = []

    # -- recording -----------------------------------------------------------

    def check(self, name: str, passed: bool, details=None) -> None:
        self.evidence["checks"].append({"check": name, "passed": bool(passed), "details": details})
        self.save()
        if not passed:
            raise CheckFailed(f"{name}: {details}")

    def observe(self, name: str, value) -> None:
        self.evidence["observations"][name] = value
        self.save()

    def save(self) -> None:
        (self.out / "evidence.json").write_text(json.dumps(self.evidence, indent=2, default=str) + "\n")

    def snapshot(self, label: str, since: float) -> None:
        """Unit text, systemd's view, journal, processes, mounts and extractions."""
        directory = self.out / label
        directory.mkdir(parents=True, exist_ok=True)
        unit = read(self.unit_path)
        (directory / "unit.service").write_text(unit if unit is not None else "(no unit file)\n")
        (directory / "systemctl-show.txt").write_text(self.systemctl("show", UNIT, check=False).stdout)
        (directory / "systemctl-status.txt").write_text(self.systemctl("status", UNIT, "--no-pager", "-l", check=False).stdout)
        (directory / "journal.txt").write_text(self.journal(since))
        (directory / "ps.txt").write_text(run(["ps", "-u", self.user, "-ww", "-o", "pid,ppid,rss,etime,cgroup,args"],
                                              check=False).stdout)
        (directory / "mounts.txt").write_text("".join(line + "\n" for line in self.fuse_mounts()))
        listing = run(["sh", "-c", 'ls -la /tmp; for d in "$@"; do echo "== $d"; ls -la "$d"; done', "-",
                       *[str(path) for path in self.extraction_dirs()]], check=False)
        (directory / "extractions.txt").write_text(listing.stdout + listing.stderr)
        (directory / "tray.txt").write_text(json.dumps(self.tray_items_or_none()) + "\n")

    # -- the user's session -------------------------------------------------

    @property
    def unit_path(self) -> Path:
        return self.home / ".config/systemd/user" / UNIT

    def as_user(self, command: list[str], *, extra=None, check: bool = True, timeout: float = 300, popen=False,
                stdout=None):
        variables = {"HOME": str(self.home), "USER": self.user, "LANG": "C.UTF-8",
                     "PATH": "/usr/local/bin:/usr/bin:/bin", "XDG_RUNTIME_DIR": "/run/user/1000",
                     "DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/bus", **self.session_env, **(extra or {})}
        full = ["runuser", "-u", self.user, "--", "env", "-i", *[f"{k}={v}" for k, v in variables.items()], *command]
        if popen:
            return subprocess.Popen(full, stdout=stdout, stderr=subprocess.STDOUT, start_new_session=True)
        return run(full, check=check, timeout=timeout)

    def systemctl(self, *args: str, check: bool = True) -> subprocess.CompletedProcess:
        return self.as_user(["systemctl", "--user", *args], check=check)

    def unit_show(self) -> dict[str, str]:
        text = self.systemctl("show", UNIT, check=False).stdout
        return dict(line.split("=", 1) for line in text.splitlines() if "=" in line)

    def unit_property(self, interface: str, name: str):
        """A unit property through D-Bus, exactly as systemd holds it."""
        path = json.loads(self.as_user(["busctl", "--user", "--json=short", "call", "org.freedesktop.systemd1",
                                        "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager", "LoadUnit",
                                        "s", UNIT]).stdout)["data"][0]
        return json.loads(self.as_user(["busctl", "--user", "--json=short", "get-property",
                                        "org.freedesktop.systemd1", path, interface, name]).stdout)["data"]

    def journal(self, since: float) -> str:
        return run(["journalctl", "--no-pager", "-o", "short-precise", f"_UID={pwd.getpwnam(self.user).pw_uid}",
                    "--since", f"@{since:.3f}"], check=False).stdout

    def user_pids(self) -> list[int]:
        pids = []
        for entry in Path("/proc").glob("[0-9]*"):
            status = read(entry / "status") or ""
            match = re.search(r"^Uid:\s+(\d+)", status, re.M)
            if match and int(match.group(1)) == 1000:
                pids.append(int(entry.name))
        return pids

    def helper_processes(self) -> dict[int, list[str]]:
        found = {}
        for pid in self.user_pids():
            helpers = sorted(path for path in mapped_paths(pid) if path.endswith(HELPER_SUFFIX))
            if helpers:
                found[pid] = helpers
        return found

    def fuse_mounts(self) -> list[str]:
        return [line for line in (read("/proc/mounts") or "").splitlines()
                if " fuse." in line and "lxcfs" not in line]

    def extraction_dirs(self) -> list[Path]:
        bases = [Path("/tmp"), *getattr(self, "bases", [])]
        return [path for base in bases if base.is_dir() for path in sorted(base.glob("appimage_extracted_*"))]

    def tray_items_or_none(self):
        try:
            return self.tray_items()
        except Exception as error:  # noqa: BLE001 - a snapshot records what it can
            return f"unavailable: {error}"

    def tray_items(self) -> list[str]:
        result = self.as_user(["busctl", "--user", "--json=short", "get-property", smoke.WATCHER,
                               "/StatusNotifierWatcher", smoke.WATCHER, "RegisteredStatusNotifierItems"])
        return json.loads(result.stdout)["data"]

    def tray_owner_pids(self) -> list[int]:
        owners = []
        for item in self.tray_items():
            service = item.partition("/")[0]
            if not service.startswith(":"):
                service = json.loads(self.as_user(["busctl", "--user", "--json=short", "call", "org.freedesktop.DBus",
                                                   "/org/freedesktop/DBus", "org.freedesktop.DBus", "GetNameOwner",
                                                   "s", service]).stdout)["data"][0]
            owners.append(json.loads(self.as_user(["busctl", "--user", "--json=short", "call", "org.freedesktop.DBus",
                                                   "/org/freedesktop/DBus", "org.freedesktop.DBus",
                                                   "GetConnectionUnixProcessID", "s", service]).stdout)["data"][0])
        return owners

    def sway_tree(self) -> dict:
        return json.loads(self.as_user(["swaymsg", "-t", "get_tree"]).stdout)

    def login(self, kind: str = "systemd") -> float:
        """Open a real logind session running the desktop; return when it is up.

        `systemd`: the session leader starts bpp-desktop.target, which binds
        graphical-session.target and runs the compositor and the panel as
        user services (SESSION_UNITS, module docstring). `stock`: Ubuntu
        24.04's own sway session, which never starts graphical-session.target."""
        self.logins += 1
        label = f"login-{self.logins}-{kind}"
        began = time.time()
        if kind == "systemd":
            command = f"exec bpp-session-leader > {self.work}/{label}.log 2>&1"
        else:
            # --unsupported-gpu only skips sway's check for the proprietary
            # NVIDIA module, which the shared host kernel has loaded; nothing
            # renders on a GPU (pixman).
            command = ("exec env WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 "
                       f"XDG_CURRENT_DESKTOP=sway sway --unsupported-gpu > {self.work}/sway-{label}.log 2>&1")
        run(["systemd-run", f"--unit=bpp-{label}", "--collect", "-E", "XDG_SESSION_CLASS=user",
             "-E", "XDG_SESSION_TYPE=wayland", "-E", f"XDG_SESSION_DESKTOP={'bpp' if kind == 'systemd' else 'sway'}",
             "runuser", "-l", self.user, "-c", command])
        self.session_env = {}
        self.session_kind = kind

        def imported():
            text = self.as_user(["systemctl", "--user", "show-environment"], check=False).stdout
            values = dict(line.split("=", 1) for line in text.splitlines() if "=" in line)
            if values.get("WAYLAND_DISPLAY") and values.get("SWAYSOCK"):
                return {"WAYLAND_DISPLAY": values["WAYLAND_DISPLAY"], "SWAYSOCK": values["SWAYSOCK"]}
            return None

        self.session_env = smoke.wait_for("the session's compositor in the user manager", imported, timeout=60)
        smoke.wait_for("the StatusNotifier host", lambda: self.as_user(
            ["busctl", "--user", "status", smoke.WATCHER], check=False).returncode == 0, timeout=60)
        sessions = run(["loginctl", "list-sessions", "--no-legend"]).stdout.split()
        session = run(["loginctl", "show-session", sessions[0], "-p", "Class", "-p", "Type", "-p", "State"]).stdout
        def graphical_state() -> str:
            return self.as_user(["systemctl", "--user", "is-active", "graphical-session.target"],
                                check=False).stdout.strip()

        graphical = graphical_state()
        if kind == "systemd":
            # The tray watcher is on the bus before waybar's ExecStartPost
            # returns, and the session target, then graphical-session.target,
            # start only after that, so the target can still be inactive here
            # (seen under host load in the review run of 2026-11-15). Wait for
            # the leader's `systemctl start bpp-desktop.target` to finish; the
            # check below stays as strict.
            try:
                graphical = smoke.wait_for("graphical-session.target to be reached", lambda: (
                    lambda state: state if state == "active" else None)(graphical_state()), timeout=60)
            except RuntimeError:
                graphical = graphical_state()
        self.check(f"{label}: graphical-session.target is {'active' if kind == 'systemd' else 'not started'}",
                   (graphical == "active") == (kind == "systemd"), graphical)
        self.observe(label, {"session": session.split(), "began": began, "session_env": self.session_env,
                             "graphical_session_target": graphical})
        return began

    def logout(self, terminate: bool = False) -> float:
        """Log out as the session's desktop does; return when the user manager is gone.

        `systemd`: stop bpp-desktop.target (GNOME's "Log Out" stops its session
        targets the same way, through gnome-session-shutdown.target); the
        session leader then exits, logind closes the session and stops the user
        manager. `stock`, or `terminate`: `loginctl terminate-user`. Then no
        dead FUSE mount may be left."""
        began = time.time()
        self.logouts = getattr(self, "logouts", 0) + 1
        manager_up = run(["systemctl", "is-active", "user@1000.service"], check=False).stdout.strip() == "active"
        if getattr(self, "session_kind", None) == "systemd" and manager_up and not terminate:
            self.systemctl("stop", "bpp-desktop.target", check=False)
        else:
            run(["loginctl", "terminate-user", self.user], check=False)
        try:
            smoke.wait_for("the user manager to stop", lambda: run(
                ["systemctl", "show", "user@1000.service", "-p", "ActiveState", "--value"]).stdout.strip()
                in ("inactive", "failed"), timeout=60)
            smoke.wait_for("every process of the user to exit", lambda: not self.user_pids(), timeout=30)
        except RuntimeError as error:
            # Recorded, then ended for good, so the next step starts clean.
            self.observe(f"logout at {began:.0f} did not finish by itself", str(error))
            run(["loginctl", "terminate-user", self.user], check=False)
            smoke.wait_for("every process of the user to exit", lambda: not self.user_pids(), timeout=60)
        self.session_env = {}
        self.check_no_dead_mount(f"logout {self.logouts} ({'terminate-user' if terminate else self.session_kind})")
        return began

    def dead_mounts(self) -> list[str]:
        return [state["mount"] for state in self.mount_states() if "not connected" in state["stat"]]

    def check_no_dead_mount(self, label: str) -> None:
        """No step may leave a dead FUSE mount (design D, change 3).

        Each dead mount is recorded with the step that left it and removed
        (lazily), so the next step starts clean. The negative control counts
        them instead of failing."""
        dead = self.dead_mounts()
        for mount in dead:
            self.evidence["dead_mounts"].append({"step": label, "mount": mount})
            run(["fusermount3", "-u", "-z", mount], check=False)
        if self.negative_control:
            self.observe(f"{label}: dead FUSE mounts", dead)
        else:
            self.check(f"{label}: no dead FUSE mount", not dead, dead)

    def unit_journal_lines(self, since: float) -> list[str]:
        return [line for line in self.journal(since).splitlines() if f"{UNIT}:" in line or f" {UNIT} " in line
                or "bpp-compositor.service" in line]

    def check_first_start(self, label: str, since: float) -> None:
        """Rule 4: the login start runs once the display is exported, and succeeds the first time."""
        show = self.unit_show()
        failures = [line for line in self.unit_journal_lines(since)
                    if f"{UNIT}: Main process exited" in line or f"{UNIT}: Failed with result" in line
                    or f"{UNIT}: Scheduled restart job" in line]
        self.check(f"{label}: the login start succeeds the first time",
                   show.get("NRestarts") == "0" and not failures,
                   {"NRestarts": show.get("NRestarts"), "failures": failures})

    def check_clean_logout(self, label: str, since: float) -> None:
        """Rule 4: at logout the unit stops, through PartOf=, before the compositor, without failing."""
        lines = self.unit_journal_lines(since)
        stopped = next((index for index, line in enumerate(lines) if f"Stopped {UNIT}" in line), None)
        compositor = next((index for index, line in enumerate(lines) if "Stopping bpp-compositor.service" in line), None)
        # The SIGTERM of the stop itself is no failure; a non-zero exit (Tier 1
        # losing its display) or a failed result is.
        failures = [line for line in lines if re.search(rf"{re.escape(UNIT)}: (Main process exited, code=exited, "
                                                          r"status=[1-9]|Failed with result)", line)]
        self.check(f"{label}: logout stops the unit before the compositor, without a failure",
                   stopped is not None and compositor is not None and stopped < compositor and not failures,
                   lines[-12:])

    # -- the GUI -------------------------------------------------------------

    def launch_gui(self, name: str, image: Path, args: list[str], extra=None) -> dict:
        """Start the GUI through sway, as a launcher does; wait for install's answer."""
        log = self.work / f"gui-{name}.log"
        script = self.work / f"launch-{name}.sh"
        assignments = " ".join(f"{key}={shlex.quote(value)}" for key, value in (extra or {}).items())
        command = shlex.join([str(image), *args])
        # Not exec: the shell records how the runtime ended (132 is SIGILL).
        script.write_text(f"#!/bin/sh\n{'env ' + assignments + ' ' if assignments else ''}{command} > {log} 2>&1\n"
                          f'echo "bpp-launch: exit status $?" >> {log}\n')
        script.chmod(0o755)
        os.chown(script, 1000, 1000)
        began = time.time()
        self.as_user(["swaymsg", "exec", str(script)])

        def answered():
            text = read(log) or ""
            ended = re.search(r"^bpp-launch: exit status (\d+)$", text, re.M)
            if ended:
                status = int(ended.group(1))
                # 132 is a shell's SIGILL; an extracting runtime reports a child
                # killed by any signal as 127 (fact A10). The known startup crash
                # is SIGILL, and the host's coredumpctl names the signal.
                hint = (f" (132: SIGILL, see {SIGILL_ISSUE})" if status == 132 else
                        f" (127 from an extracting runtime: its child died of a signal; the known one is "
                        f"SIGILL, see {SIGILL_ISSUE})" if status == 127 else "")
                raise CheckFailed(f"the GUI {name} exited with {status} before install answered{hint}; see {log}")
            return next((line for line in text.splitlines() if line.startswith("[background] ")), None)

        deadline = time.monotonic() + 240
        line = None
        while time.monotonic() < deadline and line is None:
            line = answered()
            time.sleep(0.2)
        if line is None:
            raise CheckFailed(f"the GUI {name} gave no install answer within 240 s; see {log}")
        shells = [pid for pid in self.user_pids() if cmdline(pid)[-1:] == [str(script)]]
        electron = [pid for pid in smoke.descendants(set(shells))
                    if (executable(pid) or "").endswith("/agent-harbor-gui.bin")
                    and not any(arg.startswith("--type=") for arg in cmdline(pid))]
        gui = {"name": name, "log": str(log), "began": began, "shell_pids": shells, "electron_pids": electron,
               "electron_executable": executable(electron[0]) if electron else None,
               "install_answer": [entry for entry in (read(log) or "").splitlines() if entry.startswith("[background] ")]}
        self.observe(f"gui {name}", gui)
        return gui

    def quit_gui(self, gui: dict) -> int:
        """Close the GUI's windows through sway, as the user does; return the runtime's status."""
        windows = [node for node in smoke.sway_windows(self.sway_tree()) if node.get("pid") in gui["electron_pids"]]
        self.check(f"{gui['name']}: the GUI shows a window", bool(windows),
                   [{key: node.get(key) for key in ("id", "pid", "name", "app_id")} for node in windows])
        for node in windows:
            self.as_user(["swaymsg", f"[con_id={node['id']}] kill"])
        text = smoke.wait_for(f"the GUI {gui['name']} to quit", lambda: re.search(
            r"^bpp-launch: exit status (\d+)$", read(gui["log"]) or "", re.M), timeout=90)
        return int(text.group(1))

    def no_tier1_from_gui(self, gui: dict, label: str) -> None:
        """E2: every ah-background is the unit's, none descends from the GUI."""
        unit_cgroup = self.unit_show().get("ControlGroup")
        helpers = self.helper_processes()
        outside = {pid: cgroup(pid) for pid in helpers if cgroup(pid) != unit_cgroup}
        self.check(f"{label}: every ah-background runs in the unit's cgroup", not outside,
                   {"unit_cgroup": unit_cgroup, "helpers": helpers, "outside": outside})
        from_gui = smoke.descendants(set(gui["shell_pids"]))
        flagged = [pid for pid in from_gui if pid in helpers or "--background-process" in cmdline(pid)]
        self.check(f"{label}: the GUI started no Tier 1 of its own", not flagged,
                   {"gui_processes": sorted(from_gui), "flagged": flagged})

    def status_record(self) -> dict | None:
        text = read(self.home / STATUS_FILE)
        return json.loads(text) if text else None

    # -- the unit ------------------------------------------------------------

    def check_unit(self, label: str, image: Path, base: Path | None, target: str = "graphical-session.target") -> None:
        text = read(self.unit_path) or ""
        lines = text.splitlines()
        exec_start = next((line.removeprefix("ExecStart=") for line in lines if line.startswith("ExecStart=")), "")
        self.check(f"{label}: ExecStart= is the stable image path", shlex.split(exec_start) == [str(image), "--background-process"],
                   exec_start)
        self.check(f"{label}: no runtime directory in the unit", ".mount_" not in text and "appimage_extracted_" not in text, text)
        condition = f"ConditionFileIsExecutable={str(image).replace('%', '%%')}"
        self.check(f"{label}: ConditionFileIsExecutable= names the image", condition in lines, text)
        # Rule 4: bound to the graphical session; installed into it when the
        # session has it, else into default.target, with only that link.
        self.check(f"{label}: [Unit] carries After= and PartOf=graphical-session.target",
                   "After=graphical-session.target" in lines and "PartOf=graphical-session.target" in lines, text)
        self.check(f"{label}: WantedBy={target}", [line for line in lines if line.startswith("WantedBy=")]
                   == [f"WantedBy={target}"], text)
        other = "default.target" if target == "graphical-session.target" else "graphical-session.target"
        link = self.unit_path.parent / f"{target}.wants" / UNIT
        stale_link = self.unit_path.parent / f"{other}.wants" / UNIT
        self.check(f"{label}: enabled under {target} only",
                   link.is_symlink() and os.readlink(link) == str(self.unit_path) and not stale_link.is_symlink(),
                   {"link": str(link), "other_link_present": stale_link.is_symlink()})
        show = self.unit_show()
        self.check(f"{label}: systemd reads WantedBy= and PartOf= back",
                   show.get("WantedBy") == target and "graphical-session.target" in show.get("PartOf", ""),
                   {key: show.get(key) for key in ("WantedBy", "PartOf", "After")})
        environment = [line for line in lines if line.startswith("Environment=")]
        self.check(f"{label}: the unit's Environment= lines", environment == smoke.appimage_unit_environment_lines(base),
                   environment)
        # systemd's own reading of the file (E3: % doubled, $ kept, quoting).
        expected = {"APPIMAGELAUNCHER_DISABLE": "1", "APPIMAGE_SILENT_INSTALL": "1"}
        if base is not None:
            expected |= {"APPIMAGE_EXTRACT_AND_RUN": "1", "NO_CLEANUP": "1", "TMPDIR": str(base),
                         "AH_BACKGROUND_OUTER_TMPDIR": ""}
        held = self.unit_property("org.freedesktop.systemd1.Service", "Environment")
        self.check(f"{label}: systemd reads back exactly these variables",
                   dict(item.split("=", 1) for item in held) == expected, held)
        exec_held = self.unit_property("org.freedesktop.systemd1.Service", "ExecStart")
        self.check(f"{label}: systemd reads back ExecStart= unchanged",
                   [exec_held[0][0], exec_held[0][1]] == [str(image), [str(image), "--background-process"]], exec_held)

    def tier1(self, label: str, image: Path, base: Path | None, timeout: float = 180) -> dict:
        """The unit's Tier 1, its tray item and its process layout."""
        md5 = md5_of(image)

        def ready():
            show = self.unit_show()
            if show.get("ActiveState") != "active":
                return None
            helpers = self.helper_processes()
            owners = [pid for pid in self.tray_owner_pids() if pid in helpers]
            return (show, owners[0], helpers) if owners else None

        show, pid, helpers = smoke.wait_for(f"{label}: Tier 1's tray item", ready, timeout=timeout)
        main = int(show["MainPID"])
        group = show["ControlGroup"]
        procs = [int(line) for line in (read(f"/sys/fs/cgroup{group}/cgroup.procs") or "").split()]
        runtimes = [candidate for candidate in procs if executable(candidate) == str(image)]
        tier1_environment = environ(pid)
        observed = {"main_pid": main, "tier1_pid": pid, "cgroup": group, "cgroup_pids":
                    {candidate: cmdline(candidate) for candidate in procs}, "helper_maps": helpers[pid],
                    "runtime_pids": runtimes, "runtime_rss_kib": {r: rss_kib(r) for r in runtimes},
                    "tier1_environment": {key: tier1_environment.get(key) for key in (
                        "AH_BACKGROUND_APP_BIN", "AH_BACKGROUND_AH_BIN", "TMPDIR", "NO_CLEANUP",
                        "APPIMAGE_EXTRACT_AND_RUN", "APPIMAGE_SILENT_INSTALL", "APPIMAGELAUNCHER_DISABLE",
                        "AH_BACKGROUND_OUTER_TMPDIR", "AH_BACKGROUND_ALWAYS_ON_AUDIO")}}
        self.check(f"{label}: the tray item belongs to a process in the unit's cgroup", pid in procs, observed)
        self.check(f"{label}: exactly one image runtime in the unit's cgroup", len(runtimes) == 1, observed)
        self.check(f"{label}: always-on audio is off", tier1_environment.get("AH_BACKGROUND_ALWAYS_ON_AUDIO") == "0",
                   observed["tier1_environment"])
        helper = helpers[pid][0]
        app_directory = helper.removesuffix("/resources" + HELPER_SUFFIX)
        for name in ("APPIMAGELAUNCHER_DISABLE", "APPIMAGE_SILENT_INSTALL", "AH_BACKGROUND_OUTER_TMPDIR"):
            self.check(f"{label}: the dispatcher removed {name}", name not in tier1_environment, observed["tier1_environment"])
        self.check(f"{label}: AH_BACKGROUND_APP_BIN is the image", tier1_environment.get("AH_BACKGROUND_APP_BIN") == str(image),
                   observed["tier1_environment"])
        self.check(f"{label}: AH_BACKGROUND_AH_BIN is the image's own ah",
                   tier1_environment.get("AH_BACKGROUND_AH_BIN") == f"{app_directory}/resources/cli/ah",
                   observed["tier1_environment"])
        if base is None:
            self.check(f"{label}: Tier 1 is the unit's main process, from the runtime's mount",
                       main == pid and Path(app_directory).name.startswith(".mount_"), observed)
            self.check(f"{label}: the mount is the FUSE daemon's",
                       any(f" {app_directory.replace(' ', chr(92) + '040')} fuse." in line for line in self.fuse_mounts()),
                       self.fuse_mounts())
        else:
            extraction = base / f"appimage_extracted_{md5}"
            self.check(f"{label}: the runtime is the unit's main process and Tier 1 its child",
                       runtimes == [main] and int((read(f"/proc/{pid}/stat") or "").rsplit(")", 1)[1].split()[1]) == main,
                       observed)
            self.check(f"{label}: Tier 1 maps the helper from the private base", app_directory == str(extraction), observed)
            runtime_environment = environ(main)
            self.check(f"{label}: the runtime extracts under TMPDIR=<base>", runtime_environment.get("TMPDIR") == str(base),
                       runtime_environment.get("TMPDIR"))
            self.check(f"{label}: Tier 1 keeps NO_CLEANUP and APPIMAGE_EXTRACT_AND_RUN and has TMPDIR restored (unset)",
                       tier1_environment.get("NO_CLEANUP") == "1" and tier1_environment.get("APPIMAGE_EXTRACT_AND_RUN") == "1"
                       and "TMPDIR" not in tier1_environment, observed["tier1_environment"])
        others = {candidate: cgroup(candidate) for candidate in helpers if cgroup(candidate) != group}
        self.check(f"{label}: no ah-background outside the unit", not others, others)
        self.observe(f"tier1 {label}", observed)
        return observed

    def second_start(self, label: str, image: Path, tier1: dict) -> None:
        """B5: a start while Tier 1 runs exits 0, saying so, and changes nothing."""
        unit_environment = dict(item.split("=", 1) for item in
                                self.unit_property("org.freedesktop.systemd1.Service", "Environment"))
        result = self.as_user([str(image), "--background-process"], extra=unit_environment, check=False, timeout=300)
        (self.out / f"{label}-second-start.log").write_text(result.stdout + result.stderr)
        self.check(f"{label}: a second start exits 0 with 'already running'",
                   result.returncode == 0 and "already running" in result.stdout + result.stderr,
                   {"exit": result.returncode, "tail": (result.stdout + result.stderr)[-600:]})
        show = self.unit_show()
        self.check(f"{label}: Tier 1 is unchanged after the second start",
                   int(show["MainPID"]) == tier1["main_pid"] and tier1["tier1_pid"] in self.helper_processes()
                   and self.tray_owner_pids() == [tier1["tier1_pid"]], show.get("MainPID"))

    def check_skipped(self, label: str, image: Path, since: float) -> None:
        """Rule 4: a missing or non-executable image is skipped, not retried."""
        time.sleep(8)  # longer than RestartSec=5s: a retry would show
        show = self.unit_show()
        journal = self.journal(since)
        self.check(f"{label}: the unit is skipped by its condition",
                   show.get("ActiveState") == "inactive" and show.get("ConditionResult") == "no"
                   and show.get("NRestarts") == "0" and "unmet condition check (ConditionFileIsExecutable=" in journal,
                   {key: show.get(key) for key in ("ActiveState", "ConditionResult", "NRestarts", "Result")})
        self.check(f"{label}: no 203/EXEC", "203/EXEC" not in journal, None)
        self.check(f"{label}: no ah-background runs", not self.helper_processes(), self.helper_processes())

    # -- the scenario --------------------------------------------------------

    def prepare(self, expected_sha256: str) -> None:
        with self.image.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        self.check("the image in the container is the one given", digest == expected_sha256, digest)
        self.check("the container has no sound device", not Path("/dev/snd").exists(), None)
        self.work.mkdir(exist_ok=True)
        config = self.home / ".config"
        for directory, name, text in (
            ("sway", "config", SWAY_SETTINGS + "exec waybar\n"),
            ("sway", "config-systemd", SWAY_SETTINGS),
            *(("systemd/user", unit, text) for unit, text in SESSION_UNITS.items()),
            ("waybar", "config", json.dumps({"layer": "top", "height": 28, "modules-right": ["tray"],
                                             "tray": {"icon-size": 20}}) + "\n"),
            ("environment.d", "50-bpp-no-audio.conf", "AH_BACKGROUND_ALWAYS_ON_AUDIO=0\n"),
            ("Agent Harbor", "eulaAccepted", ""),
        ):
            (config / directory).mkdir(parents=True, exist_ok=True)
            (config / directory / name).write_text(text)
        for name, text in SESSION_SCRIPTS.items():
            script = Path("/usr/local/bin") / name
            script.write_text(text)
            script.chmod(0o755)
        # The image as given, kept to restore it after the migration step.
        self.staged = self.image.parent / ".bpp-current.AppImage"
        shutil.copy2(self.image, self.staged)
        run(["chown", "-R", f"{self.user}:{self.user}", str(config), str(self.work), str(self.staged)])
        self.observe("software", run(["sh", "-c", "systemctl --version | head -1; sway --version; waybar --version; "
                                      "dpkg-query -W fuse3 zenity; uname -r"], check=False).stdout)
        self.check("the container has no libfuse 2 (the static runtime needs none)", not self.libfuse2(),
                   self.libfuse2())
        fusermount = Path("/usr/bin/fusermount3").stat()
        self.check("the container has a setuid-root fusermount3", fusermount.st_uid == 0
                   and bool(fusermount.st_mode & 0o4000), oct(fusermount.st_mode))

    @staticmethod
    def libfuse2() -> list[str]:
        return [line for line in run(["ldconfig", "-p"]).stdout.splitlines() if "libfuse.so.2" in line]

    @staticmethod
    def apt(*args: str) -> str:
        """apt-get in the container (as root), with the host side's options."""
        result = run(["apt-get", "-o", "Acquire::ForceIPv4=true", "-q", "-y", *args], timeout=900,
                     env={**os.environ, "DEBIAN_FRONTEND": "noninteractive"})
        return result.stdout[-4000:]

    def replace_image(self, source: Path) -> None:
        """Put `source` at the image's path as an update does: a new file renamed over it."""
        temporary = self.image.with_name(".bpp-replacing.AppImage")
        shutil.copy2(source, temporary)
        os.chown(temporary, 1000, 1000)
        temporary.chmod(0o755)
        os.replace(temporary, self.image)

    def migration(self) -> None:
        """The unit the previous build wrote is rewritten for the session (rule 4)."""
        if self.previous is None:
            self.observe("migration", "skipped: no --previous-image")
            return
        # The previous build is electron-builder 25.1.8's, whose AppImageKit
        # runtime loads libfuse.so.2 (spec A10), as it did on every host it
        # ran on. libfuse 2 is installed for this step only and removed before
        # the build under test starts, which must run without it (design D).
        (self.out / "apt-libfuse2-install.log").write_text(self.apt("install", "--no-install-recommends",
                                                                   LIBFUSE2_PACKAGE))
        try:
            self.replace_image(self.previous)
            gui = self.launch_gui("previous-build", self.image, GUI_ARGS)
            old = read(self.unit_path) or ""
            self.check("migration: the previous build registered into default.target without PartOf=",
                       "WantedBy=default.target" in old.splitlines() and "PartOf=" not in old
                       and (self.unit_path.parent / "default.target.wants" / UNIT).is_symlink(), old)
            (self.out / "previous-build.service").write_text(old)
            self.quit_gui(gui)
            # The previous build's Tier 1 ends, as at a logout, so what follows
            # checks the build under test, not a process of a replaced file.
            self.systemctl("stop", UNIT)
            # What else the previous build started from its mounts (the ah
            # daemon its GUI spawned) ends too, so no process or mount of the
            # previous build is left when the build under test starts. Every
            # AppImage mount is the previous build's at this point.
            previous_mounts = [state["mount"] for state in self.mount_states()
                               if state["mount"].startswith("/tmp/.mount_")]
            prefixes = tuple(mount + "/" for mount in previous_mounts)
            leftovers = [pid for pid in self.user_pids() if (executable(pid) or "").startswith(prefixes)]
            self.observe("migration: processes of the previous build ended after its unit's stop",
                         {pid: cmdline(pid) for pid in leftovers})
            for pid in leftovers:
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            smoke.wait_for("the previous build's processes to exit",
                           lambda: not any(Path(f"/proc/{pid}").exists() for pid in leftovers), timeout=60)
            # Those stops run the previous build's runtime, which still has the
            # teardown race our runtime fixes (spec A19), so they may leave a
            # dead mount. It is recorded and removed here, not counted against
            # the build under test; every later step's dead mounts are.
            smoke.wait_for("the previous build's mounts to be unmounted or dead",
                           lambda: all(state["mount"] not in previous_mounts or "not connected" in state["stat"]
                                       for state in self.mount_states()) or None, timeout=60)
            left = [mount for mount in self.dead_mounts() if mount in previous_mounts]
            self.observe("migration: dead FUSE mounts the previous build's runtime left (not counted)", left)
            for mount in left:
                run(["fusermount3", "-u", "-z", mount], check=False)
        finally:
            (self.out / "apt-libfuse2-purge.log").write_text(self.apt("purge", "--auto-remove", LIBFUSE2_PACKAGE))
            self.replace_image(self.staged)
        self.check("migration: libfuse 2 is removed again before the build under test starts",
                   not self.libfuse2(), self.libfuse2())

    def fuse_mode(self) -> None:
        image = self.image
        began = self.login()
        self.migration()
        gui = self.launch_gui("fuse", image, GUI_ARGS)
        self.check("fuse: the GUI runs from the runtime's mount",
                   Path(gui["electron_executable"] or "").parent.name.startswith(".mount_"), gui["electron_executable"])
        self.check("fuse: install reports running: yes", "[background] running: yes" in gui["install_answer"],
                   gui["install_answer"])
        self.check_unit("fuse", image, None)
        tier1 = self.tier1("fuse", image, None)
        self.no_tier1_from_gui(gui, "fuse")
        healthy = smoke.wait_for("fuse: the GUI's reading of the unit", lambda: (lambda record: record if record and
                                 record.get("problem") is None and record.get("lastHealthyAt") and
                                 datetime.datetime.fromisoformat(record["lastHealthyAt"]).timestamp() >= gui["began"]
                                 else None)(self.status_record()), timeout=60)
        self.check("fuse: the GUI records the running unit healthy", True, healthy)
        self.snapshot("01-fuse-gui-running", began)
        status = self.quit_gui(gui)
        self.check("fuse: Tier 1 outlives the GUI", self.unit_show().get("MainPID") == str(tier1["main_pid"])
                   and self.tray_owner_pids() == [tier1["tier1_pid"]], {"gui_exit": status})
        self.second_start("fuse", image, tier1)
        self.snapshot("02-fuse-after-gui-quit", began)

        # A15. The control: AppRun's own check, which the unit's variable skips.
        eula = self.home / EULA_FILE
        eula.unlink()
        control_log = (self.out / "licence-control.log").open("w")
        control = self.as_user([str(image), "--background-process"], extra={"APPIMAGELAUNCHER_DISABLE": "1"},
                               popen=True, stdout=control_log)
        zenity = smoke.wait_for("licence control: zenity's licence dialog", lambda: [
            pid for pid in smoke.descendants({control.pid}) if cmdline(pid)[:1] == ["zenity"]], timeout=60)
        # The process exists before its window maps.
        dialog = smoke.wait_for("licence control: the dialog's window", lambda: [
            node for node in smoke.sway_windows(self.sway_tree()) if node.get("pid") in zenity], timeout=60)
        reached = [pid for pid in smoke.descendants({control.pid}) if pid in self.helper_processes()]
        try:
            # Closing the window is declining the licence.
            for node in dialog:
                self.as_user(["swaymsg", f"[con_id={node['id']}] kill"])
            control.wait(timeout=60)
        finally:
            if control.poll() is None:
                os.killpg(control.pid, signal.SIGKILL)
                control.wait()
            control_log.close()
        self.check("licence control: without APPIMAGE_SILENT_INSTALL AppRun shows the licence and, declined, exits 1",
                   bool(dialog) and not reached and control.returncode == 1,
                   {"dialog": [{key: node.get(key) for key in ("name", "app_id", "pid")} for node in dialog],
                    "exit": control.returncode, "helpers_reached": reached})
        mark = time.time()
        self.systemctl("restart", UNIT)
        restarted = self.tier1("licence: unit restart without eulaAccepted", image, None)
        dialogs = [pid for pid in self.user_pids() if cmdline(pid)[:1] == ["zenity"]]
        self.check("licence: the unit's start shows no dialog and leaves the licence unaccepted",
                   not dialogs and not eula.exists(), {"zenity": dialogs, "tier1": restarted["tier1_pid"]})
        self.snapshot("03-licence", mark)

        # Logout and login: the unit starts Tier 1 again, still without a dialog.
        left = self.logout()
        self.check_clean_logout("logout (fuse)", left)
        self.observe("mounts after logout (fuse)", self.mount_states())
        began = self.login()
        tier1 = self.tier1("relogin", image, None)
        self.check_first_start("relogin", began)
        tray_seconds = time.time() - began
        show = self.unit_show()
        self.evidence["measurements"]["fuse_login_to_tray_seconds"] = round(tray_seconds, 2)
        self.evidence["measurements"]["fuse_login_unit_restarts"] = int(show.get("NRestarts", "0"))
        self.evidence["measurements"]["fuse_daemon_rss_kib"] = tier1["runtime_rss_kib"]
        self.evidence["measurements"]["image_bytes"] = self.image.stat().st_size
        self.check("relogin: no licence dialog at login", not [pid for pid in self.user_pids()
                                                                if cmdline(pid)[:1] == ["zenity"]], None)
        self.snapshot("04-fuse-relogin", began)
        eula.touch()
        os.chown(eula, 1000, 1000)

        # `systemctl --user stop` leaves no mount.
        mount = tier1["helper_maps"][0].removesuffix("/resources" + HELPER_SUFFIX)
        mark = time.time()
        self.systemctl("stop", UNIT)
        escaped = mount.replace(" ", "\\040")
        try:
            smoke.wait_for("stop: the mount to go",
                           lambda: not any(f" {escaped} " in line for line in self.fuse_mounts()), timeout=20)
        except RuntimeError:
            # Still mounted. A mount nothing serves is the open runtime race
            # (fact A19): a failure, named as that known defect.
            dead = mount in self.dead_mounts()
            self.check("stop: no mount left" + (" (the stop left the mount dead)" if dead else ""), False,
                       {"mount": mount, "dead": dead, "states": self.mount_states()})
        try:
            os.lstat(mount)
            left = True
        except FileNotFoundError:
            left = False
        except OSError:
            left = True
        self.check("stop: no mount and no mount directory left", not left, mount)
        self.snapshot("05-fuse-stopped", mark)

    def failed_start(self) -> None:
        """E2 detection against a unit whose Tier 1 really fails."""
        image = self.image
        display = self.session_env["WAYLAND_DISPLAY"]
        mark = time.time()
        self.systemctl("set-environment", "WAYLAND_DISPLAY=bpp-no-such-compositor")
        self.systemctl("reset-failed", UNIT, check=False)
        try:
            gui = self.launch_gui("failing-unit", image, GUI_ARGS)
            self.check("failing unit: install reports running: yes", "[background] running: yes" in gui["install_answer"],
                       gui["install_answer"])
            record = smoke.wait_for("failing unit: the GUI's record", lambda: (lambda value: value if value and (
                value.get("problem") or {}).get("detectedAt") and datetime.datetime.fromisoformat(
                value["problem"]["detectedAt"]).timestamp() >= gui["began"] else None)(self.status_record()), timeout=60)
            problem = record["problem"]
            self.check("failing unit: the GUI records failed-to-start, exit code 1, against the image",
                       problem.get("state") == "failed-to-start" and problem.get("exitCode") == 1
                       and problem.get("signal") is None and problem.get("expectedPath") == str(image), record)
            self.no_tier1_from_gui(gui, "failing unit")
            self.snapshot("06-failing-unit", mark)
            self.quit_gui(gui)
        finally:
            self.systemctl("set-environment", f"WAYLAND_DISPLAY={display}")
            self.systemctl("reset-failed", UNIT, check=False)
        self.systemctl("start", UNIT)
        self.tier1("failing unit: restored", image, None)

    def moved_image(self) -> Path:
        image = self.image
        mark = time.time()
        image.chmod(0o644)
        self.logout()
        began = self.login()
        self.check_skipped("no execute bit", image, began)
        image.chmod(0o755)
        moved = image.parent / "moved" / image.name
        moved.parent.mkdir()
        os.chown(moved.parent, 1000, 1000)
        image.rename(moved)
        self.logout()
        began = self.login()
        self.check_skipped("moved image", image, began)
        gui = self.launch_gui("moved", moved, GUI_ARGS)
        self.check("moved image: install reports running: yes", "[background] running: yes" in gui["install_answer"],
                   gui["install_answer"])
        self.check_unit("moved image: the next launch rewrites the unit", moved, None)
        self.tier1("moved image", moved, None)
        self.no_tier1_from_gui(gui, "moved image")
        self.snapshot("07-moved-image", mark)
        self.quit_gui(gui)
        return moved

    def extract_mode(self, image: Path) -> None:
        cache = self.home / ".cache" / "bpp-100%-$cache"
        base = cache / "agent-harbor" / "appimage-extract"
        self.bases = [base]
        md5 = md5_of(image)
        registered = base / f"appimage_extracted_{md5}"
        mark = time.time()
        self.systemctl("stop", UNIT)
        run(["mount", "--bind", "/dev/null", "/dev/fuse"])
        try:
            probe = self.as_user([str(image), "--background-process", "--help"],
                                 extra={"APPIMAGE_SILENT_INSTALL": "1"}, check=False)
            self.check("no FUSE: the runtime cannot mount the image",
                       probe.returncode != 0 or "Cannot mount AppImage" in probe.stdout + probe.stderr,
                       {"exit": probe.returncode, "output": (probe.stdout + probe.stderr)[-400:]})
            self.check("no FUSE: the dispatcher is not reached", "Usage:" not in probe.stdout + probe.stderr, None)

            # Two other images (copies with bytes appended; module docstring),
            # each extracted by the real runtime into the base.
            self.as_user(["mkdir", "-p", "-m", "0700", str(cache)])
            self.as_user(["mkdir", "-p", str(base)])
            others = {}
            for suffix in ("unused", "in-use"):
                other = image.parent / "other" / f"Agent Harbor-other-{suffix}.AppImage"
                self.as_user(["mkdir", "-p", str(other.parent)])
                self.as_user(["cp", str(image), str(other)])
                with other.open("ab") as stream:
                    stream.write(f"\nbpp other image {suffix}\n".encode())
                extracted = self.as_user([str(other), "--background-process", "--help"], check=False, extra={
                    "APPIMAGE_EXTRACT_AND_RUN": "1", "NO_CLEANUP": "1", "TMPDIR": str(base),
                    "APPIMAGE_SILENT_INSTALL": "1"})
                directory = base / f"appimage_extracted_{md5_of(other)}"
                self.check(f"other image ({suffix}): the runtime extracted and ran it",
                           "Usage:" in extracted.stdout + extracted.stderr
                           and (directory / "resources/cli/ah-background").is_file(),
                           {"exit": extracted.returncode, "directory": str(directory)})
                others[suffix] = directory
            # The runtime made the base 0755 (A16); install must make it 0700.
            self.observe("extract: base mode before install", oct(base.stat().st_mode & 0o777))
            holder = self.as_user(["sh", "-c", 'cd "$1" && exec sleep 3600', "-", str(others["in-use"])],
                                  popen=True, stdout=subprocess.DEVNULL)
            self.snapshot("08-extract-before-gui", mark)

            # The argument form: no APPIMAGE_EXTRACT_AND_RUN reaches the GUI (A10).
            gui = self.launch_gui("extract-argument", image, ["--appimage-extract-and-run", *GUI_ARGS],
                                  extra={"XDG_CACHE_HOME": str(cache)})
            gui_extraction = Path("/tmp") / f"appimage_extracted_{md5}"
            self.check("extract (argument): the GUI runs from the runtime's extraction under /tmp",
                       Path(gui["electron_executable"] or "").parent == gui_extraction, gui["electron_executable"])
            self.check("extract (argument): install reports running: yes",
                       "[background] running: yes" in gui["install_answer"], gui["install_answer"])
            self.check_unit("extract (argument)", image, base)
            self.check("extract: the private base is 0700", (base.stat().st_mode & 0o777) == 0o700, oct(base.stat().st_mode))
            tier1 = self.tier1("extract (argument)", image, base, timeout=300)
            self.no_tier1_from_gui(gui, "extract (argument)")
            log = read(gui["log"]) or ""
            self.check("extract: install pruned the other image's unused extraction",
                       not others["unused"].exists() and f"removed the unused extraction {others['unused']}" in log,
                       str(others["unused"]))
            self.check("extract: install kept the extraction a process uses, and the registered one",
                       others["in-use"].is_dir() and registered.is_dir(), None)
            self.snapshot("09-extract-argument-gui", mark)
            status = self.quit_gui(gui)
            self.check("extract (argument): quitting removes the GUI's own extraction only",
                       not gui_extraction.exists() and (registered / "resources" / HELPER_SUFFIX.lstrip("/")).is_file()
                       and self.unit_show().get("MainPID") == str(tier1["main_pid"]),
                       {"gui_exit": status, "gui_extraction_exists": gui_extraction.exists()})

            # The variable form, after the holder of the other extraction exits.
            holder.terminate()
            holder.wait(timeout=30)
            mark = time.time()
            gui = self.launch_gui("extract-variable", image, GUI_ARGS,
                                  extra={"APPIMAGE_EXTRACT_AND_RUN": "1", "XDG_CACHE_HOME": str(cache)})
            self.check("extract (variable): the GUI runs from the runtime's extraction under /tmp",
                       Path(gui["electron_executable"] or "").parent == gui_extraction, gui["electron_executable"])
            self.check("extract (variable): install reports running: yes",
                       "[background] running: yes" in gui["install_answer"], gui["install_answer"])
            self.check_unit("extract (variable)", image, base)
            self.no_tier1_from_gui(gui, "extract (variable)")
            self.check("extract (variable): Tier 1 is the same", self.unit_show().get("MainPID") == str(tier1["main_pid"]), None)
            self.check("extract: once unused, the other extraction is pruned too", not others["in-use"].exists(),
                       str(others["in-use"]))
            self.snapshot("10-extract-variable-gui", mark)
            status = self.quit_gui(gui)
            self.check("extract (variable): quitting removes the GUI's own extraction only",
                       not gui_extraction.exists() and registered.is_dir(), {"gui_exit": status})
            self.second_start("extract", image, tier1)
            self.check("extract: the second start keeps the extraction",
                       (registered / "resources" / HELPER_SUFFIX.lstrip("/")).is_file(), None)

            left = self.logout()
            self.check_clean_logout("logout (extract)", left)
            self.check("extract: the extraction survives logout", (registered / "resources/cli/ah-background").is_file(), None)
            self.observe("mounts after logout (extract)", self.mount_states())
            began = self.login()
            tier1 = self.tier1("extract relogin", image, base, timeout=300)
            self.check_first_start("extract relogin", began)
            self.evidence["measurements"]["extract_login_to_tray_seconds"] = round(time.time() - began, 2)
            self.evidence["measurements"]["extract_login_unit_restarts"] = int(self.unit_show().get("NRestarts", "0"))
            self.snapshot("11-extract-relogin", began)
            mark = time.time()
            self.systemctl("stop", UNIT)
            smoke.wait_for("stop: the unit's processes to exit", lambda: not self.helper_processes(), timeout=30)
            self.check("extract: the extraction stays after systemctl --user stop",
                       (registered / "resources/cli/ah-background").is_file(), None)
            self.snapshot("12-extract-stopped", mark)
        finally:
            run(["umount", "/dev/fuse"], check=False)

    def fallback_session(self, image: Path) -> None:
        """Rule 4's fallback: a session that never starts graphical-session.target.

        Ubuntu 24.04's own sway session (its 50-systemd-user.conf only imports
        the display) keeps the unit in default.target, where it still starts at
        login; the first start may fail before the compositor exports its
        display and is restarted (fact A18). Logging back into the
        systemd-managed session and starting the app moves it back."""
        self.logout()
        began = self.login("stock")
        gui = self.launch_gui("stock-session", image, GUI_ARGS)
        self.check("stock session: install reports running: yes", "[background] running: yes" in gui["install_answer"],
                   gui["install_answer"])
        self.check_unit("stock session: the unit falls back to default.target", image, None, target="default.target")
        self.no_tier1_from_gui(gui, "stock session")
        self.snapshot("13-stock-session-gui", began)
        self.quit_gui(gui)
        self.logout()
        began = self.login("stock")
        self.tier1("stock session relogin", image, None)
        self.evidence["measurements"]["stock_login_to_tray_seconds"] = round(time.time() - began, 2)
        self.evidence["measurements"]["stock_login_unit_restarts"] = int(self.unit_show().get("NRestarts", "0"))
        self.snapshot("14-stock-session-relogin", began)
        self.logout()
        self.observe("mounts after logout (stock)", self.mount_states())
        began = self.login()
        gui = self.launch_gui("back-to-systemd-session", image, GUI_ARGS)
        self.check_unit("back in the systemd-managed session: the unit is bound to the session again", image, None)
        self.quit_gui(gui)

    def closing_cycles(self, image: Path) -> None:
        """The closing cycles (module docstring, step 5): logouts with
        `loginctl terminate-user`, stops of a healthy unit and
        `systemctl --user kill --kill-whom=all --signal=SIGTERM` rounds, each
        followed by the dead-mount check."""
        if getattr(self, "session_env", None):
            self.logout()
        for cycle in range(1, CLOSING_CYCLES["logouts"] + 1):
            began = self.login()
            self.tier1(f"closing logout {cycle}", image, None)
            self.check_first_start(f"closing logout {cycle}", began)
            self.logout(terminate=True)
        began = self.login()
        for cycle in range(1, CLOSING_CYCLES["stops"] + 1):
            self.tier1(f"closing stop {cycle}", image, None)
            self.systemctl("stop", UNIT)
            self.check_no_dead_mount(f"closing stop {cycle}")
            self.systemctl("start", UNIT)
        restarts = []
        for cycle in range(1, CLOSING_CYCLES["kills"] + 1):
            before = self.tier1(f"closing kill {cycle}", image, None)
            self.systemctl("kill", "--kill-whom=all", "--signal=SIGTERM", UNIT)
            gone = set(before["runtime_pids"]) | {before["tier1_pid"]}
            smoke.wait_for(f"closing kill {cycle}: Tier 1 and the FUSE daemon to exit",
                           lambda: not any(Path(f"/proc/{pid}").exists() for pid in gone), timeout=60)

            def settled():
                show = self.unit_show()
                state = show.get("ActiveState")
                if state == "active" and show.get("MainPID") not in ("0", str(before["main_pid"])):
                    return "restarted by systemd"
                if state in ("inactive", "failed"):
                    return state
                return None

            outcome = smoke.wait_for(f"closing kill {cycle}: the unit to settle", settled, timeout=60)
            restarts.append(outcome)
            self.check_no_dead_mount(f"closing kill {cycle}")
            if outcome != "restarted by systemd":
                # Restart=on-failure does not restart after SIGTERM, a clean
                # signal for systemd.service(5); start it for the next round.
                self.systemctl("reset-failed", UNIT, check=False)
                self.systemctl("start", UNIT)
        self.observe("closing kill rounds: how the unit came back", restarts)
        self.logout()
        self.evidence["measurements"]["closing_cycles"] = dict(CLOSING_CYCLES)
        self.snapshot("15-closing-cycles", self.started)

    def run_negative_control(self, expected_sha256: str) -> None:
        """Register the unit, then the closing cycles. The negative control
        counts dead mounts, and at least one must appear; otherwise
        (`--cycles-only`) every cycle's check requires none."""
        try:
            self.prepare(expected_sha256)
            self.login()
            gui = self.launch_gui("control", self.image, GUI_ARGS)
            self.tier1("control", self.image, None)
            self.quit_gui(gui)
            self.check_no_dead_mount("control: GUI quit")
            self.closing_cycles(self.image)
            dead = self.evidence["dead_mounts"]
            self.evidence["measurements"]["negative_control_dead_mounts"] = len(dead)
            if self.negative_control:
                self.check("negative control: the unpatched runtime leaves at least one dead mount", bool(dead), dead)
            else:
                self.check("cycles only: no step left a dead FUSE mount", not dead and not self.dead_mounts(), dead)
            self.evidence["status"] = "passing"
        except BaseException as error:  # noqa: BLE001 - recorded, then re-raised
            self.evidence["status"] = "failed"
            self.evidence["error"] = f"{type(error).__name__}: {error}"
            raise
        finally:
            try:
                self.snapshot("99-final", self.started)
                if self.user_pids():
                    try:
                        self.logout(terminate=True)
                    except Exception as error:  # noqa: BLE001 - must not mask the run's own error
                        self.evidence["final_logout_error"] = str(error)
                self.evidence["user_processes_left"] = self.user_pids()
            finally:
                self.save()

    def mount_states(self) -> list[dict]:
        states = []
        for line in self.fuse_mounts():
            point = line.split()[1].replace("\\040", " ")
            probe = self.as_user(["stat", "-c", "%F", point], check=False)
            states.append({"mount": point, "stat": (probe.stdout + probe.stderr).strip()})
        return states

    def run(self, expected_sha256: str) -> None:
        try:
            self.prepare(expected_sha256)
            self.fuse_mode()
            self.failed_start()
            moved = self.moved_image()
            self.extract_mode(moved)
            self.fallback_session(moved)
            self.closing_cycles(moved)
            journal = self.journal(self.started)
            (self.out / "journal-user-1000.txt").write_text(journal)
            self.check("no 203/EXEC in the whole run", "203/EXEC" not in journal, None)
            self.check("no step of the run left a dead FUSE mount", not self.evidence["dead_mounts"]
                       and not self.dead_mounts(), self.evidence["dead_mounts"])
            self.evidence["status"] = "passing"
        except BaseException as error:  # noqa: BLE001 - recorded, then re-raised
            self.evidence["status"] = "failed"
            self.evidence["error"] = f"{type(error).__name__}: {error}"
            raise
        finally:
            try:
                self.snapshot("99-final", self.started)
                for log in self.work.glob("*.log"):
                    (self.out / "logs").mkdir(exist_ok=True)
                    (self.out / "logs" / log.name).write_bytes(log.read_bytes())
                for name in ("daemon.log",):
                    source = self.home / ".local/share/agent-harbor" / name
                    if source.is_file():
                        (self.out / "logs" / name).write_bytes(source.read_bytes())
                if self.user_pids():
                    try:
                        self.logout()
                    except Exception as error:  # noqa: BLE001 - must not mask the run's own error
                        self.evidence["final_logout_error"] = str(error)
                self.evidence["user_processes_left"] = self.user_pids()
            finally:
                self.save()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("image", type=Path, nargs="?", help="the x64 AppImage to test")
    parser.add_argument("--output", type=Path, help="evidence directory (default: .result/test-logs/...)")
    parser.add_argument("--previous-image", type=Path,
                        help="an image of the previous build, to test the migration of the unit it registers")
    parser.add_argument("--dns-fallback", default="1.1.1.1",
                        help="DNS server for the container when the bridge's does not answer")
    parser.add_argument("--toolset", type=Path, default=TOOLSET_LINK,
                        help="our AppImage toolset, whose runtime-x64 the image must start with")
    parser.add_argument("--negative-control-runtime", type=Path,
                        help="run the negative control: the image behind this (unpatched) runtime")
    parser.add_argument("--cycles-only", action="store_true",
                        help="run only the registration and the closing cycles (no dead mount allowed)")
    parser.add_argument("--inside-negative-control", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--inside-cycles-only", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--inside", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--image", dest="inside_image", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--expected-sha256", help=argparse.SUPPRESS)
    parser.add_argument("--evidence", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.inside:
        inside = Inside(args.inside_image, args.evidence, args.previous_image, args.inside_negative_control)
        if args.inside_negative_control or args.inside_cycles_only:
            inside.run_negative_control(args.expected_sha256)
        else:
            inside.run(args.expected_sha256)
        return 0
    if not args.image:
        parser.error("give the AppImage to test")
    image = args.image.resolve(strict=True)
    if args.output:
        output = args.output.resolve()
        output.mkdir(parents=True, exist_ok=True)
    else:
        log_root = ROOT / ".result/test-logs"
        log_root.mkdir(parents=True, exist_ok=True)
        output = Path(tempfile.mkdtemp(prefix="appimage-runtime-incus-", dir=log_root))
    previous = args.previous_image.resolve(strict=True) if args.previous_image else None
    control = args.negative_control_runtime.resolve(strict=True) if args.negative_control_runtime else None
    status = run_host(image, output, args.dns_fallback, previous, args.toolset, control, args.cycles_only)
    label = "negative control" if control else "test"
    print(f"AppImage real-runtime {label} in Incus {'passed' if status == 0 else 'FAILED'}; evidence: {output}")
    try:
        evidence = json.loads((output / Path(CONTAINER_EVIDENCE).name / "evidence.json").read_text())
    except (OSError, ValueError):
        evidence = {}
    print(f"  dead FUSE mounts: {len(evidence.get('dead_mounts', []))}")
    if status:
        for path in sorted(output.rglob("*")):
            if path.is_file() and path.suffix in (".log", ".json"):
                print(f"  {path} ({path.stat().st_size} bytes)")
    return status


if __name__ == "__main__":
    sys.exit(main())
