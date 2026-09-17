#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Run a command (normally `prek run --all-files`) under a tracked-file watcher.

WHY THIS EXISTS
---------------
prek decides a hook "modified files" by snapshotting `git diff` before the first
hook and re-running it after each priority group. When it reports

    files were modified by this hook

it names the *hook*, never the *file*, and by the time the run ends the write may
already have been undone -- which is exactly the shape of the intermittent
failure this script was written to chase: the message appears, a re-run passes,
and the tree is clean afterwards.

prek's own `--show-diff-on-failure` provably cannot diagnose that class of
failure. It runs `git diff` once, after the whole run, so a write-then-restore
prints nothing. (Confirmed empirically: a failing run showed an empty diff.)

This script watches while the run happens, so a transient write is caught in the
act, with a filename, a timestamp, and the processes that were alive at that
instant.

WHAT IT WATCHES
---------------
Two independent signals, because they catch different things:

1. CONTENT drift -- replays the exact command prek uses to decide the question
   (`git diff --no-ext-diff --no-textconv --ignore-submodules`, index vs
   worktree) and logs every transition of its output. This is ground truth for
   the failure message. Note that `--ignore-submodules` means the `platform/`
   submodule is invisible to prek and therefore invisible here too, by design.

2. WRITE activity -- an `lstat` sweep over every tracked path, logging any
   mtime/size/mode change even when the content ends up identical. A
   write-then-restore faster than the content poll still shows up here, and it
   names the file.

Both are interleaved with the child's own output in one timestamped log, so a
drift event can be attributed to the hook that was running when it happened.

HOW TO READ THE LOG
-------------------
Every line is `<ISO timestamp> <KIND> <text>`:

    INFO   setup, teardown, and the closing summary
    OUT    a line of the watched command's own output (prek's hook results)
    DIFF   `git diff` output changed -- the content signal; the following lines
           give `--name-status`, the live processes, and the path of a saved
           `.patch` snapshot
    STAT   tracked paths whose mtime/size/mode changed since the last sweep
    BEAT   liveness heartbeat, so a silent log is distinguishable from a dead one

To attribute a DIFF event, scroll UP to the nearest preceding OUT line: that is
the last hook prek announced before the write.

STAT noise is expected and is not by itself a finding -- editors, `cargo fmt`
rewriting a file to identical bytes, and the watcher's own `git diff` touching
nothing all coexist. A STAT entry matters when it lands next to a DIFF entry, or
when it names a file no hook in the run should be writing.

COST
====
Roughly 15% of one core on this repository: a `git diff` every 200 ms plus an
`lstat` sweep of ~10k tracked paths every second. That is fine for an on-demand
diagnostic run and is why this is NOT wired into any default path.

PASSIVITY
---------
The observer must not perturb the run it is diagnosing. Every git read here goes
through a private copy of the index (`GIT_INDEX_FILE`), because `git diff`
refreshes and rewrites the index as a side effect of its stat comparison and
`--no-optional-locks` does *not* suppress that for `diff`. See `_IndexMirror` for
the measurement and for what the copy's freshness costs.

