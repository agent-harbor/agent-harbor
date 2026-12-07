#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The landing queue for ``agents``: merge registered branches, gate once, land.

The design is metacraft-dev-guidelines ``policies/agents-landing-queue.md``.
Section numbers below (§N) refer to it. In short:

* Agent sessions push their own **registered** branch (``register``). The
  registry lives in the workspace record store, ``.repro/records``, as
  ``landing/<repo>/branches/<branch>.toml``.
* One queue (``run``) collects the branches whose tip moved, checks R1–R3
  (§2), and merges up to ``batch_max`` of them onto the ``agents`` tip, one
  ``--no-ff`` merge per branch (§3.2).
* It gates the result the only faithful way: as the pre-push hook of its own
  ``git push`` of the batch tip to ``agents`` (§3.3). The hook set is the
  repository's, unchanged. In agent-harbor that is the
  ``scripts/hooks/clippy-push-gate.py`` rules of issue #688, which skip only
  when a tree's lint inputs are provably unchanged. The checkout is reused,
  so its target directory stays warm at the tip.
* The gate's push runs under a RunQuota lease (§3.3, "The gate's lease"):
  ``runquota jobserver`` reserves the gate's measured memory and hands cargo
  a jobserver of the granted width, so on a loaded host the gate waits for
  room instead of taking the host's memory. The gate's timeout and the hold
  (§3.9) start when the lease is granted, not while the gate waits for it.
* The push is never forced. It lands only if ``agents`` is still where the
  batch was merged onto, so two queue instances can never land a tree no
  gate saw (§3.4). A lost race is retried, not bounced.
* A red batch is attributed by diagnostics, or landed one candidate at a
  time (§3.5). Whatever cannot land is **bounced** to the session that wrote
  it: a record in the store plus a message (§5).

Everything durable lives either in git or in the store. The local state file
only carries what lets a restarted queue finish or abandon the batch it had
in flight, and the arrival order of candidates.

Usage::

    land_queue.py register --branch B --session HOST:WINDOW@MANAGER [--store DIR]
    land_queue.py close --branch B [--store DIR]
    land_queue.py status [--branch B] [--store DIR]
    land_queue.py run --checkout DIR --store DIR [--once] [--no-hold] [--no-gate-lease] [options]
    land_queue.py pre-push-check            # from the pre-push hook (prek)

