#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Runtime teardown test: the AppImage runtime must not leave a dead FUSE mount.

specs/Agent-Harbor-GUI.md § "Our own AppImage runtime (design D)", Tests,
"Runtime teardown test". The race it covers is fact A19 (and D9): the
type2-runtime's FUSE daemon removes libfuse's signal handlers when its session
loop ends and only then unmounts, so a second SIGTERM, or the SIGPIPE its
keepalive thread raises once the last client is gone, can kill it in between
and leave the mount in /proc/self/mountinfo with no server ("Transport
endpoint is not connected"). Our runtime ignores those signals from the end of
the loop until it exits (change 3).

The test builds a minimal image from a runtime and the toolset's mksquashfs
and runs three kinds of round against it, ``rounds`` of each:

``both``
    SIGTERM to the client and to the FUSE daemon together, as systemd's
    KillMode=control-group does at a stop or logout.
``storm``
    The same, and then SIGTERM to the daemon every millisecond until it exits,
    for at most 2 s, which covers the teardown window whenever it opens.
``client-exit``
    The client exits on its own (after a random 0 to 30 ms) while the daemon
    gets that storm: the keepalive thread's SIGPIPE path.

After each round it waits for the daemon to exit, then counts a dead mount
(the mount still listed and ``stat`` failing with ENOTCONN) and removes it
with ``fusermount3 -u -z``. With ``--runtime`` it requires 0 dead mounts in
every kind. With ``--control-runtime`` (the same derivation built without the
patch) it requires at least one dead mount over the control's rounds; a
control without one makes the run inconclusive (exit status 2), not passing.

Why a stand-in AppRun instead of the real application: the race is entirely
inside the runtime, between its FUSE daemon and the processes that hold its
keepalive pipe. The stand-in AppRun is a shell script that records the mount
directory and then ``exec``s ``sleep``, so the "client" is exactly what
AppRun leaves behind in a real image: one process holding the keepalive pipe's
read end and a descriptor on the mount. Electron would add minutes per round
and nothing the runtime can see. The real image is exercised by the Incus run
(tests/linux_appimage_runtime_incus.py).

Process custody: the test makes itself a child subreaper
(PR_SET_CHILD_SUBREAPER), so the daemon, which the runtime daemonizes, is
re-parented to it. It signals only the client it started and the daemon it
finds among its own children, identified by a ``/dev/fuse`` descriptor and by
its executable being this run's image, under this run's private directory.
Nothing is found or killed by name or pattern.

Each run writes its full log and a ``summary.json`` under
``.result/test-logs/appimage-runtime-teardown-*`` (or ``--log-dir``); on
failure it prints their paths only.
"""

from __future__ import annotations

import argparse
import ctypes
import errno
import json
import os
import random
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path

PR_SET_CHILD_SUBREAPER = 36
KINDS = ("both", "storm", "client-exit")
STORM_INTERVAL_S = 0.001
STORM_LIMIT_S = 2.0
# Generous: a loaded host (load average near 100 on home-pc) slows the mount.
READY_TIMEOUT_S = 60.0
DAEMON_EXIT_TIMEOUT_S = 30.0

APP_RUN = """#!/bin/sh
# Stand-in for the application (see the test's docstring): record the mount
# directory, wait until the test has found the FUSE daemon, then become one
# process that holds the keepalive pipe for $AH_TEARDOWN_SLEEP seconds.
printf '%s\\n' "$APPDIR" > "$AH_TEARDOWN_READY.tmp"
mv "$AH_TEARDOWN_READY.tmp" "$AH_TEARDOWN_READY"
read -r _ < "$AH_TEARDOWN_GO"
exec sleep "$AH_TEARDOWN_SLEEP"
"""


class TestError(Exception):
    """A failure of the test's own machinery (not a dead mount)."""


@dataclass
class KindResult:
    rounds: int = 0
    dead_mounts: int = 0
    daemon_not_exited: int = 0
    dead_rounds: list[int] = field(default_factory=list)


def set_child_subreaper() -> None:
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0:
        err = ctypes.get_errno()
        raise TestError(f"prctl(PR_SET_CHILD_SUBREAPER) failed: {os.strerror(err)}")


def find_setuid_fusermount() -> str:
    """The setuid-root fusermount the runtime will find on PATH (D8)."""
    for directory in os.environ.get("PATH", "").split(os.pathsep):
        for name in ("fusermount3", "fusermount"):
            candidate = Path(directory) / name
            try:
                st = candidate.stat()
            except OSError:
                continue
            if st.st_uid == 0 and st.st_mode & 0o4000:
                return str(candidate)
    raise TestError(
        "no setuid-root fusermount3 or fusermount on PATH; the runtime cannot mount "
        "(on NixOS put /run/wrappers/bin on PATH)"
    )


def build_image(runtime: Path, mksquashfs: Path, work: Path, name: str) -> Path:
    """Runtime bytes followed by a squashfs whose AppRun is the stand-in."""
    appdir = work / f"{name}.AppDir"
    appdir.mkdir()
    app_run = appdir / "AppRun"
    app_run.write_text(APP_RUN)
    app_run.chmod(0o755)
    squashfs = work / f"{name}.squashfs"
    subprocess.run(
        [str(mksquashfs), str(appdir), str(squashfs), "-root-owned", "-noappend", "-comp", "gzip", "-quiet"],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    image = work / f"{name}.AppImage"
    with image.open("wb") as out:
        out.write(runtime.read_bytes())
        out.write(squashfs.read_bytes())
    image.chmod(0o755)
    return image


def children_of(pid: int) -> list[int]:
    result = []
    try:
        tasks = os.listdir(f"/proc/{pid}/task")
    except OSError:
        return result
    for task in tasks:
        try:
            result.extend(int(c) for c in Path(f"/proc/{pid}/task/{task}/children").read_text().split())
        except OSError:
            continue
    return result


def has_dev_fuse(pid: int) -> bool:
    try:
        for fd in os.listdir(f"/proc/{pid}/fd"):
            try:
                if os.readlink(f"/proc/{pid}/fd/{fd}") == "/dev/fuse":
                    return True
            except OSError:
                continue
    except OSError:
        return False
    return False


def exe_of(pid: int) -> str | None:
    try:
        return os.readlink(f"/proc/{pid}/exe")
    except OSError:
        return None


def find_daemon(image: Path, client_pid: int) -> int:
    """Our child (as subreaper) that runs the image and holds /dev/fuse."""
    image_path = str(image.resolve())
    for pid in children_of(os.getpid()):
        if pid == client_pid:
            continue
        if exe_of(pid) == image_path and has_dev_fuse(pid):
            return pid
    raise TestError("found no FUSE daemon among the test's children")


def reap_children() -> None:
    while True:
        try:
            pid, _ = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return
        if pid == 0:
            return


def process_gone(pid: int) -> bool:
    """True once ``pid`` has exited (and, being our child, been reaped)."""
    try:
        done, _ = os.waitpid(pid, os.WNOHANG)
        if done == pid:
            return True
    except ChildProcessError:
        pass
    try:
        state = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0]
    except OSError:
        return True
    return state in ("Z", "X")


def signal_pid(pid: int, sig: int) -> None:
    try:
        os.kill(pid, sig)
    except ProcessLookupError:
        pass


def storm(pid: int) -> bool:
    """SIGTERM to ``pid`` every millisecond until it exits; True if it did."""
    deadline = time.monotonic() + STORM_LIMIT_S
    while time.monotonic() < deadline:
        if process_gone(pid):
            return True
        signal_pid(pid, signal.SIGTERM)
        time.sleep(STORM_INTERVAL_S)
    return process_gone(pid)


def wait_gone(pid: int, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if process_gone(pid):
            return True
        time.sleep(0.005)
    return False


def mount_points() -> set[str]:
    result = set()
    for line in Path("/proc/self/mountinfo").read_text().splitlines():
        fields = line.split()
        if len(fields) > 4:
            result.add(fields[4].replace("\\040", " "))
    return result


def is_dead_mount(path: str) -> bool:
    if path not in mount_points():
        return False
    try:
        os.stat(path)
    except OSError as error:
        return error.errno == errno.ENOTCONN
    return False


def release_client(fifo: Path, client: subprocess.Popen) -> None:
    """Let the stand-in AppRun past its wait (it reads one line from ``fifo``)."""
    deadline = time.monotonic() + READY_TIMEOUT_S
    while True:
        try:
            fd = os.open(fifo, os.O_WRONLY | os.O_NONBLOCK)
            break
        except OSError as error:
            # ENXIO: AppRun has not opened its end yet.
            if error.errno != errno.ENXIO:
                raise
        if client.poll() is not None or time.monotonic() > deadline:
            raise TestError("the stand-in AppRun did not wait for its go signal")
        time.sleep(0.001)
    try:
        os.write(fd, b"go\n")
    finally:
        os.close(fd)


def run_round(
    kind: str,
    image: Path,
    tmpdir: Path,
    fusermount: str,
    log,
    rng: random.Random,
) -> tuple[bool, bool]:
    """One round; returns (dead mount left, daemon failed to exit)."""
    ready = tmpdir / "ready"
    ready.unlink(missing_ok=True)
    go = tmpdir / "go"
    go.unlink(missing_ok=True)
    os.mkfifo(go, 0o600)
    sleep_s = f"{rng.uniform(0.0, 0.03):.3f}" if kind == "client-exit" else "600"
    env = dict(os.environ)
    env.update(
        {
            "TMPDIR": str(tmpdir),
            "AH_TEARDOWN_READY": str(ready),
            "AH_TEARDOWN_GO": str(go),
            "AH_TEARDOWN_SLEEP": sleep_s,
            "APPIMAGE_SILENT_INSTALL": "1",
        }
    )
    client = subprocess.Popen(
        [str(image)], env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True
    )
    deadline = time.monotonic() + READY_TIMEOUT_S
    while not ready.exists():
        if client.poll() is not None and not ready.exists():
            raise TestError(f"image exited with {client.returncode} before mounting")
        if time.monotonic() > deadline:
            signal_pid(client.pid, signal.SIGKILL)
            raise TestError("image did not mount within the timeout")
        time.sleep(0.001)
    mount_dir = ready.read_text().strip()
    daemon = find_daemon(image, client.pid)
    release_client(go, client)

    if kind == "client-exit":
        # The client exits by itself after its random sleep; the daemon gets
        # the storm from now until it exits.
        exited = storm(daemon)
    else:
        os.kill(client.pid, signal.SIGTERM)
        os.kill(daemon, signal.SIGTERM)
        exited = storm(daemon) if kind == "storm" else wait_gone(daemon, DAEMON_EXIT_TIMEOUT_S)
    if not exited:
        exited = wait_gone(daemon, DAEMON_EXIT_TIMEOUT_S)
    not_exited = not exited
    if not_exited:
        print(f"[{kind}] daemon {daemon} did not exit; killing it", file=log, flush=True)
        signal_pid(daemon, signal.SIGKILL)
        wait_gone(daemon, DAEMON_EXIT_TIMEOUT_S)

    # The client may still sleep (client-exit's daemon storm can finish first).
    if client.poll() is None:
        signal_pid(client.pid, signal.SIGTERM)
    client.wait(timeout=DAEMON_EXIT_TIMEOUT_S)
    reap_children()

    dead = is_dead_mount(mount_dir)
    if dead:
        subprocess.run([fusermount, "-u", "-z", mount_dir], check=False, stdout=log, stderr=log)
    elif mount_dir in mount_points():
        # A live mount with its daemon gone cannot happen; a mount whose daemon
        # we had to kill is unmounted lazily so the next round starts clean.
        subprocess.run([fusermount, "-u", "-z", mount_dir], check=False, stdout=log, stderr=log)
    try:
        os.rmdir(mount_dir)
    except OSError:
        pass
    return dead, not_exited


def run_runtime(
    label: str,
    runtime: Path,
    mksquashfs: Path,
    rounds: int,
    work: Path,
    fusermount: str,
    log,
    seed: int,
    results: dict[str, KindResult],
) -> None:
    """Run every kind of round, counting into ``results`` as it goes."""
    image = build_image(runtime, mksquashfs, work, label)
    tmpdir = work / f"{label}-tmp"
    tmpdir.mkdir()
    rng = random.Random(seed)
    for kind in KINDS:
        for index in range(rounds):
            dead, not_exited = run_round(kind, image, tmpdir, fusermount, log, rng)
            result = results[kind]
            result.rounds += 1
            if dead:
                result.dead_mounts += 1
                result.dead_rounds.append(index)
                print(f"[{label}/{kind}] round {index}: dead mount", file=log, flush=True)
            if not_exited:
                result.daemon_not_exited += 1


def default_log_dir() -> Path:
    root = Path(__file__).resolve().parent.parent / ".result" / "test-logs"
    root.mkdir(parents=True, exist_ok=True)
    return Path(tempfile.mkdtemp(prefix="appimage-runtime-teardown-", dir=root))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--runtime", type=Path, help="the runtime that must leave no dead mount")
    parser.add_argument("--control-runtime", type=Path, help="the unpatched runtime (negative control)")
    parser.add_argument("--mksquashfs", type=Path, required=True)
    parser.add_argument("--rounds", type=int, default=200, help="rounds of each kind (default 200)")
    parser.add_argument("--seed", type=int, default=20261116)
    parser.add_argument("--log-dir", type=Path)
    args = parser.parse_args(argv)
    if args.runtime is None and args.control_runtime is None:
        parser.error("give --runtime, --control-runtime or both")

    log_dir = args.log_dir or default_log_dir()
    log_dir.mkdir(parents=True, exist_ok=True)
    log_path = log_dir / "test.log"
    summary_path = log_dir / "summary.json"
    summary: dict = {"rounds_per_kind": args.rounds, "kinds": list(KINDS)}
    status = 0
    fusermount = "fusermount3"
    with log_path.open("w") as log, tempfile.TemporaryDirectory(prefix="ah-teardown-") as work_str:
        work = Path(work_str)
        try:
            set_child_subreaper()
            fusermount = find_setuid_fusermount()
            summary["fusermount"] = fusermount
            runs = []
            if args.control_runtime is not None:
                runs.append(("control", args.control_runtime))
            if args.runtime is not None:
                runs.append(("runtime", args.runtime))
            for label, runtime in runs:
                started = time.monotonic()
                results = {kind: KindResult() for kind in KINDS}
                summary[label] = {"path": str(runtime), "results": results}
                run_runtime(
                    label, runtime, args.mksquashfs, args.rounds, work, fusermount, log, args.seed, results
                )
                summary[label]["seconds"] = round(time.monotonic() - started, 1)
                total_dead = sum(r.dead_mounts for r in results.values())
                hung = sum(r.daemon_not_exited for r in results.values())
                if label == "runtime" and (total_dead or hung):
                    status = max(status, 1)
                if label == "control" and total_dead == 0:
                    summary["control_inconclusive"] = True
                    status = max(status, 2)
        except (TestError, subprocess.CalledProcessError, OSError) as error:
            print(f"error: {error}", file=log, flush=True)
            summary["error"] = str(error)
            status = 1
        finally:
            # Mounts that a failed round left in this run's private directory.
            for mount in sorted(mount_points()):
                if mount.startswith(work_str):
                    subprocess.run([fusermount, "-u", "-z", mount], check=False, stdout=log, stderr=log)
            shutil.rmtree(work, ignore_errors=True)
    summary["status"] = {0: "pass", 1: "fail", 2: "inconclusive"}[status]
    # Flatten the per-kind counters (also those of a run an error cut short).
    for label in ("control", "runtime"):
        if label in summary:
            for kind, result in summary[label].pop("results").items():
                summary[label][kind] = vars(result)
    summary_path.write_text(json.dumps(summary, indent=2) + "\n")

    for label in ("control", "runtime"):
        if label in summary:
            counts = ", ".join(
                f"{kind} {summary[label][kind]['dead_mounts']}/{summary[label][kind]['rounds']}" for kind in KINDS
            )
            print(f"{label}: dead mounts {counts}")
    if status:
        print(f"appimage runtime teardown test {summary['status'].upper()}: see {log_path} "
              f"({log_path.stat().st_size} bytes) and {summary_path}")
    return status


if __name__ == "__main__":
    sys.exit(main())