EXIT CODE
---------
The watched command's exit status is passed through, so `just prek-watched` fails
exactly when `just prek` would. A signal-killed child is translated to the
conventional `128 + signal` (SIGTERM -> 143) rather than passed through as the
negative number `subprocess` reports. Whether drift was observed is reported in
the summary, not in the exit status -- a clean run that still recorded a
transient write is a *useful* result, not a failure.
"""

from __future__ import annotations

import argparse
import os
import shlex
import shutil
import subprocess
import sys
import threading
import time
from datetime import datetime
from pathlib import Path

#: The command prek runs to decide whether a hook modified tracked files.
#: Keep the diff flags identical to prek's own invocation; any extra one makes
#: this observer answer a slightly different question than the thing it is
#: observing. `--binary` is appended only for the saved patch snapshots, never
#: for the comparison, so a binary file's drift is still detected but the patch
#: is reconstructible.
#:
#: `--no-optional-locks` is kept because it is free and it *is* honoured by the
#: commands that implement it, but it is NOT what keeps this observer from
#: perturbing the run -- see `_IndexMirror`. Measured on git 2.53.0 against this
#: repository, from a stat-stale index, counting rewrites of the real index file:
#:
#:     git status                        5/5     git status --no-optional-locks  0/5
#:     git diff                          2/5     git diff --no-optional-locks    1/5
#:                                               git diff GIT_OPTIONAL_LOCKS=0   1/5
#:
#: The `status` contrast shows the measurement is sound; `diff` simply does not
#: implement the flag. It refreshes and rewrites the index as a side effect of
#: its stat comparison regardless, and at 5 Hz that would race prek's own git
#: operations -- an observer that perturbs the run it is diagnosing is worse than
#: no observer.
#:
#: https://git-scm.com/docs/git#Documentation/git.txt---no-optional-locks
DIFF_COMMAND = (
    "git",
    "--no-optional-locks",
    "diff",
    "--no-ext-diff",
    "--no-textconv",
    "--ignore-submodules",
)

#: Substrings that select interesting lines out of a process listing. Broad on
#: purpose: the point is to name whatever was running at the moment of a write,
#: and a missing candidate is worse than a few extra lines.
PROCESS_FILTERS = (
    "addlicense",
    "cargo",
    "cspell",
    "eslint",
    "just",
    "markdownlint",
    "node",
    "prek",
    "prettier",
    "prek-",
    "python3",
    "rustc",
    "rustfmt",
    "shfmt",
    "taplo",
    "yarn",
)

MAX_PROCESS_LINES = 60
MAX_STAT_LINES = 200

#: Process-listing invocations, tried in order until one succeeds.
#:
#: There is no single `ps` spelling that every implementation accepts, and the
#: watcher runs wherever `just prek-watched` runs -- macOS *and* Linux.
#:
#: * The first form is the UNIX/POSIX one: `-e` (all processes) plus `-o` with
#:   the standard `args` keyword. procps-ng (Linux) documents it, and BSD `ps`
#:   (macOS) accepts it too -- verified byte-identical to the second form here.
#: * The second is the BSD spelling this script used exclusively. procps-ng
#:   parses `-axo` in UNIX mode, where `x` is not a valid option letter, so it
#:   can exit non-zero with `error: unsupported option`. It is kept as a
#:   fallback for a `ps` that rejects `-e` instead (busybox-style builds).
#: * The third is for Windows. The `ps` a developer has there is msys2's, via
#:   Git for Windows, and it implements neither `-o` nor `-x`: both of the
#:   forms above exit 1 with `ps: unknown option`. `-ef` is what it does
#:   support, and its header carries PID and PPID, which is what the drift
#:   record needs. Before this the watcher reported `<process listing
#:   unavailable>` on every Windows run — the field it exists to capture,
#:   blank, on the platform the dev environment had just been migrated to.
#:
#: https://man7.org/linux/man-pages/man1/ps.1.html
#: https://pubs.opengroup.org/onlinepubs/9699919799/utilities/ps.html
PS_COMMANDS: tuple[tuple[str, ...], ...] = (
    ("ps", "-eo", "pid,ppid,etime,args"),
    ("ps", "-axo", "pid,ppid,etime,command"),
    ("ps", "-ef"),
)


def repository_root() -> Path:
    """Locate the repository this script lives in, without trusting the cwd."""

    return Path(__file__).resolve().parent.parent


def git_env() -> dict[str, str]:
    """Environment with every `GIT_*` variable scrubbed.

    The same hazard `scripts/hook_test_env.py` exists for: an inherited
    `GIT_DIR`/`GIT_WORK_TREE` would silently point this observer at a different
    repository than the one being watched, and the log would look clean while the
    real tree drifted.
    """

    return {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}


def exit_status(returncode: int) -> int:
    """Translate a `Popen.returncode` into a shell exit status.

    `subprocess` reports a signal-killed child as the *negative* signal number,
    so passing it through unchanged made a SIGTERM'd run exit 241 (`-15 & 0xff`)
    instead of the conventional 143. `just prek-watched` must fail exactly the
    way `just prek` would, and 143 is what a shell reports for the same death.
    """

    return 128 - returncode if returncode < 0 else returncode


def _first_line(text: str) -> str:
    """The first non-empty line of ``text``, for one-line failure notes."""

    for line in (text or "").splitlines():
        if line.strip():
            return line.strip()
    return ""


def process_listing(commands: tuple[tuple[str, ...], ...] = PS_COMMANDS) -> str:
    """Best-effort snapshot of the interesting live processes.

    Degrades to a visible note rather than raising: losing the process list must
    not cost us the drift record it annotates. But it degrades *loudly*. The
    previous version only guarded against `OSError`, which covers a missing `ps`
    and nothing else: a `ps` that ran and **exited non-zero** -- procps-ng
    rejecting the BSD-only `-axo` was the case in point -- left `stdout` empty,
    and the DIFF record then said `<empty>`. That reads as "nothing interesting
    was running", which is precisely the opposite of what happened and the one
    field the watcher exists to capture.

    Each candidate must both exit 0 and produce output; a `ps` that succeeds
    with an empty listing has not answered the question either.
    """

    failures: list[str] = []
    for command in commands:
        spelling = " ".join(command)
        try:
            completed = subprocess.run(
                list(command),
                capture_output=True,
                text=True,
                # `text=True` alone decodes with the locale encoding, which on
                # Windows is cp1252. msys2's `ps -ef` prints command lines
                # containing bytes that codec has no mapping for, and the
                # UnicodeDecodeError is raised INSIDE `run` — past the
                # `except OSError` guard, so it propagated out of a function
                # whose entire contract is that losing the listing costs a
                # note and not the record.
                encoding="utf-8",
                errors="replace",
                check=False,
            )
        except OSError as error:
            failures.append(f"{spelling}: {error}")
            continue
        if completed.returncode != 0:
            detail = _first_line(completed.stderr) or _first_line(completed.stdout)
            failures.append(f"{spelling}: exit {completed.returncode}: {detail or 'no output'}")
            continue
        if not completed.stdout.strip():
            failures.append(f"{spelling}: exit 0 but produced no listing")
            continue
        matching = [
            line
            for line in completed.stdout.splitlines()
            if any(token in line for token in PROCESS_FILTERS)
        ]
        return "\n".join(matching[:MAX_PROCESS_LINES])
    return f"<process listing unavailable: {'; '.join(failures)}>"


class DriftLog:
    """Line-buffered, thread-safe log shared by the reader and watcher threads."""

    def __init__(self, path: Path) -> None:
        self.path = path
        self._handle = path.open("w", encoding="utf-8", buffering=1)
        self._lock = threading.Lock()

    def write(self, kind: str, message: str) -> None:
        stamp = datetime.now().isoformat(timespec="milliseconds")
        with self._lock:
            self._handle.write(f"{stamp} {kind} {message}\n")

    def block(self, kind: str, title: str, body: str) -> None:
        """Log a multi-line payload indented under a title line."""

        indented = "\n".join(f"        {line}" for line in (body or "<empty>").splitlines())
        self.write(kind, f"{title}:\n{indented}")

    def close(self) -> None:
        with self._lock:
            self._handle.close()


class _IndexMirror:
    """A private copy of the git index for the observer to read through.

    THE PROBLEM
    -----------
    `git diff` refreshes stale stat information and writes the result back to the
    index. That is normally a kindness; here it is a hazard, because this script
    polls at 5 Hz while prek is running its own git operations against the same
    index. `--no-optional-locks` reads like the cure and is not: it is honoured
    by `git status` and not implemented for `git diff` (see `DIFF_COMMAND` for
    the measurement).

    THE FIX
    -------
    Point `GIT_INDEX_FILE` at a copy. Git then refreshes and rewrites *that*
    file, and the real index is never opened for writing at all -- which makes
    the guarantee structural rather than dependent on a flag's implementation.
    Measured on this repository: identical diff output, real index rewritten 0/5.

    The index is located with `git rev-parse --git-path index` rather than
    assumed to be `<root>/.git/index`, because `.git` is a *file* in a linked
    worktree (as it is in the checkout this was developed in) and the hardcoded
    path would not exist.

    COPY FRESHNESS
    --------------
    The index changes during a run -- a hook that stages a fix rewrites it -- and
    a mirror that never refreshed would answer a question prek stopped asking.
    So the source is stat'd before every poll and re-copied whenever it changes.
    Two consequences worth knowing:

    * The copy is never torn. Git replaces the index by writing `index.lock` and
      renaming it into place, so any snapshot is a complete previous version.
    * There is a window of at most one poll interval in which the mirror lags a
      real index write. A change staged inside that window shows up as one drift
      transition that prek would not itself report. That is the right trade: the
      transition is logged with a timestamp and a name-status, so a reader can
      recognise it, whereas never refreshing would drift arbitrarily far from
      prek's question over a fifteen-minute run.
    """

    def __init__(self, root: Path, path: Path, log: DriftLog, env: dict[str, str]) -> None:
        self.root = root
        self.path = path
        self.log = log
        self.env = env
        self.refreshes = 0
        self.source = self._locate()
        #: True when the mirror could not be established, in which case the polls
        #: fall back to the real index. Recorded rather than hidden: the run is
        #: then no longer guaranteed non-perturbing, and the reader must know.
        self.degraded = self.source is None
        self._fingerprint: tuple[int, int, int] | None = None
        if self.degraded:
            self.log.write(
                "INFO",
                "could not locate the git index; polls will read the REAL index and "
                "may rewrite it -- this observer is no longer guaranteed to be passive",
            )
        else:
            self.refresh()

    def _locate(self) -> Path | None:
        completed = subprocess.run(
            ["git", "--no-optional-locks", "rev-parse", "--git-path", "index"],
            cwd=self.root,
            capture_output=True,
            text=True,
            env=self.env,
            check=False,
        )
        if completed.returncode != 0:
            return None
        candidate = Path(completed.stdout.strip())
        if not candidate:
            return None
        if not candidate.is_absolute():
            candidate = self.root / candidate
        return candidate if candidate.is_file() else None

    def refresh(self) -> None:
        """Re-copy the index if it has changed since the last copy."""

        if self.source is None:
            return
        try:
            status = self.source.stat()
        except OSError:
            return
        fingerprint = (status.st_mtime_ns, status.st_size, status.st_ino)
        if fingerprint == self._fingerprint and self.path.exists():
            return
        staging = self.path.with_suffix(self.path.suffix + ".partial")
        try:
            shutil.copy2(self.source, staging)
            # Rename, so git never opens a half-written mirror.
            staging.replace(self.path)
        except OSError as error:
            if not self.degraded:
                self.degraded = True
                self.log.write(
                    "INFO",
                    f"could not mirror the git index ({error}); polls will read the REAL "
                    "index and may rewrite it",
                )
            return
        self.degraded = False
        self._fingerprint = fingerprint
        self.refreshes += 1

    def environment(self) -> dict[str, str]:
        """The env to run a git read through: scrubbed, plus the mirror."""

        if self.degraded:
            return self.env
        return {**self.env, "GIT_INDEX_FILE": str(self.path)}


class TrackedTreeWatcher(threading.Thread):
    """Poll `git diff` and `lstat` the tracked set until asked to stop."""

    def __init__(
        self,
        root: Path,
        log: DriftLog,
        *,
        poll_interval: float,
        sweep_interval: float,
        heartbeat_interval: float,
    ) -> None:
        super().__init__(name="tracked-tree-watcher", daemon=True)
        self.root = root
        self.log = log
        self.poll_interval = poll_interval
        self.sweep_interval = sweep_interval
        self.heartbeat_interval = heartbeat_interval
        self.env = git_env()
        # Every git read this class performs goes through a private copy of the
        # index, so that the 5 Hz poll cannot write to the repository it watches.
        self.index = _IndexMirror(root, log.path.parent / "git-index.mirror", log, self.env)
        self._stop = threading.Event()
        #: Set by `prime()`: (tracked paths, baseline diff, baseline stat sweep).
        self._baseline: tuple[list[str], bytes, dict[str, tuple[int, int, int]]] | None = None

        #: Findings, for the closing summary.
        self.drift_events = 0
        self.touched_paths: dict[str, int] = {}
        self.saved_patches: list[Path] = []
        self.baseline_dirty = False

    # -- primitives ----------------------------------------------------

    def _git(self, *args: str) -> bytes:
        completed = subprocess.run(
            [*DIFF_COMMAND, *args],
            cwd=self.root,
            capture_output=True,
            env=self.index.environment(),
            check=False,
        )
        return completed.stdout

    def _diff(self) -> bytes:
        # Resync before reading, so the comparison is against the index prek is
        # using now rather than the one it was using when the run started.
        self.index.refresh()
        return self._git()

    def _diff_names(self) -> str:
        return self._git("--name-status").decode("utf-8", "replace").strip()

    def _diff_patch(self) -> bytes:
        return self._git("--binary")

    def _tracked_paths(self) -> list[str]:
        completed = subprocess.run(
            ["git", "--no-optional-locks", "ls-files", "-z"],
            cwd=self.root,
            capture_output=True,
            # `ls-files` reads the index too, and would refresh it for the same
            # reason `diff` does. Same mirror, same guarantee.
            env=self.index.environment(),
            check=False,
        )
        return [entry.decode("utf-8", "replace") for entry in completed.stdout.split(b"\0") if entry]

    def _processes(self) -> str:
        """See `process_listing`; kept as a method so the call site reads the same."""

        return process_listing()

    @staticmethod
    def _sweep(root: Path, paths: list[str]) -> dict[str, tuple[int, int, int]]:
        snapshot: dict[str, tuple[int, int, int]] = {}
        for relative in paths:
            try:
                status = os.lstat(root / relative)
            except OSError:
                # Deleted or replaced between `ls-files` and now; the next sweep
                # reports it as MISSING, which is the signal we want anyway.
                continue
            snapshot[relative] = (status.st_mtime_ns, status.st_size, status.st_mode)
        return snapshot

    # -- thread body ---------------------------------------------------

    def stop(self) -> None:
        self._stop.set()

    def prime(self) -> None:
        """Capture the baseline SYNCHRONOUSLY, before the child is spawned.

        Taking the baseline inside `run()` would race the child: a hook that
        writes within the first few milliseconds would be folded into the
        baseline and never reported.
        """

        paths = self._tracked_paths()
        last_diff = self._diff()
        self.baseline_dirty = bool(last_diff)
        self.log.write("INFO", f"watching {len(paths)} tracked paths under {self.root}")
        if self.baseline_dirty:
            # Not an error: drift is measured as a *transition*, so a dirty start
            # still works. But the baseline must be on the record, otherwise a
            # reader cannot tell a pre-existing edit from something a hook did.
            self.log.write(
                "INFO",
                f"the tree is ALREADY DIRTY at start ({len(last_diff)} bytes of diff); "
                "drift below is relative to this baseline, and prek's own "
                "modified-files detection may be confused by it -- prefer a clean tree",
            )
            self.log.block("INFO", "baseline name-status", self._diff_names())
        else:
            self.log.write("INFO", "initial diff is empty (clean tree)")

        last_stat = self._sweep(self.root, paths)
        self.log.write("INFO", f"initial stat sweep covered {len(last_stat)} paths")
        self._baseline = (paths, last_diff, last_stat)

    def run(self) -> None:
        if self._baseline is None:  # pragma: no cover - defensive
            self.prime()
        assert self._baseline is not None
        paths, last_diff, last_stat = self._baseline

        now = time.monotonic()
        next_sweep = now + self.sweep_interval
        next_beat = now + self.heartbeat_interval

        while not self._stop.is_set():
            current = self._diff()
            if current != last_diff:
                self.drift_events += 1
                self.log.write(
                    "DIFF",
                    f"tracked content drift #{self.drift_events}: "
                    f"{len(last_diff)} -> {len(current)} bytes",
                )
                self.log.block("DIFF", "name-status", self._diff_names())
                self.log.block("DIFF", "processes", self._processes())
                snapshot = self.log.path.parent / f"drift-{self.drift_events:03d}.patch"
                snapshot.write_bytes(self._diff_patch())
                self.log.write("DIFF", f"full patch saved to {snapshot}")
                self.saved_patches.append(snapshot)
                last_diff = current

            now = time.monotonic()
            if now >= next_sweep:
                current_stat = self._sweep(self.root, paths)
                self._report_sweep(last_stat, current_stat)
                last_stat = current_stat
                next_sweep = time.monotonic() + self.sweep_interval

            if now >= next_beat:
                self.log.write("BEAT", f"alive; diff={len(last_diff)} bytes")
                next_beat = now + self.heartbeat_interval

            self._stop.wait(self.poll_interval)

        self.log.write("INFO", "watcher stopped")

    def _report_sweep(
        self,
        previous: dict[str, tuple[int, int, int]],
        current: dict[str, tuple[int, int, int]],
    ) -> None:
        changed: list[tuple[str, str]] = []
        for relative, stats in current.items():
            before = previous.get(relative)
            if before is None:
                changed.append((relative, "NEW"))
            elif before != stats:
                parts = []
                if before[0] != stats[0]:
                    parts.append("mtime")
                if before[1] != stats[1]:
                    parts.append(f"size {before[1]}->{stats[1]}")
                if before[2] != stats[2]:
                    parts.append(f"mode {oct(before[2])}->{oct(stats[2])}")
                changed.append((relative, ",".join(parts)))
        missing = [relative for relative in previous if relative not in current]
        if not changed and not missing:
            return

        self.log.write("STAT", f"{len(changed)} touched, {len(missing)} missing")
        for relative, description in changed[:MAX_STAT_LINES]:
            self.log.write("STAT", f"    {relative} {description}")
        if len(changed) > MAX_STAT_LINES:
            self.log.write("STAT", f"    ... {len(changed) - MAX_STAT_LINES} more not shown")
        for relative in missing[:MAX_STAT_LINES]:
            self.log.write("STAT", f"    MISSING {relative}")

        # Count every path, including the ones the log truncated, so the closing
        # summary's "most frequently touched" ranking stays honest on a noisy run.
        for relative, _ in changed:
            self.touched_paths[relative] = self.touched_paths.get(relative, 0) + 1


def default_log_directory(root: Path) -> Path:
    """`target/` is gitignored, so a diagnostic run never dirties the tree."""

    return root / "target" / "prek-watch" / datetime.now().strftime("%Y%m%dT%H%M%S")


def parse_arguments(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="watch-tracked-file-drift.py",
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--log-dir",
        type=Path,
        default=None,
        help="directory for watch.log and drift-*.patch (default: target/prek-watch/<timestamp>)",
    )
    parser.add_argument(
        "--poll-interval",
        type=float,
        default=0.2,
        help="seconds between `git diff` polls (default: %(default)s)",
    )
    parser.add_argument(
        "--sweep-interval",
        type=float,
        default=1.0,
        help="seconds between lstat sweeps of the tracked set (default: %(default)s)",
    )
    parser.add_argument(
        "--heartbeat-interval",
        type=float,
        default=60.0,
        help="seconds between liveness heartbeats (default: %(default)s)",
    )
    parser.add_argument(
        "command",
        nargs=argparse.REMAINDER,
        help="the command to run under the watcher, e.g. -- prek run --all-files",
    )
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    arguments = parse_arguments(argv)
    # `argparse.REMAINDER` keeps the separating `--`. Drop only that first one:
    # any later `--` belongs to the watched command and must survive.
    command = list(arguments.command)
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        print(
            "error: no command given; try `-- prek run --all-files`",
            file=sys.stderr,
        )
        return 2

    root = repository_root()
    log_dir = arguments.log_dir or default_log_directory(root)
    log_dir.mkdir(parents=True, exist_ok=True)
    log = DriftLog(log_dir / "watch.log")

    log.write("INFO", f"command: {shlex.join(command)}")
    log.write("INFO", f"log directory: {log_dir}")
    print(f"watching tracked-file drift; log: {log_dir / 'watch.log'}", file=sys.stderr)

    watcher = TrackedTreeWatcher(
        root,
        log,
        poll_interval=arguments.poll_interval,
        sweep_interval=arguments.sweep_interval,
        heartbeat_interval=arguments.heartbeat_interval,
    )
    # Baseline first, then the thread, then the child: a write in the child's
    # first milliseconds must not be mistaken for the starting state.
    watcher.prime()
    watcher.start()

    started = time.monotonic()
    try:
        # Merge stderr into stdout so hook output and hook errors keep their
        # relative order; that ordering is what attributes a DIFF to a hook.
        child = subprocess.Popen(
            command,
            cwd=root,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            bufsize=1,
        )
    except OSError as error:
        watcher.stop()
        watcher.join(timeout=5)
        log.write("INFO", f"failed to start the command: {error}")
        log.close()
        print(f"error: could not run {command[0]!r}: {error}", file=sys.stderr)
        return 127

    try:
        # `stdout=PIPE` guarantees this, but be explicit rather than assert:
        # assertions vanish under `python3 -O`.
        if child.stdout is not None:
            for raw_line in child.stdout:
                line = raw_line.rstrip("\n")
                log.write("OUT", line)
                print(line, flush=True)
        exit_code = exit_status(child.wait())
    except KeyboardInterrupt:
        log.write("INFO", "interrupted; terminating the watched command")
        child.terminate()
        exit_code = exit_status(child.wait())
    finally:
        watcher.stop()
        watcher.join(timeout=10)

    elapsed = time.monotonic() - started
    summarize(log, watcher, exit_code, elapsed)
    log.close()
    return exit_code


def summarize(
    log: DriftLog,
    watcher: TrackedTreeWatcher,
    exit_code: int,
    elapsed: float,
) -> None:
    """Write the closing summary to both the log and the terminal."""

    hottest = sorted(watcher.touched_paths.items(), key=lambda item: -item[1])[:15]
    lines = [
        f"watched command exited {exit_code} after {elapsed:.1f}s",
        f"content drift transitions observed: {watcher.drift_events}",
        f"distinct tracked paths touched (lstat): {len(watcher.touched_paths)}",
        # How often the real index moved under us; a high count on a run that
        # also shows drift is the signal that a hook was staging things.
        f"git index mirror refreshes: {watcher.index.refreshes}",
    ]
    if watcher.index.degraded:
        lines.append(
            "WARNING: the git index could not be mirrored, so the polls read the real "
            "index and may themselves have rewritten it -- treat drift below with care"
        )
    if watcher.baseline_dirty:
        lines.append("NOTE: the tree was already dirty at start; see the baseline above")
    if watcher.saved_patches:
        lines.append("saved patches: " + ", ".join(str(p.name) for p in watcher.saved_patches))
    if hottest:
        lines.append("most frequently touched paths:")
        lines.extend(f"    {count:4d}x {path}" for path, count in hottest)
    if watcher.drift_events == 0:
        lines.append(
            "no content drift: either nothing wrote to a tracked file, or the write "
            "and its undo both landed inside one poll interval -- check the STAT "
            "lines, which catch writes the content poll is too slow to see"
        )

    for line in lines:
        log.write("INFO", line)

    print("", file=sys.stderr)
    print(f"--- tracked-file drift summary ({log.path}) ---", file=sys.stderr)
    for line in lines:
        print(line, file=sys.stderr)


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
