#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Launch the actual AppImage on a private desktop and observe its real tray.

Sway's headless/pixman backend and Waybar's tray module supply a real compositor
and StatusNotifier host. dbus-run-session supplies a separate session bus; all
XDG directories are temporary and HOME is preserved. The app sees a private
/dev without audio or GPU devices (only the ZFS control device is passed
through, see run_desktop), disconnected audio-server addresses, and always-on
voice explicitly disabled. No microphone, speaker, operator desktop, or tmux
server is used. No application, watcher, host, or registration is mocked.

Ownership: a test process is one carrying this run's BPP_SMOKE_RUN_ID or a
descendant of a process the test started. The marker alone is not enough:
Chromium rewrites its process title over the original environment block, so
/proc/<pid>/environ of the Electron main process no longer shows the marker.

The GUI check requires the AppImage's own executable to show an Agent Harbor
window, to report "[main] WebUI ready at:" (startAhWebui resolved, so the
bundled `ah webui` served the UI) and never to show its "Agent Harbor - Error"
page. A window alone is not evidence: the GUI shows that error page when the
bundled CLI fails, which is how the musl socket-pin defect (BPP-M2e) surfaced.
The GUI's login registration (`ah-background install --binary ...`) must land
in the private XDG_CONFIG_HOME, point at the packaged launcher, and leave the
real user's systemd directory untouched.

After the GUI quits, two login starts are run for real (specs/Agent-Harbor-GUI.md
§ "Background Process Login Start From an AppImage", Tests). Under appimage-run
the registration stays the extracted launcher (rule 2), so its ExecStart= must
start a new Active tray item. Then `appimage-run <image> --background-process`,
the start an AppImage registers on a host with FUSE, must start one from the
image's own helper, through AppRun and the dispatcher, with no Electron process
and no GUI window for 10 s. home-pc cannot run the image's own type-2 runtime,
so the runtime's mount itself is not exercised here.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import uuid


ROOT = Path(__file__).resolve().parents[1]
WATCHER = "org.kde.StatusNotifierWatcher"


def marked_processes(marker: str) -> dict[int, dict[str, str]]:
    result = {}
    needle = f"BPP_SMOKE_RUN_ID={marker}".encode()
    for entry in Path("/proc").glob("[0-9]*"):
        try:
            values = (entry / "environ").read_bytes().split(b"\0")
            if needle in values:
                # Only these nonsecret, test-owned variables leave /proc.
                selected = {}
                for item in values:
                    key, separator, value = item.partition(b"=")
                    name = key.decode(errors="replace")
                    if separator and name in (
                        "AH_BACKGROUND_APP_BIN", "AH_BACKGROUND_AH_BIN",
                        "AH_BACKGROUND_ALWAYS_ON_AUDIO",
                    ):
                        selected[name] = value.decode(errors="replace")
                result[int(entry.name)] = selected
        except (OSError, UnicodeError):
            continue
    return result


def ancestors() -> set[int]:
    found = {os.getpid()}
    pid = os.getppid()
    while pid > 1:
        found.add(pid)
        try:
            status = Path(f"/proc/{pid}/status").read_text().splitlines()
            pid = int(next(line.split()[1] for line in status if line.startswith("PPid:")))
        except (OSError, StopIteration):
            break
    return found


def parent_pids() -> dict[int, int]:
    parents = {}
    for entry in Path("/proc").glob("[0-9]*"):
        try:
            # The command name in field 2 may contain spaces and parentheses.
            fields = (entry / "stat").read_text().rsplit(")", 1)[1].split()
            parents[int(entry.name)] = int(fields[1])
        except (OSError, IndexError, ValueError):
            continue
    return parents


def descendants(roots: set[int]) -> set[int]:
    parents = parent_pids()
    found = set(roots) & parents.keys()
    changed = True
    while changed:
        changed = False
        for pid, parent in parents.items():
            if parent in found and pid not in found:
                found.add(pid)
                changed = True
    return found


REAL_UNIT = Path.home() / ".config/systemd/user/agent-harbor-background.service"
UNIT_NAME = "agent-harbor-background.service"
ERROR_TITLE_SUFFIX = " - Error"
WEBUI_READY = "[main] WebUI ready at:"
WEBUI_FAILURES = ("[main] Failed to start ah webui", "Failed to load WebUI")


def unit_fingerprint(path: Path):
    try:
        return path.read_bytes()
    except FileNotFoundError:
        return None