The module is also a library: ``Queue`` takes a ``Config`` and has no global
state, so tests and other tools drive it directly.
"""

from __future__ import annotations

import argparse
import base64
import dataclasses
import datetime as _dt
import hashlib
import json
import os
import re
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import urllib.error
import urllib.request
from contextlib import contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable, Iterable, Iterator, Sequence

try:  # POSIX only; on Windows (the clippy gate loads this module there) the store is not locked
    import fcntl
except ImportError:  # pragma: no cover - exercised on Windows only
    fcntl = None  # type: ignore[assignment]

#: The branch the queue lands on, and the only push destination the
#: whole-workspace gate still runs for on a session's host (§1).
TARGET = "agents"
REPO = "agent-harbor"

# -- reasons a snapshot bounces (§5) -------------------------------------------
CONFLICT = "conflict"
RED = "red"
GATE_TIMEOUT = "gate-timeout"
UNPUBLISHED_PIN = "unpublished-pin"
#: The snapshot adds a database migration whose version is not after the
#: highest one the target already has (issue 2026-11-30, back-dated migration).
MIGRATION_ORDER = "migration-order"
R1 = "R1"
R2 = "R2"
R3 = "R3"

_ZERO_OID = re.compile(r"^0+$")

# -- the gate's RunQuota lease (§3.3, "The gate's lease") ----------------------
#: The memory the gate reserves. On nixos-ci-bare-004 (2026-11-27) the
#: whole-workspace gate peaked at 11-14 GB: 11.7 GB at 32 cargo jobs, 11.3 GB
#: at 8 under the MemoryHigh=10G the unit had then. The reservation is the upper end, so a
#: grant means that much was free in the host's budget.
GATE_LEASE_MEMORY = "14GiB"
#: The width range the gate asks for: four slots at least, eight preferred.
#: cargo takes its parallelism from the bridge's jobserver, so the gate never
#: runs wider than it was granted; the unit's CARGO_BUILD_JOBS (4 since
#: 2026-12-04) bounds only a gate that runs without a lease. The
#: floor keeps a granted gate inside its timeout: the 45 minutes were measured
#: at eight jobs, and a whole-workspace lint at one would overrun them.
GATE_LEASE_WIDTH = "4:8"
#: The stats key the daemon learns the gate's footprint under.
GATE_LEASE_STATS_KEY = "agent-harbor/land-queue-gate"

#: What the bridge prints when the daemon cannot grant the request at all (one
#: larger than the host's budget, or denied after a reload): the only exit
#: the queue answers by gating without a lease. Any other exit without a
#: marker (a flag the bridge rejects, RUNQUOTA_STRICT's refusal) is the queue's
#: own error (§3.5), never a silent unleased gate.
_GATE_LEASE_REFUSAL = "no lease at width"

#: The command the bridge launches in place of the push. The bridge starts
#: its command only once the lease is granted, so this is the moment of the
#: grant: it writes the marker, waits for the queue to answer with
#: ``<marker>.go`` (the queue takes its hold first, so the hold is in place
#: before the push's hooks run, as it was before the lease), then ``exec``s
#: the push. The marker reads ``leased`` when the bridge set up a jobserver
#: (``RUNQUOTA_JOBSERVER_FIFO``), ``unleased`` when it ran its command
#: unchanged because no daemon could be used (none listening, or EACCES from
#: a process that predates the ``runquota`` group), followed by the process
#: group the push runs in. The bridge gives its command a group of its own,
#: so the queue's kill of its own group does not reach the push; the queue
#: kills this one too. The wait is bounded: a queue that stopped answering
#: has its gate's process groups killed anyway.
_GATE_LEASE_MARK = (
    "import os, sys, time\n"
    "with open(sys.argv[1], 'w', encoding='utf-8') as f:\n"
    "    f.write(('leased' if os.environ.get('RUNQUOTA_JOBSERVER_FIFO') else 'unleased') + ' ' + str(os.getpgrp()))\n"
    "deadline = time.monotonic() + 600\n"
    "while not os.path.exists(sys.argv[1] + '.go'):\n"
    "    if time.monotonic() > deadline:\n"
    "        sys.exit('land-queue: the queue did not acknowledge the gate lease within 600 s')\n"
    "    time.sleep(0.05)\n"
    "os.execvp(sys.argv[2], sys.argv[2:])\n"
)


def gate_lease_prefix(runquota: str = "runquota", memory: str = GATE_LEASE_MEMORY,
                      width: str = GATE_LEASE_WIDTH) -> list[str] | None:
    """The bridge's argv up to its ``--``, or None when no usable ``runquota`` is found.

    The probe asks for the verb, not the binary (reprobuild
    ``docs/user-guide/runquota-in-justfiles.md``): a ``runquota`` that
    predates ``jobserver`` prints its usage and exits 0 for any word, so only
    the verb's own "missing command" message shows that the verb exists. The
    probe passes the real flags, which the bridge parses before it looks for
    a command, so a ``--mem`` or ``--width`` it would reject raises here, at
    startup, instead of failing every gate. The probe takes no lease.
    """

    flags = ["--width", width, "--mem", memory, "--stats-key", GATE_LEASE_STATS_KEY]
    try:
        probe = subprocess.run([runquota, "jobserver", *flags], capture_output=True, text=True, timeout=30, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return None
    said = (probe.stdout + probe.stderr).strip()
    if "runquota jobserver: missing command" in said:
        return [runquota, "jobserver", *flags, "--"]
    if said.startswith("runquota jobserver:"):
        raise LandQueueError(f"the gate's lease flags are refused: {said.splitlines()[0]}")
    return None


class LandQueueError(Exception):
    """A step that cannot go on (a git command failed, a record is malformed)."""


# ==============================================================================
# git
# ==============================================================================


def git(
    cwd: Path,
    *args: str,
    check: bool = True,
    timeout: float = 120,
    env: dict[str, str] | None = None,
    input_text: str | None = None,
) -> subprocess.CompletedProcess[str]:
    """Runs git in ``cwd``. Raises ``LandQueueError`` on failure when ``check``."""

    try:
        result = subprocess.run(
            ["git", *args],
            cwd=cwd,
            capture_output=True,
            text=True,
            timeout=timeout,
            env=env,
            check=False,
            input=input_text if input_text is not None else "",
        )
    except subprocess.TimeoutExpired as error:
        raise LandQueueError(f"git {' '.join(args)} timed out after {timeout:.0f} s in {cwd}") from error
    if check and result.returncode != 0:
        raise LandQueueError(
            f"git {' '.join(args)} failed ({result.returncode}) in {cwd}:\n{result.stderr.strip()}"
        )
    return result


def git_out(cwd: Path, *args: str, timeout: float = 120) -> str:
    return git(cwd, *args, timeout=timeout).stdout.strip()


def is_ancestor(cwd: Path, ancestor: str, descendant: str) -> bool:
    return git(cwd, "merge-base", "--is-ancestor", ancestor, descendant, check=False).returncode == 0


def has_commit(cwd: Path, sha: str) -> bool:
    return git(cwd, "cat-file", "-e", f"{sha}^{{commit}}", check=False).returncode == 0


def remote_heads(cwd: Path, remote: str, branches: Iterable[str], timeout: float = 120) -> dict[str, str]:
    """The current tip of each named branch on ``remote`` (absent branches are left out).

    ``git ls-remote`` matches a pattern against the END of a ref name, so
    ``agents`` would also match ``refs/heads/x/agents``; only exact names count.
    """

    names = [f"refs/heads/{b}" for b in branches]
    if not names:
        return {}
    listed = git(cwd, "ls-remote", "--", remote, *names, timeout=timeout).stdout
    wanted = set(names)
    heads: dict[str, str] = {}
    for line in listed.splitlines():
        sha, _, name = line.partition("\t")
        if name in wanted:
            heads[name.removeprefix("refs/heads/")] = sha
    return heads


# ==============================================================================
# The record store (§1, §5): registry and bounce records
# ==============================================================================


def _now() -> float:
    return time.time()


def _iso(ts: float) -> str:
    return _dt.datetime.fromtimestamp(ts, _dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _parse_iso(text: str | None) -> float | None:
    """The epoch seconds of an ``_iso`` stamp; None for a missing or malformed one."""

    if not text:
        return None
    try:
        return _dt.datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=_dt.timezone.utc).timestamp()
    except ValueError:
        return None


def _toml_value(value: object) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    # json.dumps produces a valid TOML basic string for any str (TOML basic
    # strings use the same escapes), https://toml.io/en/v1.0.0#string
    return json.dumps(str(value), ensure_ascii=False)


def dump_toml(table: dict[str, object]) -> str:
    """A flat TOML table (string, int and bool values), keys in order; ``None`` values omitted."""

    return "".join(f"{key} = {_toml_value(value)}\n" for key, value in table.items() if value is not None)


@dataclass
class Registration:
    """One registered branch (§1). ``last_landed*`` are written by the queue only."""

    repo: str
    branch: str
    session: str
    target: str = TARGET
    state: str = "active"
    registered_at: str = ""
    registered_by: str = ""
    #: The handle of the session's manager (§5.1), optional: it is sent a copy
    #: of any notice the session certainly did not get.
    manager: str = ""
    last_landed_snapshot: str | None = None
    last_landed_merge: str | None = None
    last_landed_at: str | None = None

    def to_toml(self) -> str:
        return dump_toml({"schema": "agent-harbor.landing.branch.v1", **dataclasses.asdict(self)})

    @classmethod
    def from_toml(cls, text: str) -> "Registration":
        data = tomllib.loads(text)
        data.pop("schema", None)
        known = {f.name for f in dataclasses.fields(cls)}
        try:
            return cls(**{k: v for k, v in data.items() if k in known})
        except TypeError as error:
            raise LandQueueError(f"malformed registration: {error}") from error


#: The hold refs (§3.9): ``<prefix><instance>/<started>-<expires>``, Unix seconds.
HOLD_PREFIX = "refs/landing/hold/"
#: A hold push must finish well inside the hold's 3-minute lifetime.
HOLD_PUSH_TIMEOUT_SECONDS = 30


@dataclass
class GateTime:
    """How long a landed batch took to gate (§5's landing notice)."""

    last: float  # the gate run of the push that landed
    total: float  # every gate run of the batch, lost races included
    lost: int  # pushes lost to a moved agents before it landed


def landing_message(m: Merged, tip: str, gate: GateTime | None) -> str:
    """The notice a session gets when its snapshot lands (§5)."""

    merge = m.merge[:12]
    where = f"Its merge: {merge}" + ("." if m.merge == tip else f", below the batch tip {tip[:12]}.")
    if gate is None:
        timing = "Gate: not measured (the landing was recorded after a restart)."
    elif gate.lost:
        races = "race" if gate.lost == 1 else "races"
        timing = f"Gate: {gate.last:.0f} s for the landing push, {gate.total:.0f} s in all after {gate.lost} lost {races}."
    else:
        timing = f"Gate: {gate.last:.0f} s for the landing push."
    # One line: a multi-line text pasted into a Claude Code composer was
    # left there unsubmitted three times (2026-11-27/29/30, see _send).
    return " ".join((
        f"landing queue: {m.candidate.branch} @ {m.candidate.sha[:12]} landed on {TARGET} in {tip[:12]}.",
        where,
        timing,
        f"Before your next push, merge origin/{TARGET} into your branch: the next snapshot must contain {merge} (R2).",
    ))


@dataclass
class Bounce:
    """Why a snapshot did not land (§5)."""

    branch: str
    snapshot: str
    reason: str
    detail: str
    tried_against: str
    session: str = ""
    log: str | None = None
    at: str = ""
    manager: str = ""

    def to_toml(self) -> str:
        return dump_toml({"schema": "agent-harbor.landing.bounce.v1", **dataclasses.asdict(self)})

    def message(self) -> str:
        """The whole notice: what happened, the diagnostics, what to do, and the gate log."""

        head, advice = self._head_and_advice()
        detail = "" if self.reason == MIGRATION_ORDER else self.detail.strip()  # already the advice
        return "\n".join(part for part in (head, detail, advice, f"Gate log: {self.log}" if self.log else "") if part)

    def summary(self) -> str:
        """The notice's one line (§5.1): what happened and what to do; :meth:`message` is in the file it names."""

        return " ".join(part for part in self._head_and_advice() if part)

    def _head_and_advice(self) -> tuple[str, str]:
        head = (
            f"landing queue: {self.branch} @ {self.snapshot[:12]} did not land on {TARGET} "
            f"(tried against {self.tried_against[:12]}): {self.reason}."
        )
        advice = {
            CONFLICT: f"Merge origin/{TARGET} into your branch, resolve, and push again.",
            R2: f"Merge origin/{TARGET} into your branch (it must contain your last landing), then push again.",
            R3: f"Merge a recent origin/{TARGET} into your branch, then push again.",
            R1: "Registered branches only fast-forward: do not rebase or force-push. Push a descendant.",
            RED: "Fix the failure on your branch and push again.",
            GATE_TIMEOUT: "The gate did not finish twice; check the log, then push again.",
            UNPUBLISHED_PIN: "Push the submodule commit your branch pins, then push your branch again.",
            # The detail is one line that names the version to move past; the
            # one-line notice must carry it, so it is the advice itself.
            MIGRATION_ORDER: f"{self.detail.strip()} Then push again.",
        }.get(self.reason, "")
        return head, advice


def _branch_file(branch: str) -> str:
    # A branch name may contain `/`; keep it as a path so names stay readable.
    if branch.startswith("/") or ".." in branch.split("/"):
        raise LandQueueError(f"not a branch name: {branch!r}")
    return f"{branch}.toml"


class Store:
    """The record store checkout (``.repro/records``) and its compare-and-swap writes.

    Every write is fetch, apply, commit, push; a rejected push drops the local
    commit, re-fetches and re-applies, so concurrent writers (managers
    registering branches, the queue, reprobuild's lock publication) never
    overwrite each other. Reads use the checkout as it is; ``refresh`` fetches.
    """

    def __init__(self, path: Path, repo: str = REPO, remote: str = "origin", attempts: int = 6) -> None:
        self.path = path
        self.repo = repo
        self.remote = remote
        self.attempts = attempts

    @property
    def root(self) -> Path:
        return self.path / "landing" / self.repo

    def branch(self) -> str:
        return git_out(self.path, "symbolic-ref", "--short", "HEAD")

    #: How long a writer waits for another one in the same checkout.
    LOCK_TIMEOUT_SECONDS = 300.0

    @contextmanager
    def locked(self) -> Iterator[None]:
        """Serialises this module's fetch-rebase-commit-push cycles in one store checkout.

        Several processes share a checkout (a workspace's sessions registering
        branches, ``land-status``, the queue): two overlapping ``git pull`` runs
        left two entries in FETCH_HEAD and failed with "Cannot rebase onto
        multiple branches" (BPP drivers, 2026-11-25, 35 times in 15 rounds),
        and two writers would rebase or reset one work tree under each other.
        The lock is an ``flock`` on a file in the checkout's git directory, so
        it is released when its holder dies. Reprobuild's own writes to the
        store do not take it; ``_sync`` does not read FETCH_HEAD, so they cannot
        break it that way.
        """

        if fcntl is None:
            yield
            return
        path = Path(git_out(self.path, "rev-parse", "--path-format=absolute", "--git-path", "land-queue-store.lock"))
        with open(path, "a", encoding="utf-8") as handle:
            deadline = time.monotonic() + self.LOCK_TIMEOUT_SECONDS
            while True:
                try:
                    fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    if time.monotonic() >= deadline:
                        raise LandQueueError(
                            f"another writer has held the record store at {self.path} for over "
                            f"{self.LOCK_TIMEOUT_SECONDS:.0f} s ({path})"
                        ) from None
                    time.sleep(0.1)
            try:
                yield
            finally:
                fcntl.flock(handle, fcntl.LOCK_UN)

    def _sync(self, branch: str) -> None:
        """Brings the checkout to the remote's ``branch``, replaying local commits on top.

        Fetches into the remote-tracking ref by an explicit refspec and rebases
        onto that ref, never onto FETCH_HEAD (which ``git pull`` reads, and a
        concurrent fetch in the same checkout appends to).
        """

        tracking = f"refs/remotes/{self.remote}/{branch}"
        git(self.path, "fetch", "-q", self.remote, f"+refs/heads/{branch}:{tracking}")
        self._clear_drafts_in_the_way(tracking)
        git(self.path, "rebase", "-q", "--autostash", tracking)

    #: Where ``_clear_drafts_in_the_way`` keeps a draft that differs from the
    #: record that replaces it, under the checkout's git directory.
    DISPLACED_DRAFTS = "land-queue-displaced-drafts"

    def _clear_drafts_in_the_way(self, tracking: str) -> list[str]:
        """Removes untracked files that ``tracking`` is about to add, so the rebase can.

        Reprobuild's post-commit hook writes a draft lock record,
        ``locks/<project>/<repo>/<sha>.toml``, into the store untracked. When
        the commit is pushed from another host (a sibling workspace there),
        that host publishes the same record, and every later rebase here
        stops with "untracked working tree files would be overwritten"
        (ra-cli-start on nixos-ci-bare-003, 2026-11-26). A draft byte-identical
        to the published record is already present, so it is deleted and the
        rebase writes the same bytes back. One that differs is moved into the
        git directory, never deleted, and named on stderr. Returns the paths
        that differed.
        """

        added = git(self.path, "diff", "--name-only", "-z", "--no-renames", "--diff-filter=A", "HEAD", tracking).stdout
        if not added.strip("\0"):
            return []
        displaced = []
        for name in filter(None, added.split("\0")):
            draft = self.path / name
            if not draft.is_file() or draft.is_symlink():
                continue  # absent, or not a file git would write over; the rebase says so
            if git(self.path, "--literal-pathspecs", "ls-files", "--error-unmatch", "--", name,
                   check=False).returncode == 0:
                continue  # staged, not a draft
            ours = git_out(self.path, "hash-object", "--", name)
            theirs = git_out(self.path, "rev-parse", f"{tracking}:{name}")
            if ours == theirs:
                draft.unlink()
                continue
            aside = Path(git_out(self.path, "rev-parse", "--path-format=absolute", "--git-path", self.DISPLACED_DRAFTS))
            target = aside / name
            target.parent.mkdir(parents=True, exist_ok=True)
            if target.exists():
                target = target.with_name(f"{target.name}.{time.strftime('%Y%m%dT%H%M%S')}-{os.getpid()}")
            draft.rename(target)
            displaced.append(name)
            print(f"land-queue: moved the untracked {name}, which differs from the published record, to {target}",
                  file=sys.stderr)
        return displaced

    def refresh(self) -> None:
        with self.locked():
            self._sync(self.branch())

    def registrations(self) -> list[Registration]:
        base = self.root / "branches"
        if not base.is_dir():
            return []
        found = []
        for path in sorted(base.rglob("*.toml")):
            found.append(Registration.from_toml(path.read_text(encoding="utf-8")))
        return found

    def registration(self, branch: str) -> Registration | None:
        path = self.root / "branches" / _branch_file(branch)
        if not path.is_file():
            return None
        return Registration.from_toml(path.read_text(encoding="utf-8"))

    def bounce_path(self, branch: str, snapshot: str) -> Path:
        return self.root / "bounces" / branch / f"{snapshot}.toml"

    def mode(self) -> str:
        """``queue`` or ``direct`` (§4); a missing or unreadable setting is ``direct`` (fail open)."""

        path = self.root / "config.toml"
        try:
            mode = tomllib.loads(path.read_text(encoding="utf-8")).get("mode", "direct")
        except (OSError, tomllib.TOMLDecodeError):
            return "direct"
        return mode if mode in ("queue", "direct") else "direct"

    def public_history(self) -> bool:
        """Whether the target's history is public: ``public_history = true`` in ``config.toml``.

        A public repository's merge messages name no session, because a
        session's handle names internal hosts and managers; notices and bounce
        records stay private and keep it. A missing ``config.toml``, or one
        without the key, is ``false``: the private history agent-harbor has
        always had. Unlike ``mode``, this setting fails closed: a key that is
        present with any value but a TOML boolean (``"true"``, ``1``), or a
        ``config.toml`` that cannot be read or parsed (``public_history =
        True`` is not TOML), raises ``LandQueueError`` naming the key and the
        file, so a typo on a public repository stops landing instead of
        publishing session handles.
        """

        path = self.root / "config.toml"
        try:
            text = path.read_text(encoding="utf-8")
        except FileNotFoundError:
            return False
        except OSError as error:
            raise LandQueueError(f"cannot read public_history from {path}: {error}") from error
        try:
            value = tomllib.loads(text).get("public_history", False)
        except tomllib.TOMLDecodeError as error:
            raise LandQueueError(f"cannot read public_history from {path}: {error}") from error
        if not isinstance(value, bool):
            raise LandQueueError(f"public_history in {path} must be a TOML boolean (true or false), not {value!r}")
        return value

    def github_app(self) -> dict | None:
        """This repository's ``[github_app]`` setting (§6): ``app_id`` and ``installation_id``, or None.

        One App, many installations: each organisation installs the Agent
        Harbor landing-queue App on the repositories whose target branch it
        protects, and the setting names the installation covering this one.
        """

        path = self.root / "config.toml"
        try:
            app = tomllib.loads(path.read_text(encoding="utf-8")).get("github_app")
        except (OSError, tomllib.TOMLDecodeError):
            return None
        if not isinstance(app, dict) or not app.get("app_id") or not app.get("installation_id"):
            return None
        return {"app_id": str(app["app_id"]), "installation_id": str(app["installation_id"])}

    def write(self, apply: Callable[[], Sequence[Path]], message: str) -> None:
        """Runs ``apply`` (which writes files and returns their paths) and publishes them by CAS."""

        branch = self.branch()
        with self.locked():
            for attempt in range(self.attempts):
                self._sync(branch)
                paths = [str(p.relative_to(self.path)) for p in apply()]
                if not paths:
                    return
                git(self.path, "add", "--", *paths)
                if git(self.path, "diff", "--cached", "--quiet", check=False).returncode == 0:
                    return
                git(self.path, "commit", "-q", "--no-verify", "-m", message, "--", *paths)
                pushed = git(self.path, "push", "-q", "--no-verify", self.remote, f"HEAD:refs/heads/{branch}", check=False)
                if pushed.returncode == 0:
                    return
                # Someone else published first: drop ours and re-apply on theirs.
                # Safe under the lock: no other writer of this module has a
                # commit on top of ours in this checkout.
                git(self.path, "reset", "-q", "--hard", "HEAD~1")
                time.sleep(min(0.2 * 2**attempt, 5))
        raise LandQueueError(f"could not publish to the record store after {self.attempts} attempts: {message}")

    def put_registration(self, reg: Registration, message: str) -> None:
        def apply() -> list[Path]:
            path = self.root / "branches" / _branch_file(reg.branch)
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(reg.to_toml(), encoding="utf-8")
            return [path]

        self.write(apply, message)


# ==============================================================================
# Session side: register, close, status, and the pre-push check (§1)
# ==============================================================================


def register(store: Store, branch: str, session: str, by: str, now: float | None = None,
             manager: str = "") -> Registration:
    """Registers ``branch`` (or re-activates it), keeping the queue's ``last_landed`` fields."""

    existing = store.registration(branch)
    reg = existing or Registration(repo=store.repo, branch=branch, session=session)
    reg.session, reg.state, reg.manager = session, "active", manager
    reg.registered_at = _iso(now if now is not None else _now())
    reg.registered_by = by
    store.put_registration(reg, f"landing: register {store.repo} {branch}")
    return reg


def close(store: Store, branch: str) -> None:
    reg = store.registration(branch)
    if reg is None:
        raise LandQueueError(f"{branch} is not registered")
    reg.state = "closed"
    store.put_registration(reg, f"landing: close {store.repo} {branch}")


def unknown_handle(ah: Sequence[str], hub: str, handle: str, timeout: float = 60) -> bool | None:
    """Whether the hub certainly does not know ``handle`` (§1): True, False, or None when it cannot say.

    Asks ``ah session show --server <hub> <handle>``, the lookup the hub's
    prompt route resolves a handle with. Only its 404 means unknown; any
    other failure (the hub down, a timeout, no ``ah``) leaves it unverified.
    """

    try:
        done = subprocess.run([*ah, "session", "show", "--server", hub, handle],
                              capture_output=True, text=True, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if done.returncode == 0:
        return False
    return True if "(HTTP 404)" in (done.stdout + done.stderr) else None


def local_tmux_window(tmux: Sequence[str], window: str, timeout: float = 10) -> bool:
    """Whether a tmux window named exactly ``window`` exists on this host, in any session."""

    try:
        listed = subprocess.run([*tmux, "list-windows", "-a", "-F", "#W"], capture_output=True, text=True,
                                timeout=timeout)
    except (OSError, subprocess.TimeoutExpired):
        return False
    return listed.returncode == 0 and window in listed.stdout.splitlines()


def _verify_handles(ah: Sequence[str], hub: str | None, handles: dict[str, str], host: str = "",
                    tmux: Sequence[str] = ("tmux",)) -> str | None:
    """Checks a registration's handles with the hub: a refusal to print, or None.

    Refuses when no hub is named: the check would silently not run
    (2026-11-25: hook-installer registered with no ``--hub``, and every
    notice 404'd). Warns on stderr and lets the registration through when
    the hub cannot answer, so a registration never depends on the hub being
    up. A handle
    the hub answers 404 for is refused, since its notices would go nowhere,
    except one that names a tmux window on this host (``host``): most fleet
    sessions run in tmux with no hub session behind them (2026-11-24), and
    the queue's ``--remote-notify`` route reaches such a window by its
    handle. That one registers with a warning saying so.
    """

    if not hub:
        return ("no --hub (or $AH_LANDING_HUB) names the fleet hub, so the handles cannot be checked. "
                "Pass --hub <the hub's ah server-catalog name> (the fleet's is macbook-2012), "
                "or --unverified to register without the check.")
    for what, handle in handles.items():
        if not handle:
            continue
        unknown = unknown_handle(ah, hub, handle.split()[0])
        if unknown is None:
            print(f"land-queue: {what} {handle} not verified: the hub {hub} did not answer", file=sys.stderr)
        elif unknown:
            qualifier, _, window = handle.split()[0].partition(":")
            if host and window and _same_host(qualifier, host) and local_tmux_window(tmux, window):
                print(f"land-queue: the hub {hub} knows no session {handle.split()[0]} (the {what}); it is a tmux "
                      f"window on this host, so the queue's notices reach it only through its --remote-notify "
                      f"route (fleet-campaign send), not the hub", file=sys.stderr)
                continue
            return (f"the hub {hub} knows no session {handle.split()[0]} (the {what}), so the queue's notices could "
                    f"not reach it. Give the handle `ah session show --server {hub} <handle>` finds, "
                    f"or pass --unverified to register a session that does not exist yet.")
    return None


def _default_app_key() -> Path | None:
    """systemd's LoadCredential= directory, where the unit puts the App key from the vault."""

    directory = os.environ.get("CREDENTIALS_DIRECTORY")
    key = Path(directory) / "github-app.pem" if directory else None
    return key if key and key.is_file() else None


def _is_counter(metric: str) -> bool:
    """A cumulative metric (``*_total``, with or without labels), kept across restarts."""

    return metric.split("{", 1)[0].endswith("_total")


def service_unit_of(cgroup: str) -> tuple[str, str] | None:
    """The systemd unit a process runs in, and its level, from its ``/proc/<pid>/cgroup`` text.

    The level is ``user`` for a unit of a user's service manager (its cgroup
    lies under ``user@<uid>.service``) and ``system`` otherwise: the two are
    queried differently (``systemctl --user`` against ``systemctl``), and
    asking the wrong one says ``inactive`` for a unit that runs. ``None``
    when the process is in no ``.service`` (a login session's scope).
    Format: https://www.kernel.org/doc/html/latest/admin-guide/cgroup-v2.html
    (``/proc/<pid>/cgroup``: ``0::<path>`` on the unified hierarchy).
    """

    # The unified hierarchy's line (``0::<path>``) first; on a cgroup-v1 host
    # systemd's own named hierarchy (``<n>:name=systemd:<path>``).
    paths: dict[str, str] = {}
    for line in cgroup.splitlines():
        hierarchy, _, rest = line.partition(":")
        controllers, _, path = rest.partition(":")
        if hierarchy == "0" and controllers == "":
            paths.setdefault("unified", path)
        elif controllers == "name=systemd":
            paths.setdefault("systemd", path)
    path = paths.get("unified") or paths.get("systemd")
    if not path:
        return None
    parts = [part for part in path.split("/") if part]
    # The innermost ``.service``: a unit that delegates its cgroup runs in a
    # sub-cgroup of it (``…/agent-harbor-land-queue.service/payload``). A
    # user's service manager is itself ``user@<uid>.service``, and is the
    # unit only when nothing inside it is.
    services = [index for index, part in enumerate(parts) if part.endswith(".service")]
    if not services:
        return None
    unit = parts[services[-1]]
    level = "user" if any(part.startswith("user@") and part.endswith(".service") for part in parts[: services[-1]]) else "system"
    return unit, level


def _own_service_unit() -> tuple[str, str] | None:
    """:func:`service_unit_of` for this process; ``None`` where ``/proc`` cannot tell."""

    try:
        return service_unit_of(Path("/proc/self/cgroup").read_text(encoding="utf-8"))
    except OSError:
        return None


def _died_on_this_host(holder: str | None) -> bool:
    """Whether a lease holder named ``<host>:<pid>`` ran on this host and is no longer running.

    A restarted queue need not wait out its predecessor's heartbeat (§4). The
    pid must be gone, or belong to a process that is not a landing queue (a
    reused pid). A holder on another host, or one that cannot be read, is
    left to the heartbeat.
    """

    host, _, pid = (holder or "").rpartition(":")
    if host != socket.gethostname() or not pid.isascii() or not pid.isdigit():
        return False
    try:
        os.kill(int(pid), 0)
    except ProcessLookupError:
        return True
    except (PermissionError, OverflowError, ValueError):
        return False
    cmdline = Path(f"/proc/{pid}/cmdline")
    try:
        return b"land_queue" not in cmdline.read_bytes()
    except OSError:
        return False  # no /proc (macOS): a live pid counts as the holder


def notice_operation_id(kind: str, snapshot: str, message: str) -> str:
    """A notice's stable delivery id (§5.1): the same notice always has the same id.

    The hub treats a repeated id with the same text as a retry, and answers
    409 to one with different text, so the id is bound to the text itself.
    Short prefixes keep it within the hub's 128 characters for any hash
    length: ``landing.<kind>.<snapshot[:16]>.<sha256(text)[:24]>``.
    """

    digest = hashlib.sha256(message.encode("utf-8")).hexdigest()[:24]
    return f"landing.{kind}.{snapshot[:16]}.{digest}"


def _certainly_undelivered(said: str) -> bool:
    """Whether a failed ``ah session prompt`` certainly delivered nothing (§5.1).

    True for no transport (the server's ``structured_prompt_unavailable``
    stop reason with the delivery ``rejected``), an unknown session
    (``HTTP 404``), a refused connection, and the session's machine refusing
    the prompt as busy (``origin_busy``, G1 f4: nothing was started there).
    Anything else (a conflict, an uncertain delivery, a timeout) may hide a
    delivery.
    """

    if ": structured_prompt_unavailable" in said and "delivery state rejected" in said:
        return True
    if "origin busy" in said or '"origin_busy"' in said:
        return True
    return "(HTTP 404)" in said or "Connection refused" in said


def composer_holds(screen: str, sent: str, pasted: bool = True) -> bool:
    """Whether the Claude Code composer on ``screen`` (a pane's tail) still holds ``sent`` (§5.1).

    The composer is the last prompt line (``❯``, or ``>`` in older
    versions) and the lines under it up to its lower rule or the status
    line. It holds the notice when its text contains the notice's first 40
    characters (whitespace ignored, since the composer wraps), or, unless
    ``pasted`` is False, a paste placeholder (``[Pasted text #1 +3 lines]``),
    which is how Claude Code shows a multi-line paste. An earlier copy higher up, in the transcript,
    does not count; neither does a screen with no composer drawn, as while
    a turn runs.
    """

    lines = screen.splitlines()
    prompt = _composer_line(lines)
    if prompt is None:
        return False
    box: list[str] = []
    for text in lines[prompt:]:
        bare = text.strip().strip("│").strip()
        if box and (not bare.strip("─╭╮╰╯") or bare.startswith("⏵")):
            break
        box.append(bare)
    held = "".join("".join(box).split())
    if pasted and "[Pastedtext" in held:
        return True
    needle = "".join(sent.split())[:40]
    return bool(needle) and needle in held


def _composer_line(lines: list[str]) -> int | None:
    """The index of the composer's prompt line (the last ``❯`` or ``>`` line), or None when none is drawn."""

    return next((i for i in range(len(lines) - 1, -1, -1)
                 if lines[i].lstrip(" │").startswith(("❯", "> ")) or lines[i].lstrip(" │") == ">"), None)


def transcript_shows(screen: str, sent: str) -> bool:
    """Whether ``screen`` (a pane's tail) shows ``sent`` submitted: in the transcript, not in the composer.

    The transcript is everything above the composer (:func:`composer_holds`),
    or the whole screen when no composer is drawn. It shows the notice when
    its text contains the notice's first 40 characters, whitespace ignored.
    A composer that still holds the notice means it was not submitted, even
    when an earlier copy sits above it.
    """

    needle = "".join(sent.split())[:40]
    if not needle or composer_holds(screen, sent):
        return False
    lines = screen.splitlines()
    prompt = _composer_line(lines)
    above = lines if prompt is None else lines[:prompt]
    return needle in "".join("".join(above).split())


def _same_host(qualifier: str, host: str) -> bool:
    """Whether a handle's qualifier names ``host``: case and any domain are ignored."""

    def short(name: str) -> str:
        return name.strip().lower().split(".", 1)[0]

    return bool(qualifier.strip()) and short(qualifier) == short(host)


def _default_daemon_socket() -> Path | None:
    runtime = os.environ.get("XDG_RUNTIME_DIR")
    return Path(runtime) / "agentharbor" / "daemon.sock" if runtime else None


def _same_bounce(path: Path, bounce: "Bounce") -> bool:
    """Whether ``path`` already records ``bounce``: the same reason against the same tip (§5.2)."""

    try:
        recorded = tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return False
    return recorded.get("reason") == bounce.reason and recorded.get("tried_against") == bounce.tried_against


#: Names the record store for a checkout with none above it, or ``none`` to
#: declare that it has none (its pushes are then gated as unregistered).
STORE_ENV = "AH_LANDING_STORE"


def _store_above(start: Path) -> Path | None:
    for directory in (start, *start.parents):
        for name in ("records", "manifests"):
            candidate = directory / ".repro" / name
            if (candidate / ".git").exists():
                return candidate
    return None


def find_store(start: Path, env: dict[str, str] | None = None) -> Path | None:
    """The workspace record store for a checkout at ``start``, or None.

    ``$AH_LANDING_STORE`` names it when set (``none``: there is none). Otherwise
    it is the ``.repro/records`` (else ``.repro/manifests``) checkout above
    ``start``, or above the main checkout when ``start`` is a linked worktree
    (``git worktree add`` outside the workspace has no store above it, but its
    main checkout does).
    """

    named = (os.environ if env is None else env).get(STORE_ENV, "").strip()
    if named:
        path = Path(named).expanduser()
        return path if named != "none" and (path / ".git").exists() else None
    found = _store_above(start)
    if found is not None:
        return found
    common = git(start, "rev-parse", "--path-format=absolute", "--git-common-dir", check=False, timeout=10)
    if common.returncode != 0 or not common.stdout.strip():
        return None
    return _store_above(Path(common.stdout.strip()).parent)


def missing_store(start: Path, env: dict[str, str] | None = None) -> str | None:
    """Why the push hooks cannot tell whether a branch at ``start`` is registered, or None.

    Without a store, rule 0 of the clippy gate cannot see a registration (so it
    lints the whole workspace, ~30 min) and the R1 check cannot run, both in
    silence; the gate refuses the push instead and says how to name the store.
    """

    env = os.environ if env is None else env
    named = env.get(STORE_ENV, "").strip()
    if named == "none" or find_store(start, env) is not None:
        return None
    if named:
        return f"{STORE_ENV}={named} is not a checkout of the record store (it has no .git)."
    return (
        f"No record store (.repro/records) is above {start} or its main checkout, so this push cannot\n"
        "tell whether the branch is registered with the landing queue. Unregistered, the gate would\n"
        "lint the whole workspace (~30 min) for a push the queue gates anyway. Either:\n"
        f"  {STORE_ENV}=<the workspace's .repro/records> git push ...   (register through that store)\n"
        f"  {STORE_ENV}=none git push ...   (this branch is not registered: lint the whole workspace)\n"
        "or clone the store here: git clone -b latest "
        "https://github.com/agent-harbor/agent-harbor-manifests.git .repro/records"
    )


#: The first lines of reprobuild's managed hook dispatcher (``repro hooks ensure --vcs``).
_MANAGED_HOOK_MARKER = "# reprobuild hook dispatcher"
#: A sibling checkout ``repro.nim`` imports by relative path and ``repro.lock`` does not pin.
SIBLING_REPOS = ("reprobuild-llm-agent-packages",)

#: agent-harbor's forward-only migrations, SQLite and PostgreSQL
#: (docs/Database-Migrations.md, rules 2 and 3). The hub's runner refuses a
#: pending version below an applied one as back-dated, so the queue refuses to
#: land one (issue 2026-11-30, back-dated migration).
AGENT_HARBOR_MIGRATION_DIRS = ("crates/ah-local-db/migrations", "crates/ah-local-db/migrations/postgres")
#: A migration file directly in a migration directory: ``<version>_<name>[.up|.down].sql``.
_MIGRATION_FILE = re.compile(r"([0-9]+)_[^/]*\.sql")


def migration_dirs_for(repo: str, given: Sequence[str] | None) -> tuple[str, ...]:
    """The migration directories an instance checks: those given (``''`` alone: none), else its repository's."""

    if given is not None:
        return tuple(d.strip("/") for d in given if d.strip("/"))
    return AGENT_HARBOR_MIGRATION_DIRS if repo == REPO else ()


def migration_versions(checkout: Path, rev: str, directory: str, timeout: float | None = None) -> dict[str, int]:
    """The migration files directly in ``directory`` at ``rev`` (repository-relative path -> version)."""

    listed = subprocess.run(
        ["git", "ls-tree", "-z", "--name-only", rev, "--", f"{directory}/"],
        cwd=checkout, capture_output=True, text=True, timeout=timeout, check=False,
    )
    if listed.returncode != 0:
        raise LandQueueError(f"cannot list {directory} at {rev[:12]}: {listed.stderr.strip()}")
    found: dict[str, int] = {}
    for path in filter(None, listed.stdout.split("\0")):
        match = _MIGRATION_FILE.fullmatch(path.rpartition("/")[2])
        if match:
            found[path] = int(match.group(1))
    return found


def push_setup_problems(checkout: Path) -> list[str]:
    """What a checkout lacks for its pushes to run the gate, one warning each; empty if nothing.

    A fresh ``git clone`` has only git's sample hooks, so a push from it runs
    no pre-push check at all, and says nothing (roster's b44489f034, 2026-11-26;
    only the queue's gate of the merged tree caught its clippy error). And
    ``repro.nim`` imports ``../reprobuild-llm-agent-packages``, which
    ``repro.lock`` does not pin, so without that sibling no dev shell starts.
    Not a git checkout: nothing to say.
    """

    top = git(checkout, "rev-parse", "--show-toplevel", check=False, timeout=10)
    if top.returncode != 0 or not top.stdout.strip():
        return []
    root = Path(top.stdout.strip())
    problems = []
    hook = git(root, "rev-parse", "--path-format=absolute", "--git-path", "hooks/pre-push", check=False, timeout=10)
    path = Path(hook.stdout.strip()) if hook.returncode == 0 and hook.stdout.strip() else None
    try:
        managed = path is not None and os.access(path, os.X_OK) and _MANAGED_HOOK_MARKER in path.read_text(
            encoding="utf-8", errors="replace")[:500]
    except OSError:
        managed = False
    if not managed:
        problems.append(
            f"{root} has no managed pre-push hook ({path or 'hooks/pre-push'}), so a push from it runs no "
            f"check at all. Run: repro hooks ensure --vcs {root}"
        )
    for name in SIBLING_REPOS:
        if not (root.parent / name / ".git").exists():
            problems.append(
                f"{root.parent / name} is missing: repro.nim imports it and repro.lock does not pin it, so no "
                f"dev shell starts. Create it beside {root.name} (a clone or a worktree of {name})."
            )
    return problems


def pre_push_check(env: dict[str, str], cwd: Path, repo: str = REPO) -> str | None:
    """Why this push must be refused (§1), or None. Fails open when the store is absent.

    1. In ``queue`` mode, a push to ``agents`` from a registered branch is
       refused: the queue lands it.
    2. A push of a registered branch that does not fast-forward it is refused
       (R1): the queue lands fixed snapshots, and a rewritten history would
       re-land or drop commits.
    """

    destination = env.get("PRE_COMMIT_REMOTE_BRANCH", "")
    pushed, previous = env.get("PRE_COMMIT_TO_REF", ""), env.get("PRE_COMMIT_FROM_REF", "")
    if not destination.startswith("refs/heads/") or not pushed or _ZERO_OID.match(pushed):
        return None
    store_path = find_store(cwd, env)
    if store_path is None:
        return None
    store = Store(store_path, repo)
    current = git(cwd, "symbolic-ref", "--quiet", "--short", "HEAD", check=False).stdout.strip()
    try:
        mode = store.mode()
        current_reg = store.registration(current) if current else None
        dest_reg = store.registration(destination.removeprefix("refs/heads/"))
    except LandQueueError:
        return None
    if destination == f"refs/heads/{TARGET}" and mode == "queue" and current_reg and current_reg.state == "active":
        return (
            f"{current} is registered with the landing queue, which is the only writer of {TARGET}.\n"
            f"Push your branch instead (git push origin {current}); the queue merges, gates and lands it."
        )
    if dest_reg and dest_reg.state == "active" and previous and not _ZERO_OID.match(previous):
        if has_commit(cwd, previous) and not is_ancestor(cwd, previous, pushed):
            return (
                f"{dest_reg.branch} is registered with the landing queue and only fast-forwards (rule R1):\n"
                f"{pushed[:12]} does not descend from {previous[:12]}. Do not rebase or force-push it;\n"
                f"merge instead (git merge origin/{TARGET}) and push a descendant."
            )
    return None


# ==============================================================================
# The queue's identity: a GitHub App (§6)
# ==============================================================================


def _b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


class GitHubApp:
    """Installation access tokens for the landing-queue GitHub App.

    The App is owned by the agent-harbor organisation and installable by any
    organisation; the queue holds the App's private key (from the hub's vault)
    and authenticates as one installation per repository. A token is minted
    from a short JWT signed with that key, lasts an hour, and is re-minted ten
    minutes before it expires.

    - JWT: https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-json-web-token-jwt-for-a-github-app
    - token: https://docs.github.com/en/rest/apps/apps#create-an-installation-access-token-for-an-app
    - git over HTTPS with it: https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/authenticating-as-a-github-app-installation
    """

    def __init__(
        self,
        app_id: str,
        installation_id: str,
        key_path: Path,
        repositories: Sequence[str] = (),
        api: str = "https://api.github.com",
        clock: Callable[[], float] = _now,
        timeout: float = 30,
    ) -> None:
        self.app_id, self.installation_id, self.key_path = app_id, installation_id, key_path
        self.repositories, self.api, self.clock, self.timeout = list(repositories), api.rstrip("/"), clock, timeout
        self._token: str | None = None
        self._expires = 0.0

    def jwt(self) -> str:
        """An RS256 JWT for the App: issued a minute in the past (clock drift), valid nine more."""

        now = int(self.clock())
        header = _b64url(json.dumps({"alg": "RS256", "typ": "JWT"}, separators=(",", ":")).encode())
        payload = _b64url(json.dumps({"iat": now - 60, "exp": now + 540, "iss": self.app_id}, separators=(",", ":")).encode())
        signing_input = f"{header}.{payload}".encode()
        try:
            signed = subprocess.run(
                ["openssl", "dgst", "-sha256", "-sign", str(self.key_path)],
                input=signing_input, capture_output=True, timeout=self.timeout, check=False,
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            raise LandQueueError(f"cannot sign the GitHub App JWT: {error}") from error
        if signed.returncode != 0:
            raise LandQueueError(f"cannot sign the GitHub App JWT with {self.key_path}: {signed.stderr.decode(errors='replace').strip()}")
        return f"{header}.{payload}.{_b64url(signed.stdout)}"

    def token(self) -> str:
        if self._token and self.clock() < self._expires - 600:
            return self._token
        body: dict[str, object] = {"permissions": {"contents": "write"}}
        if self.repositories:
            body["repositories"] = self.repositories  # narrowed to what the queue writes
        request = urllib.request.Request(
            f"{self.api}/app/installations/{self.installation_id}/access_tokens",
            data=json.dumps(body).encode(),
            method="POST",
            headers={
                "Accept": "application/vnd.github+json",
                "Authorization": f"Bearer {self.jwt()}",
                "X-GitHub-Api-Version": "2022-11-28",
            },
        )
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                data = json.loads(response.read())
        except urllib.error.HTTPError as error:
            raise LandQueueError(f"GitHub refused an installation token for installation {self.installation_id}: HTTP {error.code}") from error
        except (urllib.error.URLError, OSError, ValueError) as error:
            raise LandQueueError(f"cannot mint an installation token: {error}") from error
        token, expires = data.get("token"), _parse_iso(data.get("expires_at"))
        if not token or expires is None:
            raise LandQueueError("GitHub's installation-token response had no token or expiry")
        self._token, self._expires = token, expires
        return token

    def git_env(self, base: dict[str, str], remote_url: str) -> dict[str, str]:
        """``base`` plus git config that sends the token to ``remote_url`` only.

        Passed as GIT_CONFIG_COUNT/KEY/VALUE (git 2.31+, https://git-scm.com/docs/git-config#ENVIRONMENT),
        not in argv or the URL, so the token is in no process listing; the
        ``http.<url>.extraHeader`` key scopes it to this repository, so the
        hooks' other pushes (lock records to the record store) keep the host's
        own credentials.
        """

        if not remote_url.startswith("https://"):
            raise LandQueueError(f"the GitHub App pushes over HTTPS; the queue checkout's remote is {remote_url}")
        env = dict(base)
        index = int(env.get("GIT_CONFIG_COUNT", "0") or 0)
        basic = base64.b64encode(f"x-access-token:{self.token()}".encode()).decode()
        env[f"GIT_CONFIG_KEY_{index}"] = f"http.{remote_url}.extraHeader"
        env[f"GIT_CONFIG_VALUE_{index}"] = f"Authorization: Basic {basic}"
        env["GIT_CONFIG_COUNT"] = str(index + 1)
        return env


# ==============================================================================
# The queue (§3, §4)
# ==============================================================================


@dataclass
class Config:
    checkout: Path
    store: Path
    repo: str = REPO
    remote: str = "origin"
    target: str = TARGET
    batch_max: int = 4
    max_staleness: float = 24 * 3600
    #: The branch interval (§3.8): the least time between two landings of one
    #: branch. ``min_interval`` is the operator's setting and the floor the
    #: queue relaxes back to; while the queue is behind it raises the interval
    #: (to ``interval_step`` first, then doubling, up to ``interval_max``) so
    #: each branch lands larger pieces less often, and once it has caught up
    #: for ``adapt_period`` it halves it again.
    min_interval: float = 0
    interval_step: float = 15 * 60
    interval_max: float = 4 * 3600
    #: Behind: more than ``behind_depth`` ready candidates (default: one full
    #: batch, ``batch_max``) or a ready candidate older than ``behind_age``.
    #: Caught up: at most half of each.
    behind_depth: int | None = None
    behind_age: float = 60 * 60
    #: At most one raise per period, and a relax only after a period caught up.
    adapt_period: float = 15 * 60
    poll_seconds: float = 30
    git_timeout: float = 120
    gate_timeout: float = 45 * 60
    #: The lease goes stale this long after its last renewal; it is renewed at
    #: every step and every ``lease_renew_seconds`` while a gate runs.
    lease_stale_seconds: float = 15 * 60
    lease_renew_seconds: float = 5 * 60
    use_lease: bool = True
    instance: str = field(default_factory=lambda: f"{socket.gethostname()}:{os.getpid()}")
    #: The systemd unit this instance runs as and its level (``user`` or
    #: ``system``), published with the lease so ``land-status`` names the
    #: level to query on the gate host. ``None`` outside a unit.
    service_unit: tuple[str, str] | None = field(default_factory=_own_service_unit)
    state_dir: Path | None = None
    log_dir: Path | None = None
    metrics_path: Path | None = None
    #: The ``ah`` command that sends bounce and landing notices (§5.1):
    #: ``ah session prompt [--server <hub>] <handle>``. None sends none.
    ah: list[str] | None = None
    #: The ``ah`` server-catalog name of the fleet hub, for sessions on other hosts.
    hub: str | None = None
    #: This host's name, as session handles qualify it: a session whose
    #: handle names it is told through the host's own daemon (§5.1).
    #: Compared without case and without a domain (``_same_host``).
    host: str = field(default_factory=socket.gethostname)
    #: The host's daemon control socket. Only while it exists does the queue
    #: ask ``ah daemon status`` for the daemon's REST address; it never lets
    #: ``ah`` start a daemon inside the service (§5.1).
    daemon_socket: Path | None = field(default_factory=lambda: _default_daemon_socket())
    #: argv template for the tmux fallback of a session on this host:
    #: {host} {window} {session} {message}.
    notify: list[str] | None = None
    #: argv template (the same fields) for a session on another host when the
    #: hub did not deliver its notice (§5.1): ``fleet-campaign send`` reaches
    #: the handle's ``<host>:<window>`` over SSH, without the hub. None only
    #: counts the hub's failure.
    remote_notify: list[str] | None = None
    #: argv template ({host} {window}) printing the tail of a session's pane
    #: (``fleet-campaign status``), read after a notice went through ``ah``:
    #: the hub and the daemon type a prompt into the session's composer and
    #: do not confirm it was submitted (2026-11-27/29/30). For a session on
    #: another host it runs only when ``remote_notify`` is set, since it
    #: needs the same SSH. None reads nothing.
    notify_check: list[str] | None = None
    #: How long after an ``ah`` delivery the composer is read: both type asynchronously.
    notify_check_delay: float = 10
    #: argv template ({host} {window}) pressing Enter on a session's pane
    #: whose notice was left typed and not submitted in its composer
    #: (``fleet-campaign send --keys --force Enter``). A notice left there
    #: blocks the session: fleet-campaign refuses to type onto a draft, so no
    #: other note reaches it (inference-node@voice-mgr and mobile-pwa@voice-mgr
    #: on nixos-ci-bare-003, 2026-12-04, idle ~3 h). After each press the
    #: pane is read with ``notify_check``. For a session on another host it
    #: runs only when ``remote_notify`` is set. None presses nothing.
    notify_submit: list[str] | None = None
    #: How many times Enter is pressed before the notice counts as stuck (0: never).
    notify_submit_tries: int = 3
    #: How long after each press the pane is read.
    notify_submit_wait: float = 5
    #: Where a notice longer than one line is kept, named by its delivery id;
    #: the line sent names the file. Default: ``<state_dir>/notices``.
    notice_dir: Path | None = None
    #: How long one ``ah`` (or fallback) invocation may take before it counts as failed.
    notify_timeout: float = 60
    #: The handle of the session told when the queue cannot land for a reason
    #: of its own (a queue error, §3.5): its push refused by its workspace's
    #: reproducibility check, or a sibling it cannot pin. None only logs it.
    alert: str | None = None
    #: Records a lock for the checkout's HEAD (§3.4); None skips the per-merge
    #: records below a batch tip (the tip's record comes from the push).
    lock_command: list[str] | None = field(default_factory=lambda: ["repro", "workspace", "lock"])
    #: Consecutive single-candidate reds with no diagnostic in the candidate's
    #: files before the queue suspects its gate rather than the candidates.
    suspect_after: int = 2
    #: How long a suspected gate pauses landing before the next attempt.
    suspect_pause_seconds: float = 10 * 60
    #: How long to wait before each new push of a tip whose push failed for a
    #: reason the remote may get over (``transient_push_failure``): a ref the
    #: remote rejected after every hook passed, or a GitHub 5xx anywhere in the
    #: push, the hook's own record-store publication included (§3.5). One
    #: retry per entry; after the last the failure is the queue's own error.
    #: On 2026-11-25 GitHub answered 500 to two pushes 27 s apart, so a single
    #: immediate retry fell inside the same outage.
    push_retry_delays: tuple[float, ...] = (30, 60, 120, 240)
    clock: Callable[[], float] = _now
    #: Directories of forward-only database migrations, relative to the
    #: checkout (``migration_dirs_for``). A snapshot that adds one whose version
    #: is not after the highest the target already has in the same directory
    #: bounces as ``migration-order`` before any gate runs. Empty: no check.
    migration_dirs: tuple[str, ...] = ()
    #: The hold (§3.9): while a gate runs, a ref on the remote that makes the
    #: pre-push hook fail direct pushes to the target fast instead of racing.
    #: ``run --no-hold`` turns it off for a repository whose hooks read no
    #: holds, where a hold protects nothing and only costs pushes.
    hold: bool = True
    #: A hold lapses this long after its last renewal (a dead queue blocks no one).
    hold_ttl_seconds: float = 3 * 60
    hold_renew_seconds: float = 60
    #: A hold counts for at most this long; the hook enforces the same cap.
    hold_cap_seconds: float = 30 * 60
    #: After a hold reaches its cap, no new hold for this long: direct pushers' window.
    hold_gap_seconds: float = 10 * 60
    #: Environment for the gate's push and the lock command (default: inherited).
    env: dict[str, str] | None = None
    #: The RunQuota bridge the gate's push runs under (§3.3, "The gate's
    #: lease"): argv up to and including its ``--``, from
    #: ``gate_lease_prefix``. None runs the push directly; ``run`` sets it
    #: unless ``--no-gate-lease`` is given or no ``runquota`` is found.
    gate_lease: list[str] | None = None
    #: While a gate waits for its lease, how often the queue logs that it is waiting.
    gate_lease_report_seconds: float = 5 * 60
    #: The GitHub App's private key (§6). With it, and a ``[github_app]``
    #: setting in the store, the queue's push to the target authenticates as
    #: the App's installation; without, as the host's own git credentials.
    app_key: Path | None = None
    github_api: str = "https://api.github.com"

    def __post_init__(self) -> None:
        self.state_dir = self.state_dir or self.checkout.parent / ".land-queue"
        self.log_dir = self.log_dir or self.state_dir / "logs"
        self.notice_dir = self.notice_dir or self.state_dir / "notices"


@dataclass
class Candidate:
    branch: str
    sha: str
    session: str
    #: When it joined the queue: first seen, or when its branch interval ran
    #: out (§3.8), whichever is later. Arrival order and lag are read from it.
    first_seen: float
    #: The registration's manager handle, copied a notice the session missed.
    manager: str = ""

    def short(self) -> str:
        return f"{self.branch}@{self.sha[:12]}"


@dataclass
class GateResult:
    status: str  # "landed" | "red" | "lost" | "timeout" | "error" (the queue's own, §3.5)
    output: str
    log: Path | None
    #: For an "error" the queue named itself (the gate's bridge, §3.3): its
    #: codes and detail, instead of reading them from repro's refusal.
    own: tuple[list[str], str] | None = None


@dataclass
class Merged:
    candidate: Candidate
    merge: str


class Queue:
    """One instance of the landing queue. ``step`` does one collect-merge-gate-land round."""

    def __init__(self, config: Config) -> None:
        self.c = config
        self.store = Store(config.store, config.repo)
        self.c.state_dir.mkdir(parents=True, exist_ok=True)
        self.c.log_dir.mkdir(parents=True, exist_ok=True)
        self.state_path = self.c.state_dir / "state.json"
        self.state = self._load_state()
        #: Set by ``request_stop`` (SIGTERM): the queue finishes its step and exits.
        self.stopping = False
        #: The running gate's push, while a gate runs (tests stop it as systemd does).
        self.gate_process: subprocess.Popen[str] | None = None
        self.metrics: dict[str, float] = {
            "landing_gate_runs_total": 0,
            "landing_landed_total": 0,
            "landing_lost_races_total": 0,
            "landing_push_rejections_total": 0,
            "landing_notify_manager_copies_total": 0,
            "landing_lease_reclaims_total": 0,
            "landing_notify_failures_total": 0,
            # Notices fleet-campaign delivered to another host's window. The
            # name dates from when that route was the hub's fallback; it
            # now comes first (_send).
            "landing_notify_remote_fallbacks_total": 0,
            # Notices found typed and not submitted in the session's composer,
            # and still there after the queue pressed Enter on its pane.
            "landing_notify_stuck_total": 0,
            # Notices found there that the queue's Enter submitted.
            "landing_notify_stuck_submitted_total": 0,
            "landing_deferred_total": 0,
            "landing_queue_errors_total": 0,
            "landing_interval_raises_total": 0,
            "landing_interval_relaxes_total": 0,
            "landing_hold_active": 0,
            "landing_holds_total": 0,
            "landing_hold_capped_total": 0,
            # The gate's lease (§3.3): gates that ran without one (no daemon
            # usable, or the daemon refused the request), and how long the
            # last gate waited for its grant.
            "landing_gate_unleased_total": 0,
            "landing_gate_lease_refused_total": 0,
            "landing_gate_lease_wait_seconds": 0,
        }
        # Counters are cumulative across restarts (§4): the state file keeps them.
        for key, value in self.state.get("counters", {}).items():
            if _is_counter(key) and isinstance(value, (int, float)):
                self.metrics[key] = value
        self.hold_ref: str | None = None
        #: Set by ``_run_gate`` when the gate's bridge failed for a reason of its own (§3.3).
        self.gate_lease_error: str | None = None
        self.hold_base = ""
        #: The start of the current streak of holds (§3.9): holds less than a
        #: gap apart count as one, so the cap bounds back-to-back gates too.
        self.hold_started = 0.0
        self.hold_released_at: float | None = None
        self.hold_capped_at: float | None = None
        self.leftover_holds_checked = False
        self.deferred = 0
        #: Whether this step hit a queue error (§3.5); the step pauses if nothing landed.
        self.errored_this_step = False
        self.last_landed_at: float | None = None
        self.last_gate_seconds: float | None = None
        self.queue_depth = 0
        self.oldest_candidate_age = 0.0
        self.suspect = 0
        self.suspect_until = 0.0
        self.lease_sha: str | None = None
        self.lease_refusal = ""
        self.lease_renewed_at = float("-inf")
        #: When this instance started, and the depth its lease last published
        #: (``land-status`` reads both from the lease, §4).
        self.started_at = self.c.clock()
        self.published_depth: int | None = None
        self.depth_measured_at: float | None = None
        self.app: GitHubApp | None = None
        self.log: Callable[[str], None] = lambda m: print(f"land-queue: {m}", file=sys.stderr, flush=True)

    # -- local state ----------------------------------------------------------

    def _load_state(self) -> dict:
        try:
            state = json.loads(self.state_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            state = {}
        state.setdefault("seen", {})  # branch -> {"sha", "first_seen"}
        state.setdefault("handled", {})  # branch -> last snapshot landed, bounced or found already in agents
        state.setdefault("timeouts", {})  # snapshot -> gate timeouts so far
        state.setdefault("in_flight", None)
        state.setdefault("interval", None)  # the current branch interval (§3.8); None = min_interval
        state.setdefault("interval_changed_at", None)
        state.setdefault("caught_up_since", None)
        return state

    def _save_state(self) -> None:
        if hasattr(self, "metrics"):
            self.state["counters"] = {k: v for k, v in self.metrics.items() if _is_counter(k)}
        fd, tmp = tempfile.mkstemp(dir=self.c.state_dir, prefix=".state-")
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(self.state, handle, indent=1, sort_keys=True)
        os.replace(tmp, self.state_path)

    # -- small git helpers on the checkout -----------------------------------

    def _git(self, *args: str, check: bool = True, timeout: float | None = None):
        return git(self.c.checkout, *args, check=check, timeout=timeout or self.c.git_timeout)

    def _out(self, *args: str) -> str:
        return self._git(*args).stdout.strip()

    def _fetch_target(self) -> str:
        self._git("fetch", "-q", self.c.remote, f"+refs/heads/{self.c.target}:refs/remotes/{self.c.remote}/{self.c.target}")
        return self._out("rev-parse", f"refs/remotes/{self.c.remote}/{self.c.target}")

    def _remote_target(self) -> str | None:
        return remote_heads(self.c.checkout, self.c.remote, [self.c.target], self.c.git_timeout).get(self.c.target)

    def _changed_files(self, base: str, sha: str) -> set[str]:
        """Files the candidate changed since it diverged from ``base`` (gitlinks as their path)."""

        out = self._out("diff", "--name-only", "--no-renames", f"{base}...{sha}")
        return {line for line in out.splitlines() if line}

    def _gitlinks(self, commit: str) -> set[str]:
        out = self._git("ls-tree", "-r", "-z", "--full-tree", commit).stdout
        return {rec.partition("\t")[2] for rec in out.split("\0") if rec.startswith("160000 ")}

    def _clean_checkout(self, commit: str) -> None:
        """Puts the checkout at ``commit``, detached and clean, submodules at its pins.

        No ``git clean -x``: an in-tree target directory is ignored, and is
        what keeps the gate warm.
        """

        self._git("merge", "--abort", check=False)
        self._git("checkout", "-q", "--detach", "--force", commit)
        self._git("reset", "-q", "--hard", commit)
        self._git("clean", "-q", "-fd")
        if self._gitlinks(commit):
            self._git("submodule", "update", "-q", "--init", timeout=max(self.c.git_timeout, 600))

    # -- lease (§4) -----------------------------------------------------------

    @property
    def _lease_ref(self) -> str:
        return f"refs/landing/{self.c.repo}/lease"

    def release_lease(self) -> None:
        """Deletes the lease when this instance stops cleanly, so a successor takes over at once (§4).

        Compare-and-swap on the lease this instance last wrote: a lease another
        instance has taken meanwhile is left alone.
        """

        if not self.c.use_lease or not self.lease_sha:
            return
        lease = f"--force-with-lease={self._lease_ref}:{self.lease_sha}"
        try:
            pushed = git(self.c.store, "push", "-q", "--no-verify", lease, "origin", f":{self._lease_ref}",
                         check=False, timeout=self.c.git_timeout)
        except LandQueueError as error:
            self.log(f"could not release the lease: {error}")
            return
        if pushed.returncode == 0:
            self.log("released the lease")
        self.lease_sha = None

    def acquire_lease(self) -> bool:
        """Takes or renews the queue lease by compare-and-swap; False when another live instance holds it.

        The lease only avoids duplicated work: safety rests on the
        non-forced push to the target (§3.4). A holder is taken over only on
        positive proof it is gone: an expired heartbeat, or, for a holder on
        this host, its process no longer running (a restart).
        """

        if not self.c.use_lease:
            return True
        # Why the last call returned False, for the caller's log line: another
        # live holder and a failed push are different things to an operator.
        self.lease_refusal = ""
        if self.lease_sha and self.c.clock() - self.lease_renewed_at < self.c.lease_renew_seconds:
            return True  # renewed recently; no round trip
        store = self.c.store
        listed = git(store, "ls-remote", "--", "origin", self._lease_ref, timeout=self.c.git_timeout).stdout.split()
        current = listed[0] if listed else None
        if current is not None and current != self.lease_sha:
            git(store, "fetch", "-q", "origin", f"+{self._lease_ref}:{self._lease_ref}", timeout=self.c.git_timeout)
            body = git_out(store, "log", "-1", "--format=%B", current)
            fields = dict(line.split("=", 1) for line in body.splitlines() if "=" in line)
            holder, beat = fields.get("holder"), float(fields.get("heartbeat", "0") or 0)
            alive = self.c.clock() - beat < self.c.lease_stale_seconds
            gone_here = holder != self.c.instance and _died_on_this_host(holder)
            if holder != self.c.instance and alive and not gone_here:
                self.lease_refusal = f"another queue instance ({holder}) holds the lease"
                return False
            if holder != self.c.instance:
                self.metrics["landing_lease_reclaims_total"] += 1
                why = "its process on this host is gone" if gone_here else f"no heartbeat for {self.c.clock() - beat:.0f} s"
                self.log(f"taking over the lease from {holder} ({why})")
        # The lease is a commit of the empty tree whose message carries the holder.
        tree = git(store, "mktree", input_text="").stdout.strip()
        message = f"landing queue lease\n\nholder={self.c.instance}\nheartbeat={self.c.clock():.0f}\n"
        # The queue's own health, for ``land-status`` on any host (§4).
        message += f"started={self.started_at:.0f}\ndepth={self.queue_depth}\n"
        if self.depth_measured_at is not None:
            message += f"depth_at={self.depth_measured_at:.0f}\n"
        if self.c.service_unit:
            message += f"unit={self.c.service_unit[0]}\nlevel={self.c.service_unit[1]}\n"
        error = self.state.get("queue_error")
        if error:
            # One line each: the codes, and since when (§3.5).
            message += f"error={','.join(error.get('codes') or ['unknown'])}\nerror_since={float(error.get('since', 0)):.0f}\n"
        new = git(store, "commit-tree", tree, "-m", message, env={**os.environ, **_bot_identity()}).stdout.strip()
        lease = f"--force-with-lease={self._lease_ref}:{current or ''}"
        pushed = git(store, "push", "-q", "--no-verify", lease, "origin", f"{new}:{self._lease_ref}", check=False, timeout=self.c.git_timeout)
        if pushed.returncode != 0:
            self.lease_sha = None
            detail = (pushed.stderr or "").strip().splitlines()
            self.lease_refusal = (
                f"could not push the lease (git push exit {pushed.returncode}"
                + (f": {detail[-1]}" if detail else "")
                + "); another instance may have taken it"
            )
            return False
        self.lease_sha = new
        self.lease_renewed_at = self.c.clock()
        self.published_depth = self.queue_depth
        return True

    # -- collect (§3.1) and eligibility (§2) ---------------------------------

    def collect(self, base: str) -> tuple[list[Candidate], list[Bounce]]:
        """The eligible candidates in arrival order (at most ``batch_max``), and the snapshots to bounce."""

        self.store.refresh()
        regs = [r for r in self.store.registrations() if r.state == "active" and r.target == self.c.target]
        heads = remote_heads(self.c.checkout, self.c.remote, [r.branch for r in regs], self.c.git_timeout)
        now = self.c.clock()
        eligible: list[Candidate] = []
        bounces: list[Bounce] = []
        deferred = 0
        for reg in regs:
            sha = heads.get(reg.branch)
            if sha is None or sha in (reg.last_landed_snapshot, self.state["handled"].get(reg.branch)):
                continue
            if self.store.bounce_path(reg.branch, sha).exists():
                self.state["handled"][reg.branch] = sha
                continue
            seen = self.state["seen"].get(reg.branch)
            first_seen = seen["first_seen"] if seen and seen["sha"] == sha else now
            self.state["seen"][reg.branch] = {"sha": sha, "first_seen": first_seen}
            self._git("fetch", "-q", self.c.remote, f"+refs/heads/{reg.branch}:refs/landing/candidates/{reg.branch}")
            if not has_commit(self.c.checkout, sha):
                continue  # moved between ls-remote and fetch; next round
            if is_ancestor(self.c.checkout, sha, base):
                self.state["handled"][reg.branch] = sha  # already in agents: nothing to land
                continue
            cand = Candidate(reg.branch, sha, reg.session, first_seen, reg.manager)
            problem = self.eligibility(reg, sha, base) or self.migration_order(sha, base)
            if problem is not None:
                reason, detail = problem
                bounces.append(self._bounce(cand, reason, detail, base))
                continue
            # The branch interval defers, it never bounces: the snapshot (or a
            # later one) lands once the interval since the last landing is up,
            # and it queues from then, so a deferral is not counted as lag.
            landed_at = _parse_iso(reg.last_landed_at)
            cand.first_seen = max(first_seen, landed_at + self.interval) if landed_at is not None else first_seen
            if cand.first_seen > now:
                deferred += 1
                continue
            eligible.append(cand)
        eligible.sort(key=lambda c: (c.first_seen, c.branch))
        self.queue_depth = len(eligible)
        self.depth_measured_at = now
        self.deferred = deferred
        self.oldest_candidate_age = now - eligible[0].first_seen if eligible else 0.0
        self.adapt_interval()
        return eligible[: self.c.batch_max], bounces

    # -- identity (§6) ------------------------------------------------------------

    def push_env(self) -> dict[str, str] | None:
        """The gate push's environment: the App installation's token when one is configured."""

        setting = self.store.github_app()
        if setting is None or self.c.app_key is None:
            if setting is not None:
                self.log("the store names a GitHub App but the queue has no --app-key: pushing with the host's credentials")
            return self.c.env
        if self.app is None or (self.app.app_id, self.app.installation_id) != (setting["app_id"], setting["installation_id"]):
            self.app = GitHubApp(setting["app_id"], setting["installation_id"], self.c.app_key, [self.c.repo], self.c.github_api, self.c.clock)
        url = self._out("remote", "get-url", self.c.remote)
        return self.app.git_env(self.c.env if self.c.env is not None else dict(os.environ), url)

    # -- the branch interval (§3.8) ----------------------------------------------

    @property
    def interval(self) -> float:
        current = self.state.get("interval")
        return self.c.min_interval if current is None else max(float(current), self.c.min_interval)

    def adapt_interval(self) -> None:
        """Raises the branch interval while the queue is behind, relaxes it once caught up.

        Reads the depth and age ``collect`` just measured, over ready
        candidates only: raising the interval defers candidates, and counting
        those would make the raise look like more lag and feed itself.
        """

        now = self.c.clock()
        depth_limit = self.c.behind_depth if self.c.behind_depth is not None else self.c.batch_max
        behind = self.queue_depth > depth_limit or self.oldest_candidate_age > self.c.behind_age
        caught_up = self.queue_depth <= depth_limit // 2 and self.oldest_candidate_age <= self.c.behind_age / 2
        changed_at = self.state.get("interval_changed_at")
        settled = changed_at is None or now - changed_at >= self.c.adapt_period
        current = self.interval
        if not caught_up:
            self.state["caught_up_since"] = None
        if behind and settled and current < self.c.interval_max:
            raised = min(self.c.interval_max, max(current * 2, self.c.interval_step, self.c.min_interval))
            self._set_interval(raised, now, "behind", "landing_interval_raises_total")
        elif caught_up and current > self.c.min_interval:
            since = self.state.get("caught_up_since")
            if since is None:
                self.state["caught_up_since"] = now
            elif now - since >= self.c.adapt_period and settled:
                relaxed = current / 2
                if relaxed < max(self.c.interval_step, self.c.min_interval):
                    relaxed = self.c.min_interval
                self._set_interval(relaxed, now, "caught up", "landing_interval_relaxes_total")
                self.state["caught_up_since"] = now

    def _set_interval(self, value: float, now: float, why: str, counter: str) -> None:
        self.log(
            f"{why} (depth {self.queue_depth}, oldest {self.oldest_candidate_age / 60:.0f} min): "
            f"branch interval {self.interval / 60:.0f} -> {value / 60:.0f} min"
        )
        self.state["interval"] = value
        self.state["interval_changed_at"] = now
        self.metrics[counter] += 1

    def eligibility(self, reg: Registration, sha: str, base: str) -> tuple[str, str] | None:
        """(reason, detail) when the snapshot breaks R1, R2 or R3, else None."""

        previous = [p for p in (reg.last_landed_snapshot, self.state["handled"].get(reg.branch)) if p]
        for prev in previous:
            if has_commit(self.c.checkout, prev) and not is_ancestor(self.c.checkout, prev, sha):
                return R1, f"{sha[:12]} does not descend from the previous snapshot {prev[:12]} (rebased or force-pushed)."
        if reg.last_landed_merge:
            if not has_commit(self.c.checkout, reg.last_landed_merge) or not is_ancestor(
                self.c.checkout, reg.last_landed_merge, sha
            ):
                return R2, f"it does not contain {reg.last_landed_merge[:12]}, the {self.c.target} merge that landed your last snapshot."
            return None
        merge_base = self._git("merge-base", sha, base, check=False).stdout.strip()
        if not merge_base:
            return R3, f"it shares no history with {self.c.target}."
        stamp = float(self._out("log", "-1", "--format=%ct", merge_base))
        age = self.c.clock() - stamp
        if age > self.c.max_staleness:
            return R3, (
                f"its newest {self.c.target} commit ({merge_base[:12]}) is {age / 3600:.1f} h old; "
                f"a first landing needs one under {self.c.max_staleness / 3600:.0f} h."
            )
        return None

    def migration_order(self, sha: str, base: str) -> tuple[str, str] | None:
        """(reason, detail) when ``sha`` adds a migration not after the newest one ``base`` has, else None.

        A migration is added when its path is in the snapshot and not in the
        base: one the branch got from the target, or one whose comments it
        edited, is not new. Each directory is compared with itself, the way
        each backend's runner sees only its own (docs/Database-Migrations.md
        rule 3). The check is against the target the batch merges onto, which
        a session's own pin test, run against its last fetch, cannot know.
        """

        late: dict[int, list[str]] = {}
        newest_overall = 0
        for directory in self.c.migration_dirs:
            on_base = migration_versions(self.c.checkout, base, directory, self.c.git_timeout)
            if not on_base:
                continue
            newest = max(on_base.values())
            for path, version in migration_versions(self.c.checkout, sha, directory, self.c.git_timeout).items():
                if path not in on_base and version <= newest:
                    if directory not in late.setdefault(version, []):
                        late[version].append(directory)
                    newest_overall = max(newest_overall, newest)
        if not late:
            return None
        found = "; ".join(f"{v} in {' and '.join(dirs)}" for v, dirs in sorted(late.items()))
        return MIGRATION_ORDER, (
            f"it adds a migration that is not after the newest on {self.c.target} ({newest_overall}): {found}. "
            f"Back-dated, it is refused by every database that applied {newest_overall}, so rename the "
            f"migration to a version after {newest_overall}, in each of its directories."
        )

    # -- merge (§3.2) -----------------------------------------------------------

    def merge_batch(self, base: str, candidates: Sequence[Candidate]) -> tuple[list[Merged], list[Bounce]]:
        """Merges ``candidates`` onto ``base`` in order; returns what merged and what bounced."""

        self._clean_checkout(base)
        public = self.store.public_history()
        merged: list[Merged] = []
        bounces: list[Bounce] = []
        for cand in candidates:
            before = self._out("rev-parse", "HEAD")
            if is_ancestor(self.c.checkout, cand.sha, before):
                # Another instance landed it meanwhile (a merge of an ancestor
                # would make no commit, and the batch would "land" the base).
                self.state["handled"][cand.branch] = cand.sha
                continue
            # A public history gets no session handle (``Store.public_history``).
            landed_by = "Landed by the landing queue." if public else f"Landed by the landing queue for session {cand.session}."
            message = (
                f"Merge {cand.branch} ({cand.sha[:12]}) into {self.c.target}\n\n"
                f"{landed_by}\n\n"
                f"Landing-Branch: {cand.branch}\nLanding-Snapshot: {cand.sha}\n"
            )
            result = self._git("merge", "-q", "--no-ff", "--no-verify", "-m", message, cand.sha, check=False)
            if result.returncode != 0:
                conflicts = self._out("diff", "--name-only", "--diff-filter=U").splitlines()
                self._git("merge", "--abort", check=False)
                self._git("reset", "-q", "--hard", before)
                if before != base and self._merges_cleanly(base, cand.sha):
                    # It conflicts only with a candidate merged before it in
                    # this batch. A bounce would name a conflict its driver
                    # cannot reproduce by merging the target (§3.2), so it
                    # waits: the next batch tries it on the tip that results.
                    self.metrics["landing_deferred_total"] += 1
                    self.log(f"{cand.short()} conflicts only with a candidate before it in this batch "
                             f"({', '.join(conflicts) or 'no paths'}); it waits for the next batch")
                    continue
                detail = "Conflicting paths:\n" + "\n".join(f"  {p}" for p in conflicts) if conflicts else result.stderr.strip()
                bounces.append(self._bounce(cand, CONFLICT, detail, base))
                continue
            moved = sorted(self._gitlinks("HEAD") & self._changed_files(before, "HEAD"))
            if moved:
                update = self._git("submodule", "update", "-q", "--init", "--", *moved, check=False, timeout=max(self.c.git_timeout, 600))
                if update.returncode != 0:
                    self._git("reset", "-q", "--hard", before)
                    self._git("submodule", "update", "-q", "--init", "--", *moved, check=False, timeout=max(self.c.git_timeout, 600))
                    bounces.append(self._bounce(cand, UNPUBLISHED_PIN, f"Cannot check out the pin of {', '.join(moved)}:\n{update.stderr.strip()}", base))
                    continue
            merged.append(Merged(cand, self._out("rev-parse", "HEAD")))
        return merged, bounces

    def _merges_cleanly(self, base: str, sha: str) -> bool:
        """Whether ``sha`` merges onto ``base`` with no conflict, without touching the checkout.

        ``git merge-tree --write-tree`` (git 2.38+) exits 0 for a clean
        merge and 1 for a conflicted one
        (https://git-scm.com/docs/git-merge-tree). Anything else, an error
        included, counts as not clean, so the candidate bounces as before.
        """

        return self._git("merge-tree", "--write-tree", "--quiet", base, sha, check=False).returncode == 0

    # -- gate (§3.3) and land (§3.4) -------------------------------------------

    def gate_push(self, base: str, tip: str) -> GateResult:
        """Pushes ``tip`` to the target with the real pre-push hooks: the gate and the CAS in one.

        The push is not forced, so git lands it only if the target is still
        ``base``. A refusal while the target moved is a lost race, not a red.
        """

        started = time.monotonic()
        env = self.push_env()
        # The hook lets the holder's own push through its hold (§3.9).
        env = {**(env if env is not None else os.environ), "AH_LANDING_HOLD_INSTANCE": self.hold_instance}
        # A push that failed for a reason the remote may get over (a rejection
        # after every hook passed, a GitHub 5xx), while the target stayed put,
        # is pushed again after a growing pause (``push_retry_delays``, §3.5).
        # The same tip is pushed, so nothing is merged again; its hooks run
        # again, and the clippy gate reuses its pass for the same tree.
        delays = list(self.c.push_retry_delays)
        for attempt in range(1 + len(delays)):
            if attempt:
                self._pause(delays[attempt - 1], started)
                moved = self._remote_target()
                if moved is not None and moved != base:
                    self.metrics["landing_lost_races_total"] += 1
                    return GateResult("lost", output, log)
            self.metrics["landing_gate_runs_total"] += 1
            suffix = f"-retry{attempt}" if attempt else ""
            log = self.c.log_dir / f"{_dt.datetime.now(_dt.timezone.utc):%Y%m%dT%H%M%SZ}-{tip[:12]}{suffix}.log"
            try:
                # The hold is taken inside, once the gate's lease is granted:
                # a queue waiting for room on its host holds no one off.
                process, timed_out, waited = self._run_gate(base, tip, log, env, started)
            finally:
                self.release_hold()
            # Time spent waiting for the lease is not gate time (§3.3): the
            # timeout bounds a running gate, not a busy host.
            started += waited
            if self.gate_lease_error:
                self.log(self.gate_lease_error)
                return GateResult("error", log.read_text(encoding="utf-8", errors="replace"), log,
                                  own=(["gate_lease_bridge_failed"], self.gate_lease_error))
            self.last_gate_seconds = time.monotonic() - started
            output = log.read_text(encoding="utf-8", errors="replace")
            if process.returncode == 0 and not timed_out:
                return GateResult("landed", output, log)
            now = self._remote_target()
            if now == tip:
                return GateResult("landed", output, log)
            if now != base:
                self.metrics["landing_lost_races_total"] += 1
                return GateResult("lost", output, log)
            if timed_out:
                return GateResult("timeout", output, log)
            if self._stopped_during_gate():
                # systemd stops the unit, gate included (KillMode=control-group):
                # an operator's stop or restart, the watchdog, or the kernel
                # killing a process at MemoryMax (OOMPolicy=stop). The gate
                # did not finish; its hooks gave no verdict on the candidates.
                self.log(f"the gate of {tip[:12]} was ended by the queue's own stop; it is not a verdict")
                return GateResult("stopped", output, log)
            refusal = own_refusal(output)
            if refusal is None:
                return GateResult("red", output, log)
            if not transient_push_failure(refusal[0], output):
                return GateResult("error", output, log)
            self.metrics["landing_push_rejections_total"] += 1
            first = (refusal[1].splitlines() or [", ".join(refusal[0])])[0]
            if attempt < len(delays):
                self.log(f"the push of {tip[:12]} failed on the remote's side ({first}); "
                         f"pushing it again in {delays[attempt]:.0f} s")
            else:
                self.log(f"the push of {tip[:12]} failed on the remote's side ({first}); no retries left")
        return GateResult("error", output, log)

    #: How long a failed gate waits for the stop that may have ended it. systemd
    #: signals the unit's processes one after another, so the gate's hooks can
    #: die a moment before the queue's own SIGTERM arrives.
    STOP_GRACE_SECONDS = 2.0

    def _stopped_during_gate(self) -> bool:
        deadline = time.monotonic() + self.STOP_GRACE_SECONDS
        while not self.stopping and time.monotonic() < deadline:
            time.sleep(0.1)
        return self.stopping

    def request_stop(self) -> None:
        """Ends the queue after its current step (SIGTERM); a gate it ends is no verdict."""

        self.stopping = True

    def _pause(self, seconds: float, started: float) -> None:
        """Waits between two pushes of one tip, keeping the lease and the watchdog alive.

        The hold is already released, so others may push meanwhile; the caller
        checks the target afterwards. The pause counts toward the gate timeout.
        """

        end = time.monotonic() + max(0.0, min(seconds, self.c.gate_timeout - (time.monotonic() - started)))
        next_renew = time.monotonic() + self.c.lease_renew_seconds
        while time.monotonic() < end:
            if time.monotonic() >= next_renew:
                next_renew = time.monotonic() + self.c.lease_renew_seconds
                try:
                    self.acquire_lease()
                except LandQueueError as error:
                    self.log(f"lease renewal failed: {error}")
            _watchdog_ping()
            time.sleep(min(1.0, max(0.0, end - time.monotonic())))

    def _run_gate(self, base: str, tip: str, log: Path, env: dict[str, str],
                  started: float, append: bool = False) -> tuple[subprocess.Popen[str], bool, float]:
        """Runs the gate's push to completion or timeout, renewing the lease and the hold.

        With ``gate_lease`` the push runs under the RunQuota bridge, behind a
        marker command that records the grant (``_GATE_LEASE_MARK``). Until
        the marker appears the gate is waiting for room on the host: the
        timeout does not run and no hold is taken. Returns the process,
        whether it timed out, and the seconds it waited for its lease.
        """

        push = ["git", "push", "--porcelain", self.c.remote, f"{tip}:refs/heads/{self.c.target}"]
        lease = self.c.gate_lease
        marker = log.with_name(log.name + ".lease")
        go = marker.with_name(marker.name + ".go")
        if lease:
            marker.unlink(missing_ok=True)
            go.unlink(missing_ok=True)
            argv = [*lease, sys.executable, "-c", _GATE_LEASE_MARK, str(marker), *push]
        else:
            argv = push
        launched = time.monotonic()
        self.gate_lease_error = None
        with open(log, "a" if append else "w", encoding="utf-8") as handle:
            process = subprocess.Popen(
                argv,
                cwd=self.c.checkout,
                stdout=handle,
                stderr=subprocess.STDOUT,
                text=True,
                env=env,
                start_new_session=True,
            )
            self.gate_process = process
            timed_out = False
            granted: float | None = None
            next_renew = time.monotonic() + self.c.lease_renew_seconds
            next_hold = 0.0
            next_report = time.monotonic() + self.c.gate_lease_report_seconds
            while process.poll() is None:
                now = time.monotonic()
                if granted is None and (not lease or marker.exists()):
                    granted = now
                    if lease:
                        self.log(f"the gate of {tip[:12]} got its RunQuota lease after {now - launched:.0f} s")
                    self.take_hold(base)
                    next_hold = now + self.c.hold_renew_seconds
                    if lease:
                        go.write_text("go\n", encoding="utf-8")
                if granted is None:
                    if now >= next_report:
                        next_report = now + self.c.gate_lease_report_seconds
                        self.log(f"the gate of {tip[:12]} has waited {now - launched:.0f} s for a RunQuota lease")
                elif now - started - (granted - launched) > self.c.gate_timeout:
                    timed_out = True
                    _kill_group(process)
                    break
                if now >= next_renew:
                    next_renew = now + self.c.lease_renew_seconds
                    try:
                        self.acquire_lease()
                    except LandQueueError as error:
                        self.log(f"lease renewal failed: {error}")
                if granted is not None and now >= next_hold:
                    next_hold = now + self.c.hold_renew_seconds
                    self.renew_hold()
                _watchdog_ping()
                time.sleep(0.2)
        self.gate_process = None
        if not lease:
            return process, timed_out, 0.0
        # The shim cannot exit without the go file except through its own
        # deadline or a crash, so a marker the loop never saw means one of those.
        waited = (granted if granted is not None else time.monotonic()) - launched
        mark, _, group = (marker.read_text(encoding="utf-8").strip() if marker.exists() else "").partition(" ")
        marker.unlink(missing_ok=True)
        go.unlink(missing_ok=True)
        if group.isdigit():
            # The push's own process group (see _GATE_LEASE_MARK). The bridge
            # ends it when it exits normally; after a timeout kill, or a
            # bridge that died, it may still be running, unleased and
            # unheld, and could land the batch behind the queue's back.
            _end_group(int(group))
        self.metrics["landing_gate_lease_wait_seconds"] = round(waited, 1)
        if mark == "unleased":
            # No daemon could be used: the bridge ran the push as it is, and
            # its own warning (if any) is in the gate log.
            self.metrics["landing_gate_unleased_total"] += 1
            self.log(f"the gate of {tip[:12]} ran without a RunQuota lease (no usable daemon; see {log})")
        elif not mark and not timed_out:
            said = log.read_text(encoding="utf-8", errors="replace")
            if process.returncode != 1 or _GATE_LEASE_REFUSAL not in said:
                # Not the daemon's capacity answer: a flag the bridge rejects,
                # RUNQUOTA_STRICT's refusal, a bridge that crashed. Running
                # the gate unleased here would hide the fault; the batch is
                # not to blame either. The queue's own error (§3.5).
                first = said.strip().splitlines()[0] if said.strip() else f"exit {process.returncode}"
                self.gate_lease_error = f"the gate's RunQuota bridge failed before the push: {first}"
                return process, timed_out, waited
            # The bridge exited without starting the push: the daemon refused
            # the request (one larger than the host's budget, or denied after
            # a reload). That is the queue's configuration, not the batch's
            # verdict, so the gate runs once more without the bridge, and the
            # refusal stays visible in the log and the metrics.
            self.metrics["landing_gate_lease_refused_total"] += 1
            self.metrics["landing_gate_unleased_total"] += 1
            refusal = log.read_text(encoding="utf-8", errors="replace").strip().splitlines()
            self.log(f"the gate of {tip[:12]} got no RunQuota lease "
                     f"({refusal[0] if refusal else 'the bridge said nothing'}); gating it without one")
            saved = self.c.gate_lease
            self.c.gate_lease = None
            try:
                process, timed_out, _ = self._run_gate(base, tip, log, env, started + waited, append=True)
            finally:
                self.c.gate_lease = saved
        return process, timed_out, waited

    # -- the hold (§3.9) ---------------------------------------------------------

    @property
    def hold_instance(self) -> str:
        """This queue's name in its hold refs: the instance's host part, as a valid ref component.

        The default instance is ``<host>:<pid>``; the pid is left out so that a
        restarted queue recognises the holds of the run before it.
        """

        return re.sub(r"[^A-Za-z0-9._-]", "-", self.c.instance.split(":")[0]) or "queue"

    def _hold_ref(self, started: float, expires: float) -> str:
        return f"{HOLD_PREFIX}{self.hold_instance}/{int(started)}-{int(expires)}"

    def _push_hold_refs(self, *refspecs: str) -> bool:
        """Creates or deletes hold refs in one atomic push, without hooks: they are not branches."""

        try:
            env = self.push_env()
            pushed = subprocess.run(
                ["git", "push", "--no-verify", "--atomic", "--porcelain", self.c.remote, *refspecs],
                cwd=self.c.checkout, env=env, capture_output=True, text=True, timeout=HOLD_PUSH_TIMEOUT_SECONDS, check=False,
            )
        except (LandQueueError, OSError, subprocess.TimeoutExpired) as error:
            # Best effort: the gate goes on without a hold, as before §3.9.
            self.log(f"hold: push of {' '.join(refspecs)} failed: {error}")
            return False
        if pushed.returncode != 0:
            self.log(f"hold: push of {' '.join(refspecs)} failed: {pushed.stderr.strip()[-300:]}")
        return pushed.returncode == 0

    def take_hold(self, base: str) -> None:
        """Holds the target while a gate runs (§3.9); a failed hold only means racing as before."""

        if not self.c.hold:
            return
        now = self.c.clock()
        if self.hold_capped_at is not None and now < self.hold_capped_at + self.c.hold_gap_seconds:
            self.log("hold: inside the gap after a capped hold; gating without one")
            return
        # A hold taken within a gap of the last one continues its streak.
        streak = self.hold_released_at is not None and now < self.hold_released_at + self.c.hold_gap_seconds
        started = self.hold_started if streak else now
        if now >= started + self.c.hold_cap_seconds:
            self._capped(now)
            return
        ref = self._hold_ref(started, min(now + self.c.hold_ttl_seconds, started + self.c.hold_cap_seconds))
        if self._push_hold_refs(f"{base}:{ref}"):
            self.hold_ref, self.hold_started, self.hold_base = ref, started, base
            self.metrics["landing_holds_total"] += 1
            self.metrics["landing_hold_active"] = 1

    def _capped(self, now: float) -> None:
        self.log(f"hold: its streak reached the cap of {self.c.hold_cap_seconds / 60:.0f} min; "
                 f"no hold for {self.c.hold_gap_seconds / 60:.0f} min")
        self.release_hold()
        self.hold_capped_at, self.hold_released_at = now, None
        self.metrics["landing_hold_capped_total"] += 1

    def renew_hold(self) -> None:
        """Moves the hold's expiry forward, or releases it at its cap."""

        if self.hold_ref is None:
            return
        now = self.c.clock()
        if now >= self.hold_started + self.c.hold_cap_seconds:
            self._capped(now)
            return
        expires = min(now + self.c.hold_ttl_seconds, self.hold_started + self.c.hold_cap_seconds)
        renewed = self._hold_ref(self.hold_started, expires)
        if renewed == self.hold_ref:
            return
        if self._push_hold_refs(f"{self.hold_base}:{renewed}", f":{self.hold_ref}"):
            self.hold_ref = renewed
            return
        # The push may have reached the remote before it failed here: start
        # over from what the remote has, so later renewals do not keep failing
        # on a ref that is gone.
        present = self._own_holds()
        if present is not None and self._push_hold_refs(f"{self.hold_base}:{renewed}", *(f":{r}" for r in present if r != renewed)):
            self.hold_ref = renewed

    def release_hold(self) -> None:
        """Deletes this queue's hold; if that fails, deletes whatever holds of its name the remote has."""

        if self.hold_ref is None:
            return
        ref, self.hold_ref = self.hold_ref, None
        self.metrics["landing_hold_active"] = 0
        self.hold_released_at = self.c.clock()
        if not self._push_hold_refs(f":{ref}"):
            present = self._own_holds()
            if present:
                self._push_hold_refs(*(f":{r}" for r in present))  # else it lapses at its expiry

    def _own_holds(self) -> list[str] | None:
        """The hold refs of this queue's name on the remote, or None if they cannot be listed."""

        try:
            listed = self._git("ls-remote", self.c.remote, f"{HOLD_PREFIX}{self.hold_instance}/*", check=False,
                               timeout=HOLD_PUSH_TIMEOUT_SECONDS)
        except LandQueueError as error:
            self.log(f"hold: cannot list the holds: {error}")
            return None
        if listed.returncode != 0:
            return None
        refs = [line.split("\t", 1)[1] for line in listed.stdout.splitlines() if "\t" in line]
        return [r for r in refs if r.startswith(f"{HOLD_PREFIX}{self.hold_instance}/")]

    def release_leftover_holds(self) -> bool:
        """Deletes the holds a previous run of this queue left on the remote (§3.9).

        False when the remote could not be listed, so the next round tries again;
        a leftover lapses within ``hold_ttl_seconds`` meanwhile.
        """

        if not self.c.hold:
            return True
        mine = self._own_holds()
        if mine is None:
            return False  # tried again next round
        if mine:
            self.log(f"hold: deleting {len(mine)} hold(s) left by a previous run")
            self._push_hold_refs(*(f":{r}" for r in mine))
        return True

    def attribute(self, base: str, merged: Sequence[Merged], output: str) -> Merged | None:
        """The one candidate owning every diagnostic location, if there is exactly one (§3.5)."""

        locations = diagnostic_paths(output)
        if not locations:
            return None
        owners_of: dict[str, set[int]] = {}
        changed = [self._changed_files(base, m.candidate.sha) for m in merged]
        for loc in locations:
            owners = {i for i, files in enumerate(changed) if _owned(loc, files)}
            owners_of[loc] = owners
        culprits = {next(iter(o)) for o in owners_of.values() if len(o) == 1}
        if len(culprits) == 1 and all(len(o) == 1 for o in owners_of.values()):
            return merged[culprits.pop()]
        return None

    # -- records after a landing (§3.4, §3.6) ----------------------------------

    def record_landed(self, merged: Sequence[Merged], tip: str, gate: GateTime | None = None) -> None:
        """Records a landed batch in the registry, then tells each session (§5).

        ``gate`` is None for a batch a previous run landed and this one
        recovers (§4): its gate time was not kept.
        """

        now_iso = _iso(self.c.clock())
        fresh: list[Merged] = []

        def apply() -> list[Path]:
            # Inside the store's compare-and-swap, re-run on every retry: a
            # landing whose registration already names this snapshot and
            # merge was recorded by another instance (a failover) or by the
            # run before a restart, and is not counted or announced again (§5.2).
            fresh.clear()
            paths = []
            for m in merged:
                reg = self.store.registration(m.candidate.branch)
                if reg is None:
                    fresh.append(m)
                    continue
                if (reg.last_landed_snapshot, reg.last_landed_merge) == (m.candidate.sha, m.merge):
                    continue
                reg.last_landed_snapshot, reg.last_landed_merge, reg.last_landed_at = m.candidate.sha, m.merge, now_iso
                path = self.store.root / "branches" / _branch_file(reg.branch)
                path.write_text(reg.to_toml(), encoding="utf-8")
                paths.append(path)
                fresh.append(m)
            return paths

        names = ", ".join(m.candidate.short() for m in merged)
        self.store.write(apply, f"landing: {self.c.repo} landed {names} as {tip[:12]}")
        for m in merged:
            self.state["handled"][m.candidate.branch] = m.candidate.sha
        if len(fresh) < len(merged):
            self.log(f"{tip[:12]} was already recorded for " + ", ".join(m.candidate.short() for m in merged if m not in fresh) + "; not counted or announced again")
        self.metrics["landing_landed_total"] += len(fresh)
        self.last_landed_at = self.c.clock()
        self._lock_merges([m.merge for m in merged if m.merge != tip], tip)
        for m in fresh:
            self._send(m.candidate.session, landing_message(m, tip, gate), f"landing of {m.candidate.short()}",
                       "landed", m.candidate.sha, manager=m.candidate.manager)

    def workspace_root(self) -> Path:
        """The reprobuild workspace that holds the queue's checkout and record store.

        ``repro workspace lock`` reads ``.repro/workspace-state.toml`` from its
        working directory and does not search upward, so it runs here, not in
        the checkout. The store is ``<workspace>/.repro/records``.
        """

        store = Path(self.c.store)
        return store.parent.parent if store.parent.name == ".repro" else self.c.checkout.parent

    def _lock_merges(self, merges: Sequence[str], tip: str) -> None:
        """A lock record for each merge below the batch tip (the push recorded the tip).

        Checking a merge out rewrites the files that differ from the tip; their
        mtimes are put back afterwards, since their content is the tip's again,
        so the target directory stays warm (cargo compares mtimes).
        """

        if not merges or not self.c.lock_command:
            return
        for merge in merges:
            differing = self._out("diff", "--name-only", "--no-renames", merge, tip).splitlines()
            stamps = {}
            for rel in differing:
                path = self.c.checkout / rel
                if path.is_file() and not path.is_symlink():
                    stat = path.stat()
                    stamps[path] = (stat.st_atime_ns, stat.st_mtime_ns)
            try:
                self._git("checkout", "-q", "--detach", merge)
                locked = subprocess.run(
                    self.c.lock_command, cwd=self.workspace_root(), env=self.c.env, capture_output=True, text=True, timeout=600, check=False
                )
                if locked.returncode != 0:
                    self.log(f"lock record for {merge[:12]} failed: {locked.stderr.strip()[-400:]}")
            finally:
                self._git("checkout", "-q", "--detach", tip)
                for path, (atime, mtime) in stamps.items():
                    if path.is_file():
                        os.utime(path, ns=(atime, mtime))

    # -- bounces (§5) -----------------------------------------------------------

    def _bounce(self, cand: Candidate, reason: str, detail: str, against: str, log: Path | None = None) -> Bounce:
        return Bounce(
            branch=cand.branch,
            snapshot=cand.sha,
            reason=reason,
            detail=detail,
            tried_against=against,
            session=cand.session,
            log=str(log) if log else None,
            at=_iso(self.c.clock()),
            manager=cand.manager,
        )

    def publish_bounces(self, bounces: Sequence[Bounce]) -> None:
        if not bounces:
            return

        fresh: list[Bounce] = []

        def apply() -> list[Path]:
            # Inside the store's compare-and-swap, re-run on every retry: a
            # bounce another instance already published (same snapshot,
            # reason and tip) is not written, counted or sent again (§5.2).
            fresh.clear()
            paths = []
            for b in bounces:
                path = self.store.bounce_path(b.branch, b.snapshot)
                if _same_bounce(path, b):
                    continue
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(b.to_toml(), encoding="utf-8")
                paths.append(path)
                fresh.append(b)
            return paths

        self.store.write(apply, f"landing: {self.c.repo} bounced " + ", ".join(f"{b.branch}@{b.snapshot[:12]} ({b.reason})" for b in bounces))
        for b in bounces:
            self.state["handled"][b.branch] = b.snapshot
        for b in fresh:
            key = f'landing_bounces_total{{reason="{b.reason}"}}'
            self.metrics[key] = self.metrics.get(key, 0) + 1
            self.log(f"bounced {b.branch}@{b.snapshot[:12]}: {b.reason}")
            self._send(b.session, b.message(), f"bounce of {b.branch}@{b.snapshot[:12]}", "bounced", b.snapshot,
                       manager=b.manager, summary=b.summary())
        for b in bounces:
            if b not in fresh:
                self.log(f"{b.branch}@{b.snapshot[:12]} was already bounced ({b.reason}); not sent again")
        self._save_state()

    def _send(self, session: str, message: str, what: str, kind: str, snapshot: str, manager: str = "",
              summary: str | None = None) -> bool:
        """Sends ``message`` to the session a registration names, by its handle (§5.1).

        The registration's ``session`` starts with the session's handle,
        ``<host>:<window>@<manager>``. The notice goes first to that window
        through ``fleet-campaign send`` (``notify`` on this host,
        ``remote_notify`` over SSH on another), which types only into an
        idle composer, refuses while a dialog is open, submits, and confirms
        the text left the composer. Only when it typed nothing does the
        notice go through ``ah``: this host's running daemon, or the fleet
        hub (``ah session prompt --server <hub>``) for another host. ``ah``
        types it into the composer without confirming it was submitted, so
        the composer is read afterwards (``notify_check``).

        Every notice is sent as one line. Three multi-line landing notices
        were typed into a driver's composer and never submitted
        (nixos-ci-bare-004:notif-routing@voice-mgr on 2026-11-27 and
        2026-11-29, nixos-ci-bare-003:mobile-pwa@voice-mgr on 2026-11-30); the
        driver sat idle for hours, and no other note could reach it, because
        fleet-campaign refuses to type onto a draft. A longer notice is
        kept in a file under ``notice_dir``, and its line (``summary``, else
        its first line) names the file.

        The delivery id is :func:`notice_operation_id` of the whole notice,
        so the same notice sent twice is one delivery at the hub. A failure
        of any kind is counted and logged and never raised: the outcome the
        notice reports stands.

        A notice found sitting unsubmitted in the session's composer is
        submitted: the queue presses Enter on the pane (``notify_submit``)
        and reads it back (``notify_check``), up to ``notify_submit_tries``
        presses, reading the pane before each. Once a press has taken it out
        of the composer (or the transcript shows it), it counts as delivered
        (:meth:`_submit_stuck`).

        When the session certainly did not get it (no route reached it, the
        hub or daemon does not know it), or it still sits unsubmitted in the
        session's composer, and the registration names a ``manager``, the
        manager is sent a copy that says whose it is. A failure that may
        hide a delivery (a conflict, a timeout) is not copied, so no one is
        told twice.
        """

        if not session or (self.c.ah is None and self.c.notify is None and self.c.remote_notify is None):
            return False
        address = session.split()[0]
        operation_id = notice_operation_id(kind, snapshot, message)
        line = self._one_line(message, summary, operation_id)
        outcome = self._attempt(address, line, operation_id, what)
        if outcome in ("unreachable", "stuck") and manager and manager.split()[0] != address:
            why = ("could not be reached" if outcome == "unreachable"
                   else "has it typed into its composer and not submitted (it blocks other notes until cleared)")
            copy = f"Landing-queue notice for {address}, which {why}; you are its manager. {line}"
            if self._attempt(manager.split()[0], copy, notice_operation_id(kind + ".manager", snapshot, copy),
                             f"{what} (copy to the manager)") == "ok":
                self.metrics["landing_notify_manager_copies_total"] += 1
        return outcome == "ok"

    def _one_line(self, message: str, summary: str | None, operation_id: str) -> str:
        """The one line a notice is sent as; a longer notice is kept in a file the line names."""

        text = message.strip()
        if "\n" not in text:
            return text
        head = " ".join((summary or text.splitlines()[0]).split())
        directory = self.c.notice_dir or self.c.state_dir / "notices"
        try:
            directory.mkdir(parents=True, exist_ok=True)
            path = directory / f"{operation_id}.txt"
            path.write_text(text + "\n", encoding="utf-8")
        except OSError as error:
            return f"{head} (The full notice could not be kept: {error}.)"
        return f"{head} Full notice: {self.c.host}:{path.resolve()}"

    def _attempt(self, address: str, line: str, operation_id: str, what: str) -> str:
        """One notice to one handle, counted and logged on failure: "ok", "unreachable", "stuck" or "failed"."""

        failures: list[str] = []
        try:
            outcome = self._deliver(address, line, operation_id, failures)
        except Exception as error:  # noqa: BLE001 - a notice never stops the queue (§5)
            failures.append(f"{type(error).__name__}: {error}")
            outcome = "failed"
        if outcome == "stuck":
            try:
                submitted = self._submit_stuck(address, line)
            except Exception as error:  # noqa: BLE001 - a notice never stops the queue (§5)
                self.log(f"could not submit the notice left in the composer of {address}: "
                         f"{type(error).__name__}: {error}")
                submitted = False
            if submitted:
                self.metrics["landing_notify_stuck_submitted_total"] += 1
                outcome = "ok"
            else:
                self.metrics["landing_notify_stuck_total"] += 1
        if outcome != "ok":
            self.metrics["landing_notify_failures_total"] += 1
            self.log(f"could not notify {address} of the {what}: " + "; ".join(failures or ["no route"]))
        return outcome

    def _submit_stuck(self, address: str, line: str) -> bool:
        """Presses Enter on the pane whose composer holds ``line`` until it leaves the composer.

        The pane is read (``notify_check``) before every press, and Enter is
        pressed (``notify_submit``) only while the composer shows the
        notice's own text: ``--keys --force`` skips fleet-campaign's own
        checks, so a press onto anything else (a menu, a draft or a paste
        someone else left) would act on it. At most ``notify_submit_tries``
        presses, each followed by ``notify_submit_wait`` and a read.

        After a press, a composer that no longer holds the notice means the
        press submitted it: typed text leaves the composer only that way. The
        pane shows only its last few lines, so a busy turn can scroll the
        transcript's copy out of view; the log says whether it was still seen.
        Before any press, only a transcript that shows the notice counts: a
        screen where the queue cannot find the composer (a narrow pane, a menu
        over it) does not overrule the stuck verdict. Every press, and an
        unreadable pane, is logged. False when the notice is not submitted
        after the last press, or the queue cannot press or read that pane.
        """

        host, _, window = address.partition(":")
        local = _same_host(host, self.c.host)
        tries = self.c.notify_submit_tries
        if (tries < 1 or not self.c.notify_submit or not self.c.notify_check or not window
                or not (local or self.c.remote_notify)):
            return False
        press = [part.format(host=host, window=window) for part in self.c.notify_submit]
        read = [part.format(host=host, window=window) for part in self.c.notify_check]
        pressed = 0
        while True:
            _watchdog_ping()
            failures: list[str] = []
            ok, screen = self._run_notifier(read, failures)
            if not ok:
                self.log(f"could not read the pane of {address} to submit the notice left in its composer "
                         f"after {pressed} Enter(s); no more pressed: " + "; ".join(failures))
                return False
            holds = composer_holds(screen, line, pasted=False)
            if not holds and (pressed or transcript_shows(screen, line)):
                seen = ("its transcript shows it" if transcript_shows(screen, line)
                        else "its transcript copy is not in the lines the pane shows")
                self.log(f"the notice left in the composer of {address} was submitted after {pressed} Enter(s): "
                         f"it left the composer; {seen}")
                return True
            if not holds:
                self.log(f"the pane of {address} shows the notice neither in its composer nor in its transcript; "
                         f"no Enter pressed")
                return False
            if pressed >= tries:
                self.log(f"the notice is still in the composer of {address} after {pressed} Enter(s)")
                return False
            pressed += 1
            failures = []
            done, _ = self._run_notifier(press, failures)
            self.log(f"pressed Enter on {address} for the notice in its composer (press {pressed}/{tries})"
                     + ("" if done else ": the press failed: " + "; ".join(failures)))
            if self.c.notify_submit_wait > 0:
                time.sleep(self.c.notify_submit_wait)

    def _deliver(self, address: str, line: str, operation_id: str, failures: list[str]) -> str:
        """Delivers one line: "ok", "unreachable" (certainly not delivered), "stuck" (typed, not submitted) or "failed" (may hide one)."""

        host, _, window = address.partition(":")
        local = _same_host(host, self.c.host)
        through_window = self._through_window(host, window, address, line, local, failures)
        if through_window != "nothing typed":
            return through_window
        if local:
            outcome = "unreachable"
            if self.c.ah is not None:
                base = self._daemon_base_url(failures)
                if base:
                    outcome = self._prompt(["--api-base-url", base], [], address, line, operation_id, failures)
        elif self.c.ah is None:
            failures.append("no ah is configured to reach the hub")
            outcome = "failed"
        elif self.c.hub:
            outcome = self._prompt([], ["--server", self.c.hub], address, line, operation_id, failures)
        else:
            failures.append("no --hub is configured for a session on another host")
            outcome = "failed"
        if outcome == "ok" and self._left_in_composer(host, window, line, local, failures):
            return "stuck"
        return outcome

    def _through_window(self, host: str, window: str, address: str, line: str, local: bool,
                        failures: list[str]) -> str:
        """Sends ``line`` with ``fleet-campaign send``: "ok", "stuck", "failed" or "nothing typed"."""

        template = self.c.notify if local else self.c.remote_notify
        if not template or not window:
            return "nothing typed"
        argv = [part.format(host=host, window=window, session=address, message=line) for part in template]
        ok, said = self._run_notifier(argv, failures)
        if ok:
            if not local:
                self.metrics["landing_notify_remote_fallbacks_total"] += 1
            return "ok"
        if "still in the composer" in said:
            return "stuck"
        # fleet-campaign says "Check the pane before sending it again" when
        # the text may have left the composer unconfirmed; a timeout may hide
        # a typed note too. Sending it again would type it twice.
        if "Check the pane" in said or "may still be in the composer" in said or (
                failures and "did not answer" in failures[-1]):
            return "failed"
        return "nothing typed"

    def _left_in_composer(self, host: str, window: str, line: str, local: bool, failures: list[str]) -> bool:
        """Whether ``line``, which ``ah`` reported delivered, still sits in the session's composer."""

        if not self.c.notify_check or not window or not (local or self.c.remote_notify):
            return False
        if self.c.notify_check_delay > 0:
            time.sleep(self.c.notify_check_delay)
        argv = [part.format(host=host, window=window) for part in self.c.notify_check]
        read: list[str] = []
        ok, screen = self._run_notifier(argv, read)
        if not ok:
            self.log(f"could not read the composer of {host}:{window} after its notice: " + "; ".join(read))
            return False
        if composer_holds(screen, line):
            failures.append(f"the notice is still in the composer of {host}:{window}: typed, not submitted")
            return True
        return False

    def _prompt(self, before: list[str], after: list[str], address: str, message: str, operation_id: str,
                failures: list[str]) -> str:
        """One ``ah session prompt``: "ok", "unreachable" (certainly not delivered) or "failed".

        ``before`` holds ``ah``'s global options (``--api-base-url``),
        ``after`` the subcommand's own (``--server`` is not global).
        """

        with tempfile.NamedTemporaryFile("w", encoding="utf-8", prefix="land-queue-notice-", suffix=".txt") as notice:
            notice.write(message)
            notice.flush()
            ok, said = self._run_notifier([*self.c.ah, *before, "session", "prompt", *after, address,
                                           "--message-file", notice.name, "--operation-id", operation_id], failures)
        if ok:
            return "ok"
        return "unreachable" if _certainly_undelivered(said) else "failed"

    def _daemon_base_url(self, failures: list[str]) -> str | None:
        """The REST base URL of this host's running daemon, or None when none is running."""

        if self.c.daemon_socket is None or not self.c.daemon_socket.exists():
            failures.append("no daemon is running on this host")
            return None
        ok, said = self._run_notifier([*self.c.ah, "daemon", "status"], failures)
        rest = re.search(r"^rest=(\S+)$", said, re.M) if ok else None
        if not rest:
            failures.append("ah daemon status names no REST address")
            return None
        return f"http://{rest.group(1)}"

    def _run_notifier(self, argv: list[str], failures: list[str]) -> tuple[bool, str]:
        """Runs one notice command: whether it exited 0, and what it printed. Why it failed goes to ``failures``."""

        name = Path(argv[0]).name
        try:
            sent = subprocess.run(argv, capture_output=True, text=True, timeout=self.c.notify_timeout, check=False)
        except subprocess.TimeoutExpired:
            failures.append(f"{name} did not answer in {self.c.notify_timeout:.0f} s")
            return False, ""
        except (OSError, ValueError) as error:  # ValueError: a NUL byte in an argument
            failures.append(f"{name}: {error}")
            return False, ""
        said = (sent.stdout or "") + (sent.stderr or "")
        if sent.returncode != 0:
            lines = said.strip().splitlines()
            failures.append(f"{name} exited {sent.returncode}" + (f": {lines[-1][:300]}" if lines else ""))
            return False, said
        return True, said

    # -- the loop ---------------------------------------------------------------

    def recover(self) -> None:
        """Finishes or abandons the batch a previous run had in flight (§4). Never pushes."""

        flight = self.state.get("in_flight")
        if not flight:
            return
        tip = self._remote_target()
        if tip == flight["tip"]:
            self.log(f"the batch in flight landed as {tip[:12]} before the restart; recording it")
            merged = [Merged(Candidate(m["branch"], m["sha"], m.get("session", ""), 0), m["merge"]) for m in flight["merged"]]
            self.record_landed(merged, tip)
        else:
            self.log("abandoning the batch in flight before the restart; its candidates are collected again")
        self.state["in_flight"] = None
        self._save_state()

    def land(self, candidates: Sequence[Candidate], retries: int = 3) -> None:
        """Merges, gates and lands ``candidates``; bounces or splits on red (§3.2–§3.5)."""

        if len(candidates) > 1 and any(c.sha in self.state["timeouts"] for c in candidates):
            # A snapshot whose gate did not finish is gated alone, where a
            # second unfinished gate bounces it (``_on_stopped``, ``_on_red``)
            # instead of holding every batch it joins.
            self.log("a snapshot's gate did not finish before: landing the batch one candidate at a time")
            for c in candidates:
                if self.stopping:
                    return
                self.land([c], retries)
            return
        gated, lost = 0.0, 0  # over this batch's retries, for the landing notice (§5)
        for _ in range(retries):
            if self.c.clock() < self.suspect_until:
                # The gate host is suspected or the queue hit its own error:
                # a split batch's remaining candidates wait too.
                return
            try:
                # Read before merging: a malformed setting must stop landing,
                # never land with session handles in a public history (P4).
                self.store.public_history()
            except LandQueueError as error:
                self.on_queue_error(["public_history_malformed"], str(error), None)
                return
            base = self._fetch_target()
            merged, bounces = self.merge_batch(base, candidates)
            self.publish_bounces(bounces)
            if not merged:
                return
            tip = merged[-1].merge
            self.state["in_flight"] = {
                "base": base,
                "tip": tip,
                "merged": [{"branch": m.candidate.branch, "sha": m.candidate.sha, "session": m.candidate.session, "merge": m.merge} for m in merged],
            }
            self._save_state()
            unpinned = self.pin_lock_siblings(tip)
            if unpinned:
                self.state["in_flight"] = None
                self._own_error(merged, base, ["sibling_not_pinned"], unpinned, None)
                return
            self.log(f"gating {len(merged)} candidate(s) on {base[:12]}: " + ", ".join(m.candidate.short() for m in merged))
            result = self.gate_push(base, tip)
            gated += self.last_gate_seconds or 0.0
            self.state["in_flight"] = None
            self._save_state()
            if result.status == "landed":
                self.log(f"landed {tip[:12]} on {self.c.target}")
                self.suspect = 0
                for m in merged:
                    self.state.setdefault("own_errors", {}).pop(m.candidate.sha, None)
                if self.state.pop("queue_error", None) is not None:
                    self.log("the queue's own error is over: it landed again")
                    self.lease_renewed_at = float("-inf")  # land-status stops showing it
                self.record_landed(merged, tip, GateTime(self.last_gate_seconds or 0.0, gated, lost))
                return
            if result.status == "lost":
                lost += 1
                self.log(f"{self.c.target} moved during the gate; merging again onto the new tip")
                candidates = self._retry_candidates([m.candidate for m in merged])
                continue
            if result.status == "error":
                codes, detail = result.own or own_refusal(result.output) or (["repro_check_refused"], "")
                self._own_error(merged, base, codes, detail, result.log)
                return
            if result.status == "stopped":
                self._on_stopped(base, merged, result)
                return
            self._on_red(base, merged, result)
            return
        self.log(f"lost the race {retries} times in a row; the candidates wait for the next round")

    def on_queue_error(self, codes: list[str], detail: str, log: Path | None) -> None:
        """The queue cannot land for a reason of its own (§3.5): alert, pause, bounce no one.

        A candidate is bounced only for what a gate hook found in it. When
        every hook passed and the push was refused by the queue workspace's
        own reproducibility check, or the queue could not put that workspace
        in the state the merged lock describes, nothing is the candidates'
        fault: they wait, the queue pauses as for a suspected gate host, and
        the alert session is told once per distinct error.
        """

        self.metrics["landing_queue_errors_total"] += 1
        self.errored_this_step = True
        previous = self.state.get("queue_error") or {}
        same = previous.get("codes") == codes
        self.state["queue_error"] = {
            "codes": codes,
            "detail": detail,
            "since": previous.get("since", self.c.clock()) if same else self.c.clock(),
            "log": str(log) if log else "",
            "alerted": bool(previous.get("alerted")) if same else False,
        }
        self.lease_renewed_at = float("-inf")  # publish it for land-status at the next renewal
        where = f" (gate log {log})" if log else ""
        self.log(f"QUEUE ERROR, not a red: {', '.join(codes) or 'unknown'}{where}; no candidate is bounced for it:\n{detail}")
        self._save_state()
        if self.state["queue_error"]["alerted"] or not self.c.alert:
            return
        message = (
            f"Landing queue on {self.c.host}: a queue error stops landing on {self.c.target} "
            f"({', '.join(codes) or 'unknown'}). No candidate was bounced for it; they wait, and the "
            f"queue retries every {self.c.suspect_pause_seconds / 60:.0f} min.{where}\n\n{detail}\n"
        )
        # Marked only once delivered: an undelivered alert is sent again next time.
        self.state["queue_error"]["alerted"] = self._send(self.c.alert, message, "queue error", "queue-error", ",".join(codes))
        self._save_state()

    def _own_error(self, merged: Sequence[Merged], base: str, codes: list[str], detail: str, log: Path | None) -> None:
        """A queue error on ``merged`` (§3.5): never a red, but never a stall on one candidate.

        A batch is landed one candidate at a time, so a candidate whose own
        tree the check refuses (a lock that leaves a sibling out, a pin never
        pushed) cannot hold the others. A single candidate is bounced only when
        it is refused again after another candidate landed since its first
        refusal: then the gate host is demonstrably fine and the tree is not.
        """

        self.on_queue_error(codes, detail, log)
        if len(merged) > 1:
            self.log("a queue error on a batch: landing it one candidate at a time")
            for m in merged:
                self.land([m.candidate])
            return
        cand = merged[0].candidate
        landed = self.metrics["landing_landed_total"]
        record = self.state.setdefault("own_errors", {}).setdefault(cand.sha, {"count": 0, "landed_before": landed})
        record["count"] += 1
        if record["count"] >= 2 and landed > record["landed_before"]:
            self.state["own_errors"].pop(cand.sha, None)
            why = (
                "The reproducibility check refused the queue's push of this candidate merged onto "
                f"{self.c.target} twice, while other candidates landed in between, so the refusal is "
                "this tree's, not the gate host's:\n" + detail
            )
            self.publish_bounces([self._bounce(cand, RED, why, base, log)])

    def pin_lock_siblings(self, tip: str) -> str | None:
        """Checks the workspace siblings out at the revisions ``tip``'s ``repro.lock`` pins (§3.3).

        The pre-push reproducibility check refuses a push whose committed lock
        pins a sibling at another revision than the one checked out
        (``committed_lock_sibling_pin_stale``). Each candidate's lock is
        written on its own host, so the queue gates the merged tree with the
        siblings it pins rather than rewriting the lock to the gate host's.
        Returns what could not be pinned, or None. A sibling with uncommitted
        changes is never touched.
        """

        try:
            return self._pin_lock_siblings(tip)
        except LandQueueError as error:  # a git timeout: the queue's, never the candidates'
            return str(error)

    def _pin_lock_siblings(self, tip: str) -> str | None:
        shown = self._git("show", f"{tip}:repro.lock", check=False)
        if shown.returncode != 0:
            return None  # no committed lock: nothing to pin
        try:
            lock = tomllib.loads(shown.stdout)
        except tomllib.TOMLDecodeError:
            return None  # the reproducibility check judges a malformed lock
        deps = lock.get("lock", {}).get("deps", []) if isinstance(lock.get("lock"), dict) else []
        problems: list[str] = []
        for dep in deps if isinstance(deps, list) else []:
            if not isinstance(dep, dict) or dep.get("self") in (True, "true") or dep.get("coord_kind") != "vcs":
                continue
            name, rev = dep.get("name"), dep.get("revision")
            if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z0-9._-]+", name) or name.startswith("."):
                continue
            if not isinstance(rev, str) or not re.fullmatch(r"[0-9a-f]{40}", rev):
                continue
            path = self._sibling_path(name)
            if path is not None:
                problem = self._pin_sibling(path, name, rev)
                if problem:
                    problems.append(problem)
        return "\n".join(problems) or None

    def _sibling_path(self, name: str) -> Path | None:
        """Where the workspace checks sibling ``name`` out, from its ``repos/<name>.toml``.

        The lock is the candidate's to write, so a name counts only when the
        workspace declares it, and never names the queue's own checkout (or a
        directory holding it): moving that would gate another tree than the
        one pushed.
        """

        root = self.workspace_root().resolve()
        fragment = root / "repos" / f"{name}.toml"
        try:
            declared = tomllib.loads(fragment.read_text(encoding="utf-8")).get("repo", {}).get("path")
        except (OSError, tomllib.TOMLDecodeError):
            return None  # not a declared sibling: the check reports what it makes of it
        if not isinstance(declared, str) or not declared:
            return None
        path = (root / declared).resolve()
        own = self.c.checkout.resolve()
        if path == root or root not in path.parents or path == own or path in own.parents or not (path / ".git").exists():
            return None
        return path

    def _pin_sibling(self, path: Path, name: str, rev: str) -> str | None:
        head = git(path, "rev-parse", "HEAD", check=False, timeout=self.c.git_timeout).stdout.strip()
        if head == rev:
            return None
        # Untracked files count too: the reproducibility check calls them dirty.
        dirty = git(path, "status", "--porcelain", check=False, timeout=self.c.git_timeout)
        if dirty.returncode != 0 or dirty.stdout.strip():
            return f"{name} ({path}) has uncommitted changes, so it cannot be checked out at {rev[:12]}, which repro.lock pins"
        if not self._published(path, rev):
            # The branches, not the bare commit: the check calls HEAD published
            # only when a remote-tracking branch contains it.
            fetched = git(path, "fetch", "-q", "origin", check=False, timeout=max(self.c.git_timeout, 300))
            if not self._published(path, rev):
                return (
                    f"{name} ({path}): {rev[:12]}, which repro.lock pins, is on no branch of its origin"
                    + (f": {fetched.stderr.strip()[-300:]}" if fetched.returncode != 0 else "")
                )
        # Detached: a branch on the sibling, and any commit only it holds, stay as they are.
        moved = git(path, "checkout", "-q", "--detach", rev, check=False, timeout=self.c.git_timeout)
        if moved.returncode != 0:
            return f"{name} ({path}): cannot check out {rev[:12]}, which repro.lock pins: {moved.stderr.strip()[-300:]}"
        self.log(f"checked {name} out at {rev[:12]}, the revision repro.lock pins (it was at {head[:12] or 'nothing'})")
        return None

    def _published(self, path: Path, rev: str) -> bool:
        if not has_commit(path, rev):
            return False
        contains = git(path, "branch", "-r", "--contains", rev, check=False, timeout=self.c.git_timeout)
        return contains.returncode == 0 and bool(contains.stdout.strip())

    def _retry_candidates(self, batch: Sequence[Candidate]) -> list[Candidate]:
        """The batch to merge again after a lost race: this one, plus what arrived meanwhile.

        A retry collects again (§3.1) on the new tip, so a branch pushed during
        the gate joins it rather than waiting behind a batch that keeps losing
        (fm-mgr, 2026-11-16). The batch keeps its candidates first; a branch
        with a newer tip takes the newer snapshot; new branches follow in
        arrival order, up to ``batch_max``. Snapshots the new collection
        bounces are published, and dropped from the batch.
        """

        fresh, bounces = self.collect(self._fetch_target())
        self.publish_bounces(bounces)
        bounced = {b.branch for b in bounces}
        newest = {c.branch: c for c in fresh}
        kept = [newest.get(c.branch, c) for c in batch if c.branch not in bounced]
        joined = [c for c in fresh if c.branch not in {k.branch for k in kept}]
        retry = (kept + joined)[: max(self.c.batch_max, len(kept))]
        if joined and len(retry) > len(kept):
            self.log("the retry also takes " + ", ".join(c.short() for c in retry[len(kept):]))
        return retry

    def _on_stopped(self, base: str, merged: Sequence[Merged], result: GateResult) -> None:
        """A gate the queue's own stop ended: bounce no one, count it as unfinished (§3.5).

        The restarted queue collects the candidates again and gates them. A
        gate that itself fills the unit's memory is killed with the unit on
        every restart, so each candidate's stopped gates count with its
        timeouts: a snapshot whose gate did not finish twice is bounced as
        ``gate-timeout`` by the timeout path, never re-gated forever. A batch
        holding a counted snapshot is gated one candidate at a time
        (``land``), which brings that path to it.
        """

        for m in merged:
            self.state["timeouts"][m.candidate.sha] = self.state["timeouts"].get(m.candidate.sha, 0) + 1
        self._save_state()
        if len(merged) == 1 and self.state["timeouts"][merged[0].candidate.sha] >= 2:
            cand = merged[0].candidate
            self.publish_bounces([self._bounce(cand, GATE_TIMEOUT, "The gate did not finish twice.", base, result.log)])
            return
        self.log("the gate was ended by the queue's stop; " + ", ".join(m.candidate.short() for m in merged)
                 + " wait for the next run")

    def _on_red(self, base: str, merged: Sequence[Merged], result: GateResult) -> None:
        if len(merged) == 1:
            cand = merged[0].candidate
            if result.status == "timeout":
                count = self.state["timeouts"].get(cand.sha, 0) + 1
                self.state["timeouts"][cand.sha] = count
                self._save_state()
                if count < 2:
                    self.log(f"the gate timed out for {cand.short()}; it is tried once more")
                    return
                self.publish_bounces([self._bounce(cand, GATE_TIMEOUT, "The gate did not finish twice.", base, result.log)])
                return
            locations = diagnostic_paths(result.output)
            mine = self._changed_files(base, cand.sha)
            if not any(_owned(loc, mine) for loc in locations):
                self.suspect += 1
                if self.suspect >= self.c.suspect_after:
                    self.suspect_until = self.c.clock() + self.c.suspect_pause_seconds
                    self.log(
                        f"{self.suspect} single-candidate reds in a row named none of the candidates' files: "
                        "suspecting the gate host, not bouncing; candidates wait"
                    )
                    return
            else:
                self.suspect = 0
            self.publish_bounces([self._bounce(cand, RED, extract_diagnostics(result.output), base, result.log)])
            return
        culprit = self.attribute(base, merged, result.output) if result.status == "red" else None
        if culprit is not None:
            self.log(f"the diagnostics name only {culprit.candidate.short()}'s files: bouncing it, re-gating the rest")
            self.publish_bounces([self._bounce(culprit.candidate, RED, extract_diagnostics(result.output), base, result.log)])
            rest = [m.candidate for m in merged if m is not culprit]
            self.land(rest)
            return
        self.log("the failure is not one candidate's: landing the batch one candidate at a time")
        for m in merged:
            self.land([m.candidate])

    def step(self) -> bool:
        """One round; True when it did something (landed, bounced or gated)."""

        _watchdog_ping()
        if not self.acquire_lease():
            self.log(f"{self.lease_refusal or 'the lease is not held'}; standing by")
            return False
        if not self.leftover_holds_checked:
            # Only the lease holder may delete holds of this host's name (§3.9):
            # another instance on the host could be gating under one.
            self.leftover_holds_checked = self.release_leftover_holds()
        base = self._fetch_target()
        candidates, bounces = self.collect(base)
        if self.c.use_lease and self.queue_depth != self.published_depth:
            # Publish the depth just measured with the lease now, not at the
            # next renewal: ``land-status`` reads it from there (§4).
            self.lease_renewed_at = float("-inf")
            if not self.acquire_lease():
                self.log(f"{self.lease_refusal or 'the lease is not held'}; standing by")
                return False
        self.publish_bounces(bounces)
        self._save_state()
        if candidates and self.c.clock() < self.suspect_until:
            self.write_metrics()
            return False  # the gate host is suspected; wait before gating again
        if candidates:
            self.errored_this_step = False
            landed = self.metrics["landing_landed_total"]
            self.land(candidates)
            if self.errored_this_step and self.metrics["landing_landed_total"] == landed:
                # A queue error and nothing landed: pause as for a suspected host (§3.5).
                self.suspect_until = self.c.clock() + self.c.suspect_pause_seconds
        elif self.state.pop("queue_error", None) is not None:
            self.lease_renewed_at = float("-inf")  # nothing waits on it any more; land-status forgets it
        self.write_metrics()
        return bool(candidates or bounces)

    def run(self, once: bool = False) -> None:
        self.recover()
        stop = {"now": False}

        def _stop(*_: object) -> None:
            stop["now"] = True
            self.request_stop()

        if threading.current_thread() is threading.main_thread():
            signal.signal(signal.SIGTERM, _stop)
        _sd_notify("READY=1")
        try:
            while not stop["now"] and not self.stopping:
                try:
                    busy = self.step()
                except LandQueueError as error:
                    self.log(f"step failed: {error}")
                    busy = False
                if once:
                    return
                if not busy:
                    deadline = time.monotonic() + self.c.poll_seconds
                    while time.monotonic() < deadline and not stop["now"]:
                        _watchdog_ping()
                        time.sleep(1)
        finally:
            # A clean stop (SIGTERM, or one round with --once) hands over at once.
            self.release_hold()
            self.release_lease()
            self._save_state()

    # -- metrics (§4) -----------------------------------------------------------

    def write_metrics(self) -> None:
        """Prometheus text format, for node_exporter's textfile collector (written atomically).

        Format: https://prometheus.io/docs/instrumenting/exposition_formats/
        """

        self._save_state()  # the counters, so a restart continues them
        if not self.c.metrics_path:
            return
        now = self.c.clock()
        gauges = {
            "landing_queue_depth": self.queue_depth,
            "landing_oldest_candidate_age_seconds": self.oldest_candidate_age,
            "landing_last_landed_age_seconds": (now - self.last_landed_at) if self.last_landed_at else -1,
            "landing_gate_duration_seconds": self.last_gate_seconds if self.last_gate_seconds is not None else -1,
            "landing_gate_suspect": self.suspect,
            "landing_branch_interval_seconds": self.interval,
            "landing_deferred_candidates": self.deferred,
        }
        lines = [f"{name} {value:g}" for name, value in {**gauges, **self.metrics}.items()]
        path = self.c.metrics_path
        path.parent.mkdir(parents=True, exist_ok=True)
        fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=".landing-")
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write("\n".join(lines) + "\n")
        os.replace(tmp, path)


# ==============================================================================
# Diagnostics (§3.5)
# ==============================================================================

#: prek's line for a hook that failed: ``<name>.....Failed``.
_HOOK_FAILED = re.compile(r"^\S.*\.{3,}\s*Failed\s*$", re.MULTILINE)
#: ``repro check --mode=pre-push`` ran: it starts its report with this line.
_REPRO_RAN = re.compile(r"^repro check: mode=pre-push\b", re.MULTILINE)
#: ...and ends a passing report with this one.
_REPRO_OK = re.compile(r"^repro check: OK\s*$", re.MULTILINE)
#: One failure of its report: ``repro check: [<repo>: ]<property>[ — <remedy>][ [<evidence>]]``
#: (reprobuild ``renderCheckTextLines``). Properties are words, ``snake_case``
#: or ``kebab-case``. Notices (``lock coherence: …``, ``info: /path …``) and
#: indented advisory lines never match: a word there is followed by more words.
_REPRO_FAILURE = re.compile(r"^repro check: (?:[^\s:]+: )?([A-Za-z][\w-]*)(?: \u2014 .*| \[.*)?$", re.MULTILINE)
#: A line of reprobuild's managed hook dispatcher (``repro hooks: \u2026``). It
#: prints when it refuses or warns about the hook machinery itself...
_HOOKS_LINE = re.compile(r"^repro hooks: .*$", re.MULTILINE)
#: ...and, after a hook ran, a note of which ``repro`` produced its output,
#: which is no refusal.
_HOOKS_PROVENANCE = re.compile(r"^repro hooks: \S+ above was produced by ")
#: ...naming the contract the installed hook demands, when the ``repro`` it
#: resolved does not generate that hook ("this is a tooling mismatch").
_HOOK_CONTRACT = re.compile(r"^repro hooks:\s+hook contract:", re.MULTILINE)


#: The code of a push the remote refused after the pre-push hooks passed.
REMOTE_REJECTED = "remote_rejected"
#: git's line for a ref the remote refused, in ``--porcelain`` form
#: (``!<TAB><src>:<dst><TAB>[remote rejected] (<reason>)``) or the human one
#: (`` ! [remote rejected] <src> -> <dst> (<reason>)``); see git-push(1), OUTPUT.
_REMOTE_REJECTED_LINE = re.compile(r"^\s*!\s.*\[remote rejected\].*$", re.MULTILINE)
#: What the remote said (``remote: …``): a refusal's reason, when it gives one.
_REMOTE_SAID = re.compile(r"^remote: (?!.*\bvulnerabilit)(\S.*)$", re.MULTILINE)


#: A server-side failure of a push to GitHub, worth another try: what git
#: relays (``remote: Internal Server Error``, ``[remote rejected] (Internal
#: Server Error)``, ``The requested URL returned error: 502``), also inside the
#: repro hook's record-store publication (``git said: remote: Internal Server
#: Error``). See https://docs.github.com/en/rest/using-the-rest-api/troubleshooting-the-rest-api
_SERVER_ERROR = re.compile(
    r"Internal Server Error|Bad Gateway|Service Unavailable|Gateway Time-?out"
    r"|returned error: 5\d\d|\bHTTP 5\d\d\b",
    re.IGNORECASE,
)


def transient_push_failure(codes: Sequence[str], output: str) -> bool:
    """Whether a refusal of the queue's own push may pass if the same push is made again.

    A ref the remote rejected after every hook passed (GitHub answers a
    transient failure with ``[remote rejected] (failed)``), or any own refusal
    that a GitHub 5xx caused, such as the repro hook's ``lock-publish-failure``
    when the record store answered 500 (2026-11-25, c86099edda01).
    """

    return list(codes) == [REMOTE_REJECTED] or bool(_SERVER_ERROR.search(output))


def own_refusal(output: str) -> tuple[list[str], str] | None:
    """The queue's own refusal in a gate log: ``(codes, lines)``, or None (§3.5).

    The pre-push hook runs the gate hooks (prek), then the reproducibility
    check of the workspace the push comes from. When no gate hook failed and
    that check refused, the refusal is about the queue's workspace, not the
    candidates: their own pushes passed the same check on their hosts. The
    same holds when the managed hook dispatcher itself refused on this host
    (``repro hooks: …``), for example a hook installed by another ``repro``.
    """

    if _HOOK_FAILED.search(output):
        return None
    rejected = _REMOTE_REJECTED_LINE.findall(output)
    if rejected:
        # git asks the remote to update a ref only after the pre-push hook
        # passed, so the gate passed; the remote refused the queue's update.
        said = [f"remote: {line}" for line in _REMOTE_SAID.findall(output)][-10:]
        return [REMOTE_REJECTED], "\n".join([line.strip() for line in rejected] + said)
    dispatcher = [line for line in _HOOKS_LINE.findall(output) if not _HOOKS_PROVENANCE.match(line)]
    if dispatcher and not _REPRO_OK.search(output):
        # The managed dispatcher refused before or around the check: it could
        # not start or service the hook on this host (a contract mismatch
        # between the installed hook and the ``repro`` the queue's shell
        # resolves, a chained hook that cannot start). That is the queue
        # host's tooling, never a candidate's tree.
        code = "hook_contract_mismatch" if _HOOK_CONTRACT.search(output) else "repro_hooks_refused"
        return [code], "\n".join(dispatcher[-30:])
    if not _REPRO_RAN.search(output) or _REPRO_OK.search(output):
        return None
    found = [m for m in _REPRO_FAILURE.finditer(output) if m.group(1) not in ("OK", "error")]
    if not found:
        # It refused without a report line we can name (``repro check: error: …``,
        # ``lock update FAILED``): still the check's, so still the queue's.
        lines = [line for line in output.splitlines() if line.startswith("repro check: ") and not line.startswith("repro check:  ")]
        return ["repro_check_refused"], "\n".join(lines[-20:])
    codes = list(dict.fromkeys(m.group(1) for m in found))
    return codes, "\n".join(m.group(0) for m in found)


#: rustc and clippy print a location as ``--> path:line:col``; most other tools
#: start a line with ``path:line:``. prek indents a hook's output by two spaces.
_ARROW = re.compile(r"-->\s+([^\s:]+):\d+")
_LEADING = re.compile(r"^\s*([\w./-]+\.\w+):\d+[:\s]", re.MULTILINE)
_SEVERITY = re.compile(r"^\s*(error|warning)(\[|:)")


def diagnostic_paths(output: str) -> set[str]:
    paths = set(_ARROW.findall(output)) | set(_LEADING.findall(output))
    return {p.removeprefix("./") for p in paths if not p.startswith("/")}


def _owned(location: str, files: set[str]) -> bool:
    """Whether a candidate that changed ``files`` owns a diagnostic at ``location``.

    A location inside a submodule (``platform/...``) belongs to whoever moved
    that submodule's pin.
    """

    return location in files or any(location.startswith(f + "/") for f in files)


def extract_diagnostics(output: str, limit: int = 60) -> str:
    """The error and warning blocks of a gate log, or its tail."""

    lines = output.splitlines()
    picked: list[str] = []
    for i, line in enumerate(lines):
        if _SEVERITY.match(line):
            picked.extend(lines[i : i + 6])
    picked = picked or lines[-limit:]
    return "\n".join(picked[:limit])


# ==============================================================================
# systemd (§4)
# ==============================================================================


def _sd_notify(message: str) -> None:
    """sd_notify(3) without libsystemd: one datagram to $NOTIFY_SOCKET."""

    address = os.environ.get("NOTIFY_SOCKET")
    if not address:
        return
    if address.startswith("@"):
        address = "\0" + address[1:]
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as sock:
            sock.connect(address)
            sock.sendall(message.encode())
    except OSError:
        pass


def _watchdog_ping() -> None:
    _sd_notify("WATCHDOG=1")


def _end_group(pgid: int, grace: float = 10) -> None:
    """Ends what is left of process group ``pgid``: SIGTERM, then SIGKILL after ``grace`` seconds."""

    try:
        os.killpg(pgid, signal.SIGTERM)
    except (ProcessLookupError, PermissionError):
        return
    deadline = time.monotonic() + grace
    while time.monotonic() < deadline:
        try:
            os.killpg(pgid, 0)
        except (ProcessLookupError, PermissionError):
            return
        time.sleep(0.1)
    try:
        os.killpg(pgid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def _kill_group(process: subprocess.Popen) -> None:
    try:
        os.killpg(process.pid, signal.SIGTERM)
        process.wait(timeout=30)
    except (ProcessLookupError, subprocess.TimeoutExpired):
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        process.wait()


def _bot_identity() -> dict[str, str]:
    return {
        "GIT_AUTHOR_NAME": "landing queue",
        "GIT_AUTHOR_EMAIL": "landing-queue@agent-harbor.invalid",
        "GIT_COMMITTER_NAME": "landing queue",
        "GIT_COMMITTER_EMAIL": "landing-queue@agent-harbor.invalid",
    }


# ==============================================================================
# CLI
# ==============================================================================


def _default_store() -> Path:
    found = find_store(Path.cwd())
    if found is None:
        raise LandQueueError("no record store found above this directory; pass --store or clone .repro/records")
    return found


def _epoch(value: str | None) -> float | None:
    """A lease field's Unix time, or ``None`` when it is missing or not a number."""

    try:
        epoch = float(value) if value else None
    except ValueError:
        return None
    return epoch if epoch is not None and epoch == epoch and abs(epoch) < 1e11 else None


def _utc(epoch: float) -> str:
    return _dt.datetime.fromtimestamp(epoch, _dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def queue_health(store: Store, now: float, stale_seconds: float = Config.lease_stale_seconds) -> list[str]:
    """The queue's own health, as its lease publishes it in ``store``'s remote (§4).

    Readable from any host, without reaching the gate host: which instance
    holds the lease (the gate host and pid), the unit it runs as and the
    ``systemctl`` level that shows it, since when, its last heartbeat, the
    depth it last measured, and the last landing in the registry.
    """

    ref = f"refs/landing/{store.repo}/lease"
    listed = git(store.path, "ls-remote", "--", store.remote, ref).stdout.split()
    lines: list[str] = []
    if not listed:
        lines.append("landing queue: no queue instance holds the lease (none is running, or the last one stopped cleanly)")
    else:
        git(store.path, "fetch", "-q", store.remote, f"+{ref}:{ref}")
        body = git_out(store.path, "log", "-1", "--format=%B", listed[0])
        fields = dict(line.split("=", 1) for line in body.splitlines() if "=" in line)
        host, _, pid = fields.get("holder", "unknown").rpartition(":")
        where = f"gate host {host} (pid {pid})" if host else f"holder {fields.get('holder', 'unknown')}"
        unit, level = fields.get("unit"), fields.get("level")
        if unit and level == "user":
            how = f"user unit {unit} (systemctl --user status {unit})"
        elif unit:
            how = f"system unit {unit} (systemctl status {unit})"
        else:
            how = "not running under a systemd unit"
        started = _epoch(fields.get("started"))
        since = f", running since {_utc(started)}" if started is not None else ""
        beat = _epoch(fields.get("heartbeat"))
        if beat is None:
            heartbeat = "heartbeat unknown"
        else:
            age = max(0.0, now - beat)
            stale = ": STALE, the queue may be down" if age >= stale_seconds else ""
            heartbeat = f"heartbeat {age / 60:.0f} min ago{stale}"
        lines.append(f"landing queue: {where}, {how}{since}, {heartbeat}")
        depth = fields.get("depth", "")
        if depth.isascii() and depth.isdigit():
            measured = _epoch(fields.get("depth_at"))
            when = f" measured at {_utc(measured)}" if measured is not None else ""
            lines.append(f"  depth {depth} ready candidate(s){when}")
        error = fields.get("error", "").strip()
        if error:
            since = _epoch(fields.get("error_since"))
            when = f" since {_utc(since)}" if since is not None else ""
            lines.append(f"  QUEUE ERROR{when}: {error}; landing is paused and no candidate is bounced (see the gate host's journal)")
    landed = [reg for reg in store.registrations() if reg.last_landed_snapshot and reg.last_landed_at]
    if landed:
        last = max(landed, key=lambda reg: reg.last_landed_at)
        lines.append(f"  last landing: {last.branch}@{last.last_landed_snapshot[:12]} as {last.last_landed_merge[:12]} at {last.last_landed_at}")
    else:
        lines.append("  last landing: none recorded")
    return lines


def build_parser() -> argparse.ArgumentParser:
    """The command line ``main`` parses; separate so a unit file's ``ExecStart`` can be checked without running."""

    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("register", "close", "status"):
        p = sub.add_parser(name)
        p.add_argument("--store", type=Path)
        p.add_argument("--repo", default=REPO)
        p.add_argument("--branch", required=name != "status")
        if name == "register":
            p.add_argument("--session", required=True, help=(
                "the handle notices are addressed to (§5.1): its first word is sent verbatim as "
                "`ah session prompt --server <hub> <handle>`. The hub resolves a session's full Name as "
                "`ah session show --server <hub> <handle>` prints it (for a fleet session <host>:<window>, "
                "e.g. nixos-ci-bare-002:ux-ledger@agent-upgrades) or its session id; not a bare "
                "<window>@<manager>. A tmux session with no hub session behind it keeps its <host>:<window> "
                "handle, which only the queue's --remote-notify route reaches. Checked with the hub "
                "unless --unverified"))
            p.add_argument("--manager", default="", help="the manager session's handle, sent a copy of any notice the session certainly did not get (§5.1)")
            p.add_argument("--hub", default=os.environ.get("AH_LANDING_HUB") or None,
                           help="the `ah` server-catalog name of the fleet hub the handles are checked with "
                                "(required unless --unverified; the fleet's is macbook-2012)")
            p.add_argument("--ah", default="ah", help="the ah executable (split on spaces)")
            p.add_argument("--unverified", action="store_true", help="register without checking the handles with the hub")
            p.add_argument("--host", default=socket.gethostname(),
                           help="this host's name as handles qualify it, for a handle naming a tmux window here")
            p.add_argument("--tmux", default="tmux", help="the tmux executable (split on spaces)")
    run = sub.add_parser("run")
    run.add_argument("--checkout", type=Path, required=True)
    run.add_argument("--store", type=Path)
    run.add_argument("--repo", default=REPO)
    run.add_argument("--once", action="store_true")
    run.add_argument("--batch-max", type=int, default=4)
    run.add_argument("--max-staleness-hours", type=float, default=24)
    run.add_argument("--min-interval-minutes", type=float, default=0,
                     help="least time between two landings of one branch; the queue raises it while behind (§3.8)")
    run.add_argument("--interval-max-hours", type=float, default=4)
    run.add_argument("--gate-timeout-minutes", type=float, default=45)
    run.add_argument("--poll-seconds", type=float, default=30)
    run.add_argument("--state-dir", type=Path)
    run.add_argument("--metrics", type=Path)
    run.add_argument("--ah", default="ah",
                     help="the ah command that sends notices by handle (§5.1; '' sends none)")
    run.add_argument("--hub", default=os.environ.get("AH_LANDING_HUB") or None,
                     help="the ah server-catalog name of the fleet hub, for sessions on other hosts")
    run.add_argument("--host", default=socket.gethostname(),
                     help="this host's name as session handles qualify it (default: the hostname)")
    run.add_argument("--notify", default="fleet-campaign send {host} {window} {message}",
                     help="argv template that sends a notice to a session's window on this host, tried before "
                          "its daemon ('' disables)")
    # Off unless the unit asks for it: the operator's decision 7 (2026-11-17)
    # gives the queue no SSH key, and this route needs one to every host.
    run.add_argument("--remote-notify", default="",
                     help="argv template that sends a notice to a session's window on another host, tried before "
                          "the hub, e.g. 'fleet-campaign send {host} {window} {message}' (over SSH; default: none)")
    run.add_argument("--notify-check", default="fleet-campaign status {host} {window}",
                     help="argv template printing a session's pane, read after ah delivered a notice to find it "
                          "left unsubmitted in the composer (another host's only with --remote-notify; '' disables)")
    run.add_argument("--notify-check-delay", type=float, default=10,
                     help="seconds to wait after ah delivered a notice before reading the composer")
    run.add_argument("--notify-submit", default="fleet-campaign send {host} {window} --keys --force Enter",
                     help="argv template pressing Enter on a session's pane whose notice was left typed in its "
                          "composer; the pane is then read with --notify-check (another host's only with "
                          "--remote-notify; '' disables)")
    run.add_argument("--notify-submit-tries", type=int, default=3,
                     help="how many times Enter is pressed before a notice left in the composer counts as stuck "
                          "and its manager gets a copy (0: never)")
    run.add_argument("--notify-submit-wait", type=float, default=5,
                     help="seconds to wait after each Enter before reading the pane")
    run.add_argument("--migration-dir", action="append", default=None,
                     help="a directory of forward-only migrations; a candidate adding one not after the newest the "
                          "target has there bounces (repeatable; default: agent-harbor's ah-local-db directories "
                          "for --repo agent-harbor, none otherwise; '' alone: none)")
    run.add_argument("--alert-session", default=os.environ.get("AH_LANDING_ALERT") or None,
                     help="the handle of the session told of a queue error (its own push refused, §3.5)")
    run.add_argument("--no-lock-records", action="store_true")
    run.add_argument("--no-lease", action="store_true")
    run.add_argument("--no-hold", action="store_true",
                     help="never hold the target while gating (§3.9); for a repository none of whose hooks read holds")
    run.add_argument("--no-gate-lease", action="store_true",
                     help="run the gate's push without a RunQuota lease (§3.3, \"The gate's lease\")")
    run.add_argument("--gate-lease-memory", default=GATE_LEASE_MEMORY,
                     help=f"the memory the gate's lease reserves, as runquota --mem takes it (default: {GATE_LEASE_MEMORY})")
    run.add_argument("--gate-lease-width", default=GATE_LEASE_WIDTH,
                     help=f"the gate's CPU width range, MIN[:PREF] (default: {GATE_LEASE_WIDTH})")
    run.add_argument("--app-key", type=Path, default=_default_app_key(),
                     help="the landing-queue GitHub App's private key (default: $CREDENTIALS_DIRECTORY/github-app.pem)")
    sub.add_parser("pre-push-check")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)

    try:
        if args.command == "pre-push-check":
            reason = pre_push_check(dict(os.environ), Path.cwd())
            if reason:
                print(reason, file=sys.stderr)
                return 1
            return 0
        store = Store(args.store or _default_store(), args.repo)
        if args.command == "register":
            if not args.unverified:
                refusal = _verify_handles(args.ah.split(), args.hub, {"session": args.session, "manager": args.manager},
                                          host=args.host, tmux=args.tmux.split())
                if refusal:
                    print(f"land-queue: not registered: {refusal}", file=sys.stderr)
                    return 1
            by = os.environ.get("USER", "") + "@" + socket.gethostname()
            reg = register(store, args.branch, args.session, by, manager=args.manager)
            print(f"registered {reg.repo} {reg.branch} -> {reg.session}" + (f" (manager {reg.manager})" if reg.manager else ""))
            # A warning, not a refusal: a manager may register from its own
            # checkout, not the one the session pushes from.
            for problem in push_setup_problems(Path.cwd()):
                print(f"land-queue: warning: {problem}", file=sys.stderr)
        elif args.command == "close":
            close(store, args.branch)
            print(f"closed {args.repo} {args.branch}")
        elif args.command == "status":
            store.refresh()
            if not args.branch:
                for line in queue_health(store, time.time()):
                    print(line)
            for reg in store.registrations():
                if args.branch and reg.branch != args.branch:
                    continue
                landed = f"landed {reg.last_landed_snapshot[:12]} as {reg.last_landed_merge[:12]} at {reg.last_landed_at}" if reg.last_landed_snapshot else "nothing landed yet"
                print(f"{reg.branch} [{reg.state}] {reg.session}: {landed}")
                bounces = sorted((store.root / "bounces" / reg.branch).glob("*.toml"), key=lambda p: p.stat().st_mtime)
                for path in bounces[-3:]:
                    data = tomllib.loads(path.read_text(encoding="utf-8"))
                    print(f"  bounced {data['snapshot'][:12]} at {data['at']}: {data['reason']}")
        elif args.command == "run":
            gate_lease = None
            if not args.no_gate_lease:
                gate_lease = gate_lease_prefix(memory=args.gate_lease_memory, width=args.gate_lease_width)
                if gate_lease is None:
                    print("land-queue: warning: no runquota with the jobserver verb on PATH; "
                          "gates run without a RunQuota lease", file=sys.stderr)
            config = Config(
                checkout=args.checkout.resolve(),
                store=store.path.resolve(),
                repo=args.repo,
                batch_max=args.batch_max,
                max_staleness=args.max_staleness_hours * 3600,
                min_interval=args.min_interval_minutes * 60,
                interval_max=args.interval_max_hours * 3600,
                gate_timeout=args.gate_timeout_minutes * 60,
                poll_seconds=args.poll_seconds,
                state_dir=args.state_dir,
                metrics_path=args.metrics,
                ah=args.ah.split() if args.ah else None,
                hub=args.hub,
                host=args.host,
                notify=args.notify.split() if args.notify else None,
                remote_notify=args.remote_notify.split() if args.remote_notify else None,
                notify_check=args.notify_check.split() if args.notify_check else None,
                notify_check_delay=args.notify_check_delay,
                notify_submit=args.notify_submit.split() if args.notify_submit else None,
                notify_submit_tries=args.notify_submit_tries,
                notify_submit_wait=args.notify_submit_wait,
                migration_dirs=migration_dirs_for(args.repo, args.migration_dir),
                alert=args.alert_session,
                lock_command=None if args.no_lock_records else ["repro", "workspace", "lock"],
                use_lease=not args.no_lease,
                hold=not args.no_hold,
                app_key=args.app_key,
                gate_lease=gate_lease,
            )
            Queue(config).run(once=args.once)
    except LandQueueError as error:
        print(f"land-queue: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
