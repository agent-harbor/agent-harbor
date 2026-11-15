#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Exercise the production Linux bootstrap on a real private display and bus.

No GUI, renderer, D-Bus transport, or appearance watcher is mocked. The existing
coding-empty preview uses fixture task content and never submits a task, but
runs the real native Slint event loop. A private bus without portal activation
services makes the appearance query fail normally after its real method call;
that must not panic or prevent the window from rendering. Xvfb is the real X11
server, with software Skia rendering. Physical sound devices are hidden and
sound-server addresses disconnected. HOME is unchanged; XDG and tmux are private.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import tempfile
import time
import traceback
import uuid


ROOT = Path(__file__).resolve().parents[1]


def wait_for(label, predicate, children, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        for name, process in children:
            if process.poll() is not None:
                raise RuntimeError(f"{name} exited with {process.returncode} while waiting for {label}")
        value = predicate()
        if value:
            return value
        time.sleep(0.1)
    raise RuntimeError(f"timed out waiting for {label}")


def read_display_number(read_fd, timeout=20):
    """The display number an X server started with `-displayfd` writes to `read_fd`.

    The server writes the number and the newline separately (xserver
    `os/connection.c`, `NotifyParentProcess`:
    https://gitlab.freedesktop.org/xorg/xserver/-/blob/master/os/connection.c),
    and exits with "Cannot write display number" if the second write fails. So
    the whole line is read before the caller closes its end.
    """
    deadline = time.monotonic() + timeout
    data = b""
    while not data.endswith(b"\n"):
        remaining = deadline - time.monotonic()
        if remaining <= 0 or not select.select([read_fd], [], [], remaining)[0]:
            raise RuntimeError(f"private Xvfb did not publish a display number (read {data!r})")
        chunk = os.read(read_fd, 64)
        if not chunk:
            break
        data += chunk
    number = data.decode().strip()
    if not number.isdigit():
        raise RuntimeError(f"invalid private display number: {number!r}")
    return number


def group_members(groups):
    result = []
    for stat in Path("/proc").glob("[0-9]*/stat"):
        try:
            fields = stat.read_text().rsplit(")", 1)[1].split()
            if int(fields[2]) in groups and fields[0] != "Z":
                result.append(int(stat.parent.name))
        except (OSError, ValueError, IndexError):
            continue
    return result


def verify(binary: Path, scratch: Path, logs: Path):
    env = os.environ.copy()
    inherited_tmux = bool(env.get("TMUX"))
    for name in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "XAUTHORITY",
                 "DBUS_SESSION_BUS_ADDRESS", "TMUX", "TMUX_PANE", "AH_BINARY",
                 "AH_BACKGROUND_BIN", "AH_BACKGROUND_AH_BIN", "AH_BACKGROUND_APP_BIN",
                 "AH_USER_CONFIG_LOCATION", "AH_DAEMON_DB_PATH"):
        env.pop(name, None)
    for kind in ("config", "data", "state", "cache", "runtime", "tmp", "tmux"):
        path = scratch / kind
        path.mkdir(mode=0o700)
        if kind in ("config", "data", "state", "cache"):
            env[f"XDG_{kind.upper()}_HOME"] = str(path)
    socket_name = f"bpp-dbus-{uuid.uuid4().hex}"
    env.update({
        "XDG_RUNTIME_DIR": str(scratch / "runtime"), "TMPDIR": str(scratch / "tmp"),
        "AH_HOME": str(scratch / "ah-home"), "TMUX_TEST_SOCKET": socket_name,
        "TMUX_TMPDIR": str(scratch / "tmux"), "SLINT_BACKEND": "winit-skia-software",
        "LIBGL_ALWAYS_SOFTWARE": "1", "AH_BACKGROUND_ALWAYS_ON_AUDIO": "0",
        "PULSE_SERVER": f"unix:{scratch}/no-audio", "PIPEWIRE_REMOTE": "bpp-no-audio",
        "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={scratch}/no-system-bus", "RUST_BACKTRACE": "1",
    })
    children = []
    streams = []
    evidence = {"binary": str(binary), "renderer": env["SLINT_BACKEND"],
                "operator_tmux_attachment_removed": inherited_tmux,
                "tmux_socket": socket_name, "tmux_directory": env["TMUX_TMPDIR"]}

    def start(arguments, name, **kwargs):
        log = (logs / f"{name}.log").open("w")
        streams.append(log)
        process = subprocess.Popen(arguments, env=env, stdout=log, stderr=subprocess.STDOUT,
                                   start_new_session=True, **kwargs)
        children.append((name, process))
        return process

    try:
        read_fd, write_fd = os.pipe()
        try:
            xvfb = start(["Xvfb", "-displayfd", str(write_fd), "-screen", "0", "1024x768x24",
                          "-nolisten", "tcp", "-noreset", "-ac"], "xvfb", pass_fds=(write_fd,))
            os.close(write_fd)
            write_fd = -1
            env["DISPLAY"] = f":{read_display_number(read_fd)}"
        finally:
            os.close(read_fd)
            if write_fd >= 0:
                os.close(write_fd)

        bus_socket = scratch / "bus"
        bus_config = scratch / "bus.conf"
        bus_config.write_text(f'''<busconfig>
  <type>session</type><listen>unix:path={bus_socket}</listen><auth>EXTERNAL</auth>
  <policy context="default">
    <allow own="*"/><allow send_destination="*" eavesdrop="true"/>
    <allow receive_sender="*" eavesdrop="true"/>
  </policy>
</busconfig>
''')
        bus = start(["dbus-daemon", "--nofork", "--config-file", str(bus_config)], "dbus")
        wait_for("private D-Bus socket", bus_socket.exists, children)
        env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={bus_socket}"
        monitor = start(["stdbuf", "-oL", "dbus-monitor", "--address", env["DBUS_SESSION_BUS_ADDRESS"],
                         "type='method_call',destination='org.freedesktop.portal.Desktop'"], "watcher-traffic")
        traffic = logs / "watcher-traffic.log"
        wait_for("D-Bus monitor readiness", lambda: traffic.stat().st_size > 0, children)

        # Keep the real Nix-linked executable/runtime available while denying
        # physical sound devices and all writes outside the test's directories.
        app = start(["bwrap", "--ro-bind", "/", "/", "--dev", "/dev",
                     "--bind", str(scratch), str(scratch), "--bind", str(logs), str(logs),
                     "--", str(binary), "--preview", "coding-empty"], "background")
        evidence.update({"display": env["DISPLAY"], "xvfb_pid": xvfb.pid,
                         "session_bus": env["DBUS_SESSION_BUS_ADDRESS"], "bus_pid": bus.pid,
                         "monitor_pid": monitor.pid, "application_launcher_pid": app.pid})

        def rendered_window():
            tree = subprocess.run(["xwininfo", "-root", "-tree"], env=env, text=True,
                                  capture_output=True, check=True).stdout
            (logs / "window-tree.log").write_text(tree)
            for identifier in re.findall(r'(0x[0-9a-f]+)\s+"Agent Harbor"', tree):
                info = subprocess.run(["xwininfo", "-id", identifier], env=env, text=True,
                                      capture_output=True, check=True).stdout
                if "Map State: IsViewable" in info:
                    (logs / "window.log").write_text(info)
                    return identifier
            return None

        evidence["window_id"] = wait_for("real viewable Slint window", rendered_window, children)
        wait_for("real Slint appearance query", lambda: "member=ReadOne" in traffic.read_text()
                 and "org.freedesktop.appearance" in traffic.read_text(), children)
        # The watcher is asynchronous. Keep the actual event loop alive after
        # the query so a delayed panic cannot be mistaken for successful startup.
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            if app.poll() is not None:
                raise RuntimeError(f"the real preview exited unexpectedly: {app.returncode}")
            time.sleep(0.1)
        app_log = (logs / "background.log").read_text()
        if "panicked at" in app_log or "there is no reactor running" in app_log:
            raise RuntimeError("the real application reported a runtime panic")
        evidence.update({"appearance_query_observed": True, "status": "passing"})
    finally:
        owned_socket = Path(env["TMUX_TMPDIR"]) / f"tmux-{os.getuid()}" / socket_name
        if owned_socket.exists():
            result = subprocess.run(["tmux", "-L", socket_name, "kill-server"], env=env,
                                    text=True, capture_output=True)
            (logs / "tmux-cleanup.log").write_text(result.stdout + result.stderr)
        groups = {process.pid for _, process in children}
        for _, process in reversed(children):
            if process.poll() is None:
                try:
                    os.killpg(process.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
        deadline = time.monotonic() + 5
        while group_members(groups) and time.monotonic() < deadline:
            time.sleep(0.1)
        for group in groups:
            try:
                os.killpg(group, signal.SIGKILL)
            except ProcessLookupError:
                pass
        for _, process in children:
            process.wait(timeout=5)
        for stream in streams:
            stream.close()
        evidence["cleanup_remaining_pids"] = group_members(groups)
        (logs / "evidence.json.log").write_text(json.dumps(evidence, indent=2) + "\n")
        if evidence["cleanup_remaining_pids"]:
            raise RuntimeError(f"owned processes survived cleanup: {evidence['cleanup_remaining_pids']}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    log_root = Path(os.environ.get("AH_TEST_LOG_DIR", ROOT / ".result/test-logs"))
    log_root.mkdir(parents=True, exist_ok=True)
    logs = Path(tempfile.mkdtemp(prefix="background-dbus-", dir=log_root))
    try:
        with tempfile.TemporaryDirectory(prefix="bpp-dbus-", dir="/tmp") as directory:
            verify(args.binary.resolve(strict=True), Path(directory), logs)
    except Exception:
        (logs / "driver.log").write_text(traceback.format_exc())
        print(f"Linux Background Process D-Bus runtime FAILED; logs: {logs}")
        for log in sorted(logs.iterdir()):
            if log.is_file():
                print(f"  {log} ({log.stat().st_size} bytes)")
        return 1
    print(f"Linux Background Process D-Bus runtime passed; logs: {logs}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