def wait_for(description: str, predicate, timeout: float = 60):
    deadline = time.monotonic() + timeout
    last_error = None
    while time.monotonic() < deadline:
        try:
            value = predicate()
            if value:
                return value
        except Exception as error:
            last_error = str(error)
        time.sleep(0.2)
    raise RuntimeError(f"timed out waiting for {description}: {last_error}")


def run_desktop(image: Path | None, scratch: Path, logs: Path, helper_package: Path | None = None) -> None:
    import gi
    gi.require_version("Gio", "2.0")
    from gi.repository import Gio, GLib

    environment = os.environ.copy()
    marker = environment["BPP_SMOKE_RUN_ID"]
    if environment.get("TMUX") or environment.get("TMUX_PANE"):
        raise RuntimeError("the isolated desktop must not inherit an operator tmux attachment")
    if environment.get("TMUX_TEST_SOCKET") != f"bpp-{marker}":
        raise RuntimeError("the isolated desktop requires its own explicit tmux socket")
    excluded = ancestors()
    real_unit_before = unit_fingerprint(REAL_UNIT)
    children = []
    streams = []
    image_hash = None
    if image:
        with image.open("rb") as stream:
            image_hash = hashlib.file_digest(stream, "sha256").hexdigest()
    evidence = {"mode": "appimage" if image else "portable-helper-without-nix-store",
                "appimage": str(image) if image else None, "appimage_sha256": image_hash,
                "session_bus": environment["DBUS_SESSION_BUS_ADDRESS"],
                "runtime_directory": environment["XDG_RUNTIME_DIR"],
                "tmux_socket_name": environment["TMUX_TEST_SOCKET"],
                "tmux_directory": environment["TMUX_TMPDIR"],
                "operator_tmux_attachment_removed": environment.get("BPP_SMOKE_HOST_TMUX_WAS_SET") == "1",
                "desktop": "private headless Sway (pixman) with real Waybar StatusNotifier host"}

    def start(command: list[str], name: str):
        stream = (logs / f"{name}.log").open("w")
        streams.append(stream)
        child = subprocess.Popen(command, env=environment, stdout=stream, stderr=subprocess.STDOUT,
                                 start_new_session=True)
        children.append(child)
        return child

    def dbus(destination: str, path: str, interface: str, method: str, signature: str, values):
        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        return bus.call_sync(destination, path, interface, method, GLib.Variant(signature, values),
                             None, Gio.DBusCallFlags.NONE, 3000, None).unpack()

    def property_value(destination: str, path: str, interface: str, name: str):
        return dbus(destination, path, "org.freedesktop.DBus.Properties", "Get", "(ss)", (interface, name))[0]

    def sway(command: str, message_type: str = "command"):
        arguments = ["swaymsg", "-s", environment["SWAYSOCK"], "-t", message_type]
        if command:
            arguments.append(command)
        result = subprocess.run(arguments,
                                env=environment, text=True, capture_output=True, check=True)
        return json.loads(result.stdout)

    def owned_processes() -> set[int]:
        # Marker, or descended from a process this test started (see module
        # docstring); the compositor, bar and bus are excluded by the callers.
        return set(marked_processes(marker)) | descendants({child.pid for child in children})

    def windows(node):
        found = [node] if node.get("pid") and node.get("type") == "con" else []
        for child in node.get("nodes", []) + node.get("floating_nodes", []):
            found.extend(windows(child))
        return found

    try:
        bus_pid = dbus("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                       "GetConnectionUnixProcessID", "(s)", ("org.freedesktop.DBus",))[0]
        # dbus-run-session owns and stops the private bus after this child
        # returns. Do not kill our supervisor's sibling while reporting results.
        excluded.add(bus_pid)
        evidence["session_bus_pid"] = bus_pid
        config = scratch / "sway.conf"
        config.write_text("output HEADLESS-1 mode 1280x800\nseat seat0 fallback true\nxwayland disable\n")
        compositor = start(["sway", "-c", str(config)], "sway")
        runtime = Path(environment["XDG_RUNTIME_DIR"])
        socket = wait_for("private Sway IPC socket", lambda: next(runtime.glob("sway-ipc.*.sock"), None))
        display = wait_for("private Wayland socket", lambda: next((p for p in runtime.glob("wayland-*") if not p.name.endswith(".lock")), None))
        environment["SWAYSOCK"] = str(socket)
        environment["WAYLAND_DISPLAY"] = display.name
        evidence.update({"compositor_pid": compositor.pid, "sway_socket": str(socket), "wayland_display": display.name})
        bar_config = scratch / "waybar.json"
        bar_config.write_text(json.dumps({"layer": "top", "height": 28, "modules-right": ["tray"],
                                          "tray": {"icon-size": 20, "spacing": 8}}))
        css = scratch / "waybar.css"
        css.write_text("* { font-family: sans-serif; } window#waybar { background: #202020; }\n")
        host = start(["waybar", "--config", str(bar_config), "--style", str(css)], "waybar")
        wait_for("real StatusNotifier host", lambda: property_value(WATCHER, "/StatusNotifierWatcher", WATCHER, "IsStatusNotifierHostRegistered"))
        initial = property_value(WATCHER, "/StatusNotifierWatcher", WATCHER, "RegisteredStatusNotifierItems")
        if initial:
            raise RuntimeError(f"private tray unexpectedly contains items before app launch: {initial}")
        evidence["statusnotifier_host_pid"] = host.pid

        # The outer namespace hides physical sound/GPU devices even if an
        # application ignores the deliberately disconnected sound-server URLs.
        if image:
            # /dev/zfs is the ZFS control device, not a physical sound or GPU
            # device. Without it, on a host whose `zfs` executable is on PATH,
            # every `zfs` call waits libzfs's 10 s module timeout and the
            # bundled daemon's snapshot probe outlasts the GUI's 10 s startup
            # budget (issues/2026-11-03-the-daemon-startup-probe-waits-10-s-per-zfs-call-when-dev-zfs-is-absent.org).
            # Keep the host's real filesystem control plane, as a desktop has.
            app = start(["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--dev-bind-try", "/dev/zfs", "/dev/zfs",
                         # appimage-run creates its own user namespace. Its
                         # uid/gid map setup needs a writable, private procfs.
                         "--proc", "/proc", "--bind", str(scratch), str(scratch), "--bind", str(logs), str(logs),
                         "--", "appimage-run", str(image), "--ozone-platform=wayland", "--disable-gpu"], "appimage")
        else:
            # A second, distinct gate: the actual helper also runs on this
            # desktop in an otherwise empty root, with no host libraries or
            # Nix store available to satisfy an omitted dlopen dependency.
            shell = shutil.which("busybox")
            if not shell:
                raise RuntimeError("static BusyBox is required for the empty-root launcher check")
            bus_address = environment["DBUS_SESSION_BUS_ADDRESS"]
            bus_bind = []
            if bus_address.startswith("unix:path="):
                bus_path = bus_address.removeprefix("unix:path=").split(",", 1)[0]
                bus_bind = ["--ro-bind", bus_path, bus_path]
            app = start(["bwrap", "--ro-bind", str(helper_package), "/payload", "--dev", "/dev",
                         "--ro-bind", shell, "/bin/sh", "--symlink", "/bin/sh", "/bin/dirname",
                         "--proc", "/proc", "--bind", str(scratch), str(scratch), *bus_bind,
                         "--chdir", "/", "--setenv", "PATH", "/bin",
                         "--", "/payload/bin/ah-background"], "portable-helper")
        evidence["appimage_launcher_pid"] = app.pid
        items = wait_for("Background Process tray registration", lambda: property_value(
            WATCHER, "/StatusNotifierWatcher", WATCHER, "RegisteredStatusNotifierItems"))
        if len(items) != 1:
            raise RuntimeError(f"expected exactly one resident tray item, found {items}")
        service, slash, suffix = items[0].partition("/")
        item_path = "/" + suffix if slash else "/StatusNotifierItem"
        owner = dbus("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                     "GetNameOwner", "(s)", (service,))[0]
        pid = dbus("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                   "GetConnectionUnixProcessID", "(s)", (owner,))[0]
        owned = marked_processes(marker)
        if pid not in owned:
            raise RuntimeError("tray registration did not come from this test's app process tree")
        properties = dbus(service, item_path, "org.freedesktop.DBus.Properties", "GetAll",
                          "(s)", ("org.kde.StatusNotifierItem",))[0]
        if properties.get("Status") != "Active" or not (properties.get("IconName") or properties.get("IconPixmap")):
            raise RuntimeError("resident item did not export an active, nonempty tray icon")
        mappings = Path(f"/proc/{pid}/maps").read_text().splitlines()
        binaries = sorted({line.split()[-1] for line in mappings if line.split()[-1].endswith("/lib/ah-background/ah-background")})
        if len(binaries) != 1:
            raise RuntimeError(f"tray owner does not map the packaged ah-background ELF: {binaries}")
        # Resolve in the sender's mount namespace (the helper-only gate binds
        # its artifact at /payload, which deliberately does not exist here).
        helper = Path(f"/proc/{pid}/root") / binaries[0].lstrip("/")
        manifest = json.loads((helper.parent / "runtime.json").read_text())
        with helper.open("rb") as stream:
            if hashlib.file_digest(stream, "sha256").hexdigest() != manifest["files"]["ah-background"]:
                raise RuntimeError("running helper does not match its packaged manifest")
        if owned[pid].get("AH_BACKGROUND_ALWAYS_ON_AUDIO") != "0":
            raise RuntimeError("always-on audio was not explicitly disabled")
        if image and owned[pid].get("AH_BACKGROUND_APP_BIN") != str(image):
            raise RuntimeError(f"helper did not receive the original AppImage path: {owned[pid]}")
        # Retain successful resident observations even when later GUI readiness
        # fails; failure evidence must distinguish packaging from window startup.
        evidence.update({"background_pid": pid, "background_proc_exe": os.readlink(f"/proc/{pid}/exe"),
                         "background_mapped_elf": binaries[0], "background_environment": owned[pid],
                         "background_sha256": manifest["files"]["ah-background"],
                         "tray_item": items[0], "tray_status": properties["Status"],
                         "tray_icon_name": properties.get("IconName")})
        app_windows = []
        if image:
            app_directory = Path(binaries[0]).parents[3]
            evidence["expected_gui_directory"] = str(app_directory)

            def packaged_gui_windows():
                if app.poll() is not None:
                    raise RuntimeError(f"AppImage exited before GUI readiness: {app.returncode}")
                owned_now = owned_processes()
                matched = []
                observed = []
                for node in windows(sway("", "get_tree")):
                    window_pid = node.get("pid")
                    try:
                        executable = os.readlink(f"/proc/{window_pid}/exe")
                    except OSError:
                        executable = None
                    observed.append({**{key: node.get(key) for key in ("id", "pid", "name", "app_id")},
                                     "executable": executable, "marked": window_pid in owned_now})
                    if window_pid == pid or window_pid not in owned_now or "Agent Harbor" not in (node.get("name") or "") or executable is None:
                        continue
                    if Path(executable).parent == app_directory and (node.get("name") or "").endswith(ERROR_TITLE_SUFFIX):
                        raise RuntimeError(f"the AppImage GUI shows its error page: {node.get('name')!r}; "
                                           f"see {logs / 'appimage.log'}")
                    # The tray helper can also show a window titled Agent
                    # Harbor. Require the GUI executable at the AppImage root,
                    # not merely a window title or a marked descendant.
                    if Path(executable).parent == app_directory:
                        matched.append({**node, "executable": executable})
                evidence["observed_gui_windows"] = observed
                return matched

            app_windows = wait_for("real Agent Harbor GUI window", packaged_gui_windows)
            gui_log = logs / "appimage.log"

            def webui_ready():
                packaged_gui_windows()  # fails fast on an error page or an exited GUI
                text = gui_log.read_text(errors="replace")
                failures = [line for line in text.splitlines() if any(f in line for f in WEBUI_FAILURES)]
                if failures:
                    raise RuntimeError(f"the GUI could not serve the WebUI: {failures[0]}")
                return next((line for line in text.splitlines() if WEBUI_READY in line), None)

            evidence["gui_webui_ready"] = wait_for("the GUI's WebUI to be served by the bundled ah", webui_ready,
                                                   timeout=90).strip()
        evidence["gui_windows"] = [{key: node.get(key) for key in ("id", "pid", "name", "app_id", "executable")} for node in app_windows]
        time.sleep(3)
        if pid not in marked_processes(marker):
            raise RuntimeError("Background Process exited after registering the tray")
        if image and (app.poll() is not None or not packaged_gui_windows()):
            raise RuntimeError("the AppImage GUI disappeared after startup")
        if image:
            unit = Path(environment["XDG_CONFIG_HOME"]) / "systemd/user" / UNIT_NAME
            wanted = unit.parent / "default.target.wants" / UNIT_NAME
            registration = wait_for("the GUI's login registration in the private config", lambda: unit.is_file() and unit.read_text())
            exec_start = next((line.removeprefix("ExecStart=") for line in registration.splitlines()
                               if line.startswith("ExecStart=")), "")
            expected_launcher = app_directory / "resources/cli/ah-background"
            if shlex.split(exec_start)[:1] != [str(expected_launcher)]:
                raise RuntimeError(f"login registration does not start the packaged launcher: {exec_start!r}")
            if not wanted.is_symlink() or wanted.resolve() != unit.resolve():
                raise RuntimeError(f"login registration is not enabled: {wanted}")
            evidence.update({"login_registration_unit": str(unit), "login_registration_exec_start": exec_start})
        # Close real windows through only our own compositor. Electron's
        # window-all-closed path quits the Linux GUI and stops its WebUI child.
        if image:
            for window in app_windows:
                sway(f'[con_id={window["id"]}] kill')
            wait_for("GUI to quit", lambda: app.poll() is not None, timeout=20)
        # The background resident remains by design; terminate this test's
        # identified PID after proving that closing the GUI leaves it alive.
        if pid not in marked_processes(marker):
            raise RuntimeError("resident process unexpectedly died with the GUI")
        os.kill(pid, signal.SIGTERM)
        wait_for("test resident to exit", lambda: pid not in marked_processes(marker), timeout=10)
        if image:
            def tray_items():
                return property_value(WATCHER, "/StatusNotifierWatcher", WATCHER, "RegisteredStatusNotifierItems")

            def electron_processes():
                found = []
                for candidate in owned_processes():
                    try:
                        executable = Path(os.readlink(f"/proc/{candidate}/exe"))
                    except OSError:
                        continue
                    # The Electron executable is agent-harbor-gui.bin after the
                    # dispatcher change and agent-harbor-gui before it.
                    if executable.parent == app_directory and executable.name.startswith("agent-harbor-gui"):
                        found.append((candidate, str(executable)))
                return found

            def gui_windows_now():
                found = []
                for node in windows(sway("", "get_tree")):
                    try:
                        executable = Path(os.readlink(f"/proc/{node.get('pid')}/exe"))
                    except OSError:
                        continue
                    if executable.parent == app_directory:
                        found.append({"pid": node.get("pid"), "name": node.get("name"), "executable": str(executable)})
                return found

            def login_start(command: list[str], name: str, require_dispatch: bool) -> dict:
                """Start one login command and require a new tray item from the packaged helper."""
                wait_for("the previous tray item to leave the private tray", lambda: not tray_items(), timeout=15)
                process = start(command, name)

                def started():
                    if require_dispatch:
                        if electron_processes():
                            raise RuntimeError(f"--background-process started Electron: {electron_processes()}")
                        if gui_windows_now():
                            raise RuntimeError(f"--background-process opened the GUI: {gui_windows_now()}")
                    if process.poll() is not None:
                        output = (logs / f"{name}.log").read_text(errors="replace")
                        # Lines only the Electron main process prints.
                        if require_dispatch and "[main] " in output:
                            raise RuntimeError(f"--background-process reached Electron, which exited with "
                                               f"{process.returncode}; see {logs / (name + '.log')}")
                        raise RuntimeError(f"{name} exited with {process.returncode}; see {logs / (name + '.log')}")
                    return tray_items()

                found = wait_for(f"a new tray item from {name}", started, timeout=60)
                if len(found) != 1:
                    raise RuntimeError(f"expected exactly one tray item from {name}, found {found}")
                item_service, item_slash, item_suffix = found[0].partition("/")
                item_owner = dbus("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                                  "GetNameOwner", "(s)", (item_service,))[0]
                owner_pid = dbus("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                                 "GetConnectionUnixProcessID", "(s)", (item_owner,))[0]
                if owner_pid not in owned_processes():
                    raise RuntimeError(f"the tray item from {name} does not belong to this run")
                item_properties = dbus(item_service, "/" + item_suffix if item_slash else "/StatusNotifierItem",
                                       "org.freedesktop.DBus.Properties", "GetAll", "(s)",
                                       ("org.kde.StatusNotifierItem",))[0]
                if item_properties.get("Status") != "Active":
                    raise RuntimeError(f"the tray item from {name} is not Active: {item_properties.get('Status')}")
                mapped = sorted({line.split()[-1] for line in Path(f"/proc/{owner_pid}/maps").read_text().splitlines()
                                 if line.split()[-1].endswith("/lib/ah-background/ah-background")})
                expected_elf = str(app_directory / "resources/lib/ah-background/ah-background")
                if mapped != [expected_elf]:
                    raise RuntimeError(f"the tray owner from {name} maps {mapped}, not {expected_elf}")
                observed = {"command": command, "launcher_pid": process.pid, "tray_owner_pid": owner_pid,
                            "tray_item": found[0], "tray_status": item_properties["Status"], "mapped_elf": mapped[0]}
                if require_dispatch:
                    # For 10 s the image must stay Electron-free and windowless.
                    deadline = time.monotonic() + 10
                    while time.monotonic() < deadline:
                        started()
                        time.sleep(0.2)
                    observed["electron_free_seconds"] = 10
                    owner_environment = marked_processes(marker).get(owner_pid, {})
                    observed["background_environment"] = owner_environment
                    if owner_environment.get("AH_BACKGROUND_APP_BIN") != str(image):
                        raise RuntimeError(f"the dispatcher did not pass the image path: {owner_environment}")
                    if owner_environment.get("AH_BACKGROUND_AH_BIN") != str(app_directory / "resources/cli/ah"):
                        raise RuntimeError(f"the dispatcher did not pass the image's own ah: {owner_environment}")
                os.kill(owner_pid, signal.SIGTERM)
                wait_for(f"the tray owner from {name} to exit", lambda: owner_pid not in owned_processes(), timeout=10)
                wait_for(f"{name} to exit", lambda: process.poll() is not None, timeout=10)
                return observed

            # The same device-free namespace the GUI ran in (see above).
            isolated = ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--dev-bind-try", "/dev/zfs", "/dev/zfs",
                        "--proc", "/proc", "--bind", str(scratch), str(scratch), "--bind", str(logs), str(logs), "--"]
            # Rule 2: what this registration starts at the next login.
            evidence["login_start_registered_exec_start"] = login_start(
                [*isolated, *shlex.split(exec_start)], "registered-exec-start", require_dispatch=False)
            # Option 1: what an AppImage on its runtime's mount registers,
            # through the same AppRun and dispatcher (appimage-run on home-pc).
            evidence["login_start_background_process_flag"] = login_start(
                [*isolated, "appimage-run", str(image), "--background-process"],
                "appimage-background-process", require_dispatch=True)
        evidence["status"] = "passing"
    finally:
        if "SWAYSOCK" in environment:
            try:
                (logs / "sway-tree.json.log").write_text(json.dumps(sway("", "get_tree"), indent=2) + "\n")
            except Exception as error:
                evidence["sway_diagnostic_error"] = str(error)
        # Even an ah-webui child that uses mux internally must only reach this
        # run's named server. The fresh directory and explicit -L identify the
        # owned socket; never inspect or clean up the operator's default server.
        tmux_socket = Path(environment["TMUX_TMPDIR"]) / f"tmux-{os.getuid()}" / environment["TMUX_TEST_SOCKET"]
        if tmux_socket.exists():
            stopped = subprocess.run(["tmux", "-L", environment["TMUX_TEST_SOCKET"], "kill-server"],
                                     env=environment, text=True, capture_output=True)
            (logs / "tmux-cleanup.log").write_text(stopped.stdout + stopped.stderr)
            evidence["owned_tmux_cleanup_status"] = stopped.returncode
        victims = owned_processes() - excluded
        for pid in victims:
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and owned_processes() - excluded:
            time.sleep(0.1)
        remaining = owned_processes() - excluded
        for pid in remaining:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        for child in children:
            child.wait(timeout=10)
        for stream in streams:
            stream.close()
        for path in (scratch / "ah-home").rglob("*.log"):
            if path.is_file():
                destination = logs / "ah-state" / path.relative_to(scratch / "ah-home")
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(path, destination)
        evidence["cleanup_remaining_pids"] = sorted(owned_processes() - excluded)
        evidence["real_user_unit_unchanged"] = unit_fingerprint(REAL_UNIT) == real_unit_before
        # The CLI's log writer leaves a lock beside AH_LOG_FILE. Its processes
        # are gone now; the lock is no evidence and would show in `git status`.
        (logs / "native-cli.log.lock").unlink(missing_ok=True)
        (logs / "evidence.json.log").write_text(json.dumps(evidence, indent=2) + "\n")
        if evidence["cleanup_remaining_pids"]:
            raise RuntimeError(f"test processes remain: {evidence['cleanup_remaining_pids']}")
        if not evidence["real_user_unit_unchanged"]:
            raise RuntimeError(f"the test changed the real user's login registration: {REAL_UNIT}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path, nargs="?")
    parser.add_argument("--helper-package", type=Path)
    parser.add_argument("--inside", type=Path)
    parser.add_argument("--logs", type=Path)
    args = parser.parse_args()
    if bool(args.image) == bool(args.helper_package):
        parser.error("provide exactly one AppImage or --helper-package")
    image = args.image.resolve(strict=True) if args.image else None
    helper_package = args.helper_package.resolve(strict=True) if args.helper_package else None
    if args.inside:
        run_desktop(image, args.inside, args.logs, helper_package)
        return 0
    log_root = ROOT / ".result/test-logs"
    log_root.mkdir(parents=True, exist_ok=True)
    logs = Path(tempfile.mkdtemp(prefix="appimage-background-", dir=log_root))
    with tempfile.TemporaryDirectory(prefix="bpp-desktop-") as temporary:
        scratch = Path(temporary)
        environment = os.environ.copy()
        environment["BPP_SMOKE_HOST_TMUX_WAS_SET"] = "1" if environment.get("TMUX") else "0"
        for name in ("DISPLAY", "WAYLAND_DISPLAY", "SWAYSOCK", "XAUTHORITY", "AH_BINARY", "AH_BACKGROUND_BIN",
                     "AH_BACKGROUND_AH_BIN", "AH_BACKGROUND_APP_BIN", "AH_DAEMON_DB_PATH", "AH_USER_CONFIG_LOCATION",
                     "TMUX", "TMUX_PANE"):
            environment.pop(name, None)
        for suffix in ("config", "data", "state", "cache", "runtime"):
            directory = scratch / suffix
            directory.mkdir(mode=0o700)
            environment[f"XDG_{suffix.upper()}_HOME" if suffix != "runtime" else "XDG_RUNTIME_DIR"] = str(directory)
        (scratch / "tmp").mkdir()
        (scratch / "tmux").mkdir(mode=0o700)
        marker = uuid.uuid4().hex
        environment.update({"TMPDIR": str(scratch / "tmp"), "AH_HOME": str(scratch / "ah-home"),
                            "AH_LOG_FILE": str(logs / "native-cli.log"),
                            "BPP_SMOKE_RUN_ID": marker, "TMUX_TEST_SOCKET": f"bpp-{marker}",
                            "TMUX_TMPDIR": str(scratch / "tmux"), "WLR_BACKENDS": "headless",
                            "WLR_RENDERER": "pixman", "WLR_LIBINPUT_NO_DEVICES": "1",
                            "XDG_CURRENT_DESKTOP": "sway", "XDG_SESSION_TYPE": "wayland",
                            "SLINT_BACKEND": "winit-skia-software", "LIBGL_ALWAYS_SOFTWARE": "1",
                            "AH_BACKGROUND_ALWAYS_ON_AUDIO": "0",
                            "AH_BACKGROUND_INSTANCE_LOCK": str(scratch / "background.lock"),
                            "PULSE_SERVER": f"unix:{scratch}/no-audio", "PIPEWIRE_REMOTE": "bpp-no-audio",
                            "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={scratch}/no-system-bus"})
        with (logs / "driver.log").open("w") as log:
            artifact_arguments = [str(image)] if image else ["--helper-package", str(helper_package)]
            result = subprocess.run(["dbus-run-session", "--", sys.executable, str(Path(__file__).resolve()),
                                     *artifact_arguments, "--inside", str(scratch), "--logs", str(logs)],
                                    env=environment, stdout=log, stderr=subprocess.STDOUT)
        leftovers = marked_processes(environment["BPP_SMOKE_RUN_ID"])
        if leftovers:
            raise RuntimeError(f"isolated desktop processes survived cleanup: {sorted(leftovers)}")
    label = "Linux AppImage background" if image else "Portable helper without Nix store"
    print(f"{label} smoke {'passed' if result.returncode == 0 else 'FAILED'}; logs: {logs}")
    if result.returncode:
        for log_path in sorted(logs.rglob("*.log")):
            print(f"  {log_path} ({log_path.stat().st_size} bytes)")
    return result.returncode


if __name__ == "__main__":
    sys.exit(main())
