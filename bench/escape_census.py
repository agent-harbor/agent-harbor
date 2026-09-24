#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Decompose AgentHarborFS adapter traffic by *why* it reached the adapter.

The question
------------
In ``agentharborfs-interpose`` mode the design premise
(``specs/Sandboxing/Local-Sandboxing-on-Windows.md``, "subst is NOT the
primary isolation mechanism") is that the interpose shim's hook coverage
isolates the sandbox and the section 5.8 per-process DOS device map is only a
fail-closed safety net.  The net nevertheless carries most of the shipping
posture's cost (``docs/AgentHarborFS-Overhead-Research-Log.md``), and because
it points at a *working* overlay a gap in hook coverage is invisible: the
traffic silently succeeds.

This tool joins two records that each see half of the picture:

* the WinFsp adapter's **escape census** (``AGENTHARBORFS_WINFSP_OP_CENSUS``,
  ``crates/agentharborfs-winfsp-host/src/op_counters.rs``): every adapter
  operation, keyed by *originating process id* and virtual path, with the
  image and parent of every originating process;
* the interpose shim's **per-process hook logs**
  (``AGENTHARBORFS_INTERPOSE_LOG_DIR``,
  ``crates/agentharborfs-interpose-shim/src/windows/log.rs``): every object
  each shimmed process named through a hook, and whether that process bound
  the sandbox's private device map.

and attributes every adapter operation to exactly one :data:`CAUSES` entry.
The join is at **(pid, path)** granularity, not by path alone, for the reason
the census module documents: a ``bash`` that stats ``gcc.exe`` while
searching ``PATH`` must not launder the kernel's later image open of the same
file.

Usage::

    python3 bench/escape_census.py --census census.tsv --shim-logs DIR \\
        [--counters counters.txt] [--top 15] [--json out.json]

The report is plain text on stdout; ``--json`` also writes the full
decomposition for machine consumption.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterable

# --------------------------------------------------------------------------
# Causes, in the order the report prints them.  Every adapter operation lands
# in exactly one, so the per-cause totals sum to the census total (checked).
# --------------------------------------------------------------------------

CLASSIFIED = "classified"
"""The originating process's shim named this object through a *file* hook.
The traffic is the documented section 5.10 consequence: the shim decided (usually
``req=passthrough``) and the real API it then called resolved through the
map into the adapter.  Not an escape."""

SPAWN_IMAGE = "spawn-image"
"""The object is the image of a process the originating process created (or
was named by it only through a *process* hook: ``SearchPath*``,
``GetBinaryType*``).  The adapter traffic is the kernel opening the new
process's image inside ``NtCreateUserProcess`` in the creator's context -- an
operation no user-mode hook can re-route, because the kernel performs it."""

LOADER_IMAGE = "loader-image"
"""An image-shaped object (``.exe``/``.dll``/...) no hook named, touched by a
shimmed process or by handle: the loader mapping a DLL -- above all the
injected shim DLL itself, which the loader maps before any hook exists."""

SHIMMED_OTHER = "shimmed-unhooked-other"
"""A shimmed process touched a non-image object that its shim never named.
This is the hook-coverage gap the census exists to find."""

UNSHIMMED_IN_TREE = "unshimmed-in-sandbox-tree"
"""The originating process has no shim log but descends from a shimmed
process: a sandbox process the shim was not injected into (or whose log
could not be opened)."""

UNSHIMMED_OUTSIDE = "unshimmed-outside-sandbox-tree"
"""The originating process is not in the sandbox tree at all -- antivirus,
the search indexer, the ``System`` process, the launcher.  Not sandbox
traffic; it reaches the adapter because the mount is a real volume."""

HANDLE_NAMED = "handle-scoped-named"
"""A handle-scoped callback (``read``/``get_file_info``/``read_directory``/
``write``), for which WinFsp exposes no originating pid, on an object *some*
shim named.  Judged by path alone -- the lenient direction."""

HANDLE_UNNAMED = "handle-scoped-unnamed"
"""A handle-scoped callback on an object no shim ever named."""

STARTUP_DIRECTORY = "startup-directory"
"""An open (no data, no enumeration) of a workspace directory, from a sandbox
process, that no hook named -- and the handle-scoped queries on the same
directory.  The shape of a process's current-directory handle, which ntdll
opens while initialising the process, before the shim DLL is loaded.  An
escape by construction, and a bounded one: one directory per process."""

HANDLE_SPAWN_IMAGE = "handle-scoped-spawn-image"
"""The handle-scoped half of :data:`SPAWN_IMAGE`: reads and queries on the
image file of a spawned process -- section creation and page-ins on the
handle the kernel opened inside ``NtCreateUserProcess``.  An upper bound:
any hooked stat of the same file is folded in."""

SHIM_INTERNAL = "shim-internal"
"""A shimmed process touched a proper ancestor directory of a path its own
shim worked on internally: one its classifier looked up (the
``hook=shim:short-name-lookup`` log line; ``hook=shim:GetLongPathNameW`` from
shims before 2026-09-24, which canonicalised every path that way), or the
materialised copy of a workspace executable (``req=ExecMaterialize``).  A
lookup opens and enumerates the parent of the component it resolves, and the
materialiser creates its staging directories; both run inside a hook, so their
nested opens pass the hooks' re-entrancy guard unlogged.  Not an escape: it is
the shim's own I/O -- traffic the shim *generates*, on the redirected drive."""

HANDLE_SHIM_INTERNAL = "handle-scoped-shim-internal"
"""The handle-scoped half of :data:`SHIM_INTERNAL`: ``read_directory`` /
``get_file_info`` on an ancestor of some shim-canonicalized path that no hook
ever named."""

NON_BRANCH = "non-branch"
"""A virtual path outside ``\\branches\\<id>\\`` (the volume root, the control
file): adapter plumbing, not workspace-drive traffic."""

CAUSES = [
    CLASSIFIED,
    SPAWN_IMAGE,
    HANDLE_SPAWN_IMAGE,
    LOADER_IMAGE,
    STARTUP_DIRECTORY,
    SHIMMED_OTHER,
    UNSHIMMED_IN_TREE,
    UNSHIMMED_OUTSIDE,
    HANDLE_NAMED,
    SHIM_INTERNAL,
    HANDLE_SHIM_INTERNAL,
    HANDLE_UNNAMED,
    NON_BRANCH,
]

HOOKED_CAUSES = {CLASSIFIED, HANDLE_NAMED}
"""Traffic a hook classified and handed back to the real API."""

SHIM_SELF_CAUSES = {SHIM_INTERNAL, HANDLE_SHIM_INTERNAL}
"""Traffic the shim's own classifier generated."""

ESCAPE_CAUSES = {SPAWN_IMAGE, HANDLE_SPAWN_IMAGE, LOADER_IMAGE, STARTUP_DIRECTORY, SHIMMED_OTHER, UNSHIMMED_IN_TREE, HANDLE_UNNAMED}
"""Causes that are traffic from the sandbox tree which **never entered a
hook** -- the residue the device map is currently absorbing."""

OUTSIDE_CAUSES = {UNSHIMMED_OUTSIDE, NON_BRANCH}
"""Not sandbox traffic at all."""

GROUPS = [
    ("hook-classified (section 5.10 hand-back)", HOOKED_CAUSES),
    ("shim self-inflicted (own I/O)", SHIM_SELF_CAUSES),
    ("never entered a hook (escapes)", ESCAPE_CAUSES),
    ("outside the sandbox tree / plumbing", OUTSIDE_CAUSES),
]
assert set().union(*(g for _, g in GROUPS)) == set(CAUSES)

PROCESS_HOOKS = {
    "CreateProcessW",
    "CreateProcessA",
    "CreateProcessAsUserW",
    "CreateProcessAsUserA",
    "CreateProcess",
    "SearchPathW",
    "SearchPathA",
    "GetBinaryTypeW",
    "GetBinaryTypeA",
    "GetModuleFileNameW",
    "GetModuleFileNameA",
}
"""Hooks that name an executable without routing a file open."""

IMAGE_SUFFIXES = (".exe", ".dll", ".mui", ".manifest", ".local", ".sys", ".drv", ".ocx", ".cpl")
"""The loader's inputs: executables, their DLL closure, the resource
satellites (``.mui``) and the side-by-side probes (``.manifest``/``.local``)."""


def is_image_shaped(path: str) -> bool:
    return path.lower().endswith(IMAGE_SUFFIXES)


# --------------------------------------------------------------------------
# Path normalisation -- the join key.
# --------------------------------------------------------------------------

_DRIVE_RE = re.compile(r"^[A-Za-z]:")


def drive_relative_key(raw: str) -> str | None:
    """Fold any spelling of an object on the redirected drive to its
    drive-relative, lower-cased, backslash form.

    The adapter names ``\\branches\\<id>\\x\\y``; the shim logs whatever the
    application passed -- ``D:\\x\\y``, ``\\??\\D:\\x\\y``, ``\\\\?\\D:\\x\\y``
    or ``D:/x/y``.  Returns ``None`` for spellings with no drive-relative
    tail (relative names, ``-``, UNC, ``X:foo``), which must never be
    treated as a match.

    Kept in lock-step with ``drive_relative_key`` in
    ``crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs``;
    ``bench/test_escape_census.py`` pins the same cases.
    """
    s = raw.strip()
    if not s or s == "-":
        return None
    for prefix in ("\\??\\", "\\\\?\\", "\\\\.\\"):
        if s.startswith(prefix):
            s = s[len(prefix):]
            break
    if s.startswith("\\branches\\") or s.startswith("\\branches/"):
        rest = s[len("\\branches\\"):]
        cut = min((i for i in (rest.find("\\"), rest.find("/")) if i >= 0), default=-1)
        if cut < 0:
            return "\\"
        return _without_trailing_separator("\\" + rest[cut + 1:].replace("/", "\\").lower())
    if _DRIVE_RE.match(s):
        tail = s[2:].replace("/", "\\")
        if not tail:
            return "\\"
        if not tail.startswith("\\"):
            return None
        return _without_trailing_separator(tail.lower())
    return None


def _without_trailing_separator(key: str) -> str:
    """``\\a\\b\\`` names the same directory as ``\\a\\b`` -- the adapter
    never reports the trailing separator, while a caller probing a
    directory (``GetFileAttributesW("…\\bin\\")``, gcc's ``bin/../lib/gcc/``
    after normalisation) often passes one.  The root stays ``\\``."""
    return key.rstrip("\\") or "\\"


def image_key(image: str) -> str | None:
    r"""Join key for a process IMAGE path, from either record.

    The census host resolves images with ``QueryFullProcessImageNameW`` in
    its *own* namespace, where an image opened through the redirected drive
    letter is a path into the mount (``<mount>\branches\<id>\x\y.exe``,
    or its ``\Device\...`` form).  The shim's ``dll-loaded`` line reports the
    sandbox-side spelling (``D:\x\y.exe``).  Both must fold to ``\x\y.exe``.
    """
    spelled = image.replace("/", "\\")
    marker = spelled.lower().find("\\branches\\")
    if marker >= 0:
        return drive_relative_key(spelled[marker:])
    return drive_relative_key(spelled)


def proper_ancestors(key: str) -> list[str]:
    r"""``\a\b\c`` -> ``[\, \a, \a\b]``: the directories a classifier
    lookup (``GetLongPathNameW`` in older shims) may open while resolving
    ``key``."""
    parts = [p for p in key.split("\\") if p]
    return ["\\" + "\\".join(parts[:i]) for i in range(len(parts))]


# --------------------------------------------------------------------------
# The census.
# --------------------------------------------------------------------------


@dataclass
class CensusRow:
    total: int
    passthrough: int
    overlay: int
    pid: int
    per_op: dict[str, int]
    path: str


@dataclass
class Census:
    headers: dict[str, str] = field(default_factory=dict)
    totals: dict[str, int] = field(default_factory=dict)
    # pid -> (parent pid or None, image path)
    processes: dict[int, tuple[int | None, str]] = field(default_factory=dict)
    rows: list[CensusRow] = field(default_factory=list)


def parse_census(path: Path) -> Census:
    census = Census()
    in_rows = False
    with path.open(encoding="utf-8", errors="replace") as fh:
        for line in fh:
            line = line.rstrip("\r\n")
            if line == "# rows":
                in_rows = True
                continue
            if not line or line.startswith("#"):
                continue
            if not in_rows:
                key, sep, value = line.partition("=")
                if not sep:
                    continue
                if key == "census_pid_image":
                    parts = value.split("\t")
                    if len(parts) == 3:
                        pid_s, ppid_s, image = parts
                        ppid = int(ppid_s) if ppid_s.isdigit() else None
                    else:  # pre-parent-pid format: <pid>\t<image>
                        pid_s, image = parts[0], parts[-1]
                        ppid = None
                    if pid_s.isdigit():
                        census.processes[int(pid_s)] = (ppid, image)
                    continue
                if key.startswith("census_total_"):
                    census.totals[key[len("census_total_"):]] = int(value or 0)
                census.headers[key] = value
                continue
            f = line.split("\t")
            if len(f) != 6:
                continue
            per_op = {}
            for kv in filter(None, f[4].split(",")):
                k, _, v = kv.partition("=")
                per_op[k] = int(v or 0)
            census.rows.append(
                CensusRow(int(f[0]), int(f[1]), int(f[2]), int(f[3]), per_op, f[5])
            )
    return census


def branch_of(path: str) -> str | None:
    r"""The branch id of a virtual path (``\branches\<id>\...``), else None."""
    prefix = "\\branches\\"
    if not path.startswith(prefix):
        return None
    return path[len(prefix):].split("\\", 1)[0] or None


def branch_totals(census: Census) -> dict[str, int]:
    """Adapter operations per branch.  One host serves every sandbox session
    that reaches its mount, and each session gets its own branch, so a
    census with more than one branch is more than one session."""
    out: dict[str, int] = Counter()
    for row in census.rows:
        b = branch_of(row.path)
        if b:
            out[b] += row.total
    return dict(out)


def restrict_to_branch(census: Census, branch: str) -> Census:
    """Keep the rows of one branch plus the non-branch plumbing rows.  The
    ``census_total_*`` headers are recomputed so the identity check
    compares like with like -- it is then no longer comparable with the
    aggregate counters, which cover every branch."""
    kept = [r for r in census.rows if branch_of(r.path) in (branch, None)]
    totals: Counter = Counter()
    for r in kept:
        for op, n in r.per_op.items():
            totals[op] += n
    return Census(
        headers=dict(census.headers, restricted_to_branch=branch),
        totals={op: totals.get(op, 0) for op in census.totals},
        processes=census.processes,
        rows=kept,
    )


def parse_counters(path: Path) -> dict[str, int]:
    out: dict[str, int] = {}
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        if line.startswith("#"):
            continue
        k, sep, v = line.partition("=")
        if sep and v.isdigit():
            out[k] = int(v)
    return out


# --------------------------------------------------------------------------
# The shim's per-process logs.
# --------------------------------------------------------------------------

SHIM_CANONICALIZE_HOOKS = ("shim:short-name-lookup", "shim:GetLongPathNameW")
r"""The shim's log names for its own classifier's file-system lookups.

``shim:short-name-lookup`` (since 2026-09-24) is one line per 8.3 short-name
lookup the shim's ``windows/short_names.rs`` makes; ``raw`` is the spelling it
opened, which is the host volume's ``\\?\Volume{...}`` name whenever the drive
is redirected, so those lines normally attribute nothing.
``shim:GetLongPathNameW`` is the unconditional canonicalisation it replaced,
kept so logs from older shims still attribute correctly."""

_LOG_NAME_RE = re.compile(r"^agentharborfs-shim-(?P<image>.+)-(?P<pid>\d+)\.log$")
_LINE_PID_RE = re.compile(r" pid=(\d+) tid=\d+ ")
_DEVICE_MAP_STATUS_RE = re.compile(r" device-map status pid=\d+ status=(\S+)")
_DLL_LOADED_RE = re.compile(r" dll-loaded pid=(\d+) ppid=(\d+) exe=(.*?) cmdline=")


@dataclass
class ShimProcess:
    pid: int
    image: str
    ppid: int | None = None
    exe: str | None = None
    # "bound" / "failed" / "not-configured", from the shim's
    # `device-map status` line; None when the log carries no such line
    # (a shim predating it, or a process whose log could not be opened).
    device_map: str | None = None
    hook_lines: int = 0


@dataclass
class ShimInventory:
    processes: dict[int, ShimProcess] = field(default_factory=dict)
    # (pid, key) -> set of hook names that named it
    hooks_by_object: dict[tuple[int, str], set[str]] = field(default_factory=lambda: defaultdict(set))
    # (pid, key) -> Counter of req kinds
    reqs_by_object: dict[tuple[int, str], Counter] = field(default_factory=lambda: defaultdict(Counter))
    # key -> any pid named it through a file hook
    named_anywhere: set[str] = field(default_factory=set)
    # pid -> proper ancestors of every path that pid's shim looked up for
    # classification (`SHIM_CANONICALIZE_HOOKS`)
    canon_ancestors: dict[int, set[str]] = field(default_factory=lambda: defaultdict(set))
    canon_ancestors_anywhere: set[str] = field(default_factory=set)
    # workspace roots from the shims' `init pid= pipe= workdir=` lines
    workdirs: set[str] = field(default_factory=set)
    # One (pid, log-file image, status) per `device-map status` line, i.e.
    # per shim initialisation.  Counted per INSTANCE rather than per pid:
    # a whole-build run reuses pids (1 421 of ~2 200 in one Nim bootstrap
    # had more than one log file), so a per-pid tally lets a later bound
    # process overwrite an earlier unbound one.
    bind_instances: list[tuple[int, str, str]] = field(default_factory=list)
    lines: int = 0


def _field(line: str, key: str, next_key: str | None) -> str | None:
    """Extract `key=<value>` whose value may contain spaces, ending at
    ` <next_key>=` (or end of line)."""
    start = line.find(f" {key}=")
    if start < 0:
        return None
    start += len(key) + 2
    if next_key is None:
        return line[start:]
    end = line.find(f" {next_key}=", start)
    return line[start:end] if end >= 0 else None


def harvest_shim_logs(log_dir: Path) -> ShimInventory:
    inv = ShimInventory()
    for entry in sorted(log_dir.iterdir()) if log_dir.is_dir() else []:
        m = _LOG_NAME_RE.match(entry.name)
        if not m:
            continue
        file_pid = int(m.group("pid"))
        inv.processes.setdefault(file_pid, ShimProcess(file_pid, m.group("image").lower()))
        with entry.open(encoding="utf-8", errors="replace") as fh:
            for line in fh:
                inv.lines += 1
                line = line.rstrip("\r\n")
                pm = _LINE_PID_RE.search(line)
                pid = int(pm.group(1)) if pm else file_pid
                proc = inv.processes.setdefault(pid, ShimProcess(pid, m.group("image").lower()))
                if " hook=" not in line:
                    dm = _DLL_LOADED_RE.search(line)
                    if dm:
                        proc.ppid = int(dm.group(2))
                        proc.exe = dm.group(3)
                    elif " device-map status pid=" in line:
                        sm = _DEVICE_MAP_STATUS_RE.search(line)
                        if sm:
                            proc.device_map = sm.group(1)
                            inv.bind_instances.append((pid, m.group("image").lower(), sm.group(1)))
                    elif "failed to bind private device map" in line:
                        proc.device_map = "failed"
                    elif " init pid=" in line and " workdir=" in line:
                        wd = drive_relative_key(_field(line, "workdir", None) or "")
                        if wd:
                            inv.workdirs.add(wd)
                    continue
                proc.hook_lines += 1
                hook = _field(line, "hook", "raw") or "?"
                raw = _field(line, "raw", "resolved") or ""
                resolved = _field(line, "resolved", "req") or ""
                req_rest = _field(line, "req", None) or ""
                req = req_rest.split(" ", 1)[0]
                if hook in SHIM_CANONICALIZE_HOOKS:
                    key = drive_relative_key(raw)
                    if key is not None:
                        for anc in proper_ancestors(key):
                            inv.canon_ancestors[pid].add(anc)
                            inv.canon_ancestors_anywhere.add(anc)
                    continue
                if req == "ExecMaterialize":
                    key = drive_relative_key(resolved)
                    if key is not None:
                        for anc in proper_ancestors(key):
                            inv.canon_ancestors[pid].add(anc)
                            inv.canon_ancestors_anywhere.add(anc)
                for candidate in (raw, resolved):
                    key = drive_relative_key(candidate)
                    if key is None:
                        continue
                    inv.hooks_by_object[(pid, key)].add(hook)
                    inv.reqs_by_object[(pid, key)][req] += 1
                    if hook not in PROCESS_HOOKS:
                        inv.named_anywhere.add(key)
    return inv


# --------------------------------------------------------------------------
# Classification.
# --------------------------------------------------------------------------


def _in_sandbox_tree(pid: int, census: Census, inv: ShimInventory, cache: dict[int, bool]) -> bool:
    """Does `pid` descend from a shimmed process?  Walks parents recorded by
    the census host (for unshimmed pids) and by the shims' `dll-loaded`
    lines, bounded against cycles from pid reuse."""
    if pid in cache:
        return cache[pid]
    seen = set()
    cur: int | None = pid
    result = False
    while cur is not None and cur not in seen and len(seen) < 64:
        seen.add(cur)
        if cur != pid and cur in inv.processes:
            result = True
            break
        if cur in cache and cur != pid:
            result = cache[cur]
            break
        parent = None
        if cur in inv.processes and inv.processes[cur].ppid is not None:
            parent = inv.processes[cur].ppid
        elif cur in census.processes:
            parent = census.processes[cur][0]
        cur = parent if parent not in (None, 0) else None
    cache[pid] = result
    return result


def image_of(pid: int, census: Census, inv: ShimInventory) -> str:
    if pid in inv.processes:
        exe = inv.processes[pid].exe
        if exe:
            return os.path.basename(exe.replace("\\", "/")).lower()
        return inv.processes[pid].image
    if pid in census.processes:
        image = census.processes[pid][1]
        if image.startswith("<"):
            return image
        return os.path.basename(image.replace("\\", "/")).lower()
    return "<unknown>"


def spawned_images(census: Census, inv: ShimInventory) -> dict[int, set[str]]:
    """creator pid -> image keys of the processes it created.

    The kernel opens a new process's image inside ``NtCreateUserProcess`` in
    the **creator's** context, so WinFsp attributes that open to the parent,
    not to the child.  Both records know parent/child pairs: the shim's
    ``dll-loaded ppid= exe=`` line for shimmed children, the census host's
    process table for every originating process.
    """
    out: dict[int, set[str]] = defaultdict(set)
    for proc in inv.processes.values():
        if proc.ppid and proc.exe:
            key = image_key(proc.exe)
            if key:
                out[proc.ppid].add(key)
    for pid, (ppid, image) in census.processes.items():
        if ppid:
            key = image_key(image)
            if key:
                out[ppid].add(key)
    return out


@dataclass
class _Context:
    census: Census
    inv: ShimInventory
    spawned: dict[int, set[str]]
    spawned_anywhere: set[str]
    tree_cache: dict[int, bool] = field(default_factory=dict)
    # Keys a pid-attributed row was attributed to STARTUP_DIRECTORY for; the
    # same directory's handle-scoped queries follow it.
    startup_dirs: set[str] = field(default_factory=set)


_OPEN_ONLY = {"open", "get_security_by_name"}


def _under_workdir(key: str, workdirs: set[str]) -> bool:
    return any(key == wd or key.startswith(wd + "\\") for wd in workdirs)


def classify_row(row: CensusRow, ctx: _Context) -> str:
    census, inv = ctx.census, ctx.inv
    key = drive_relative_key(row.path)
    if key is None:
        return NON_BRANCH
    if row.pid == 0:
        # The image of any spawned process first: its handle-scoped reads
        # are the section creation and page-ins the kernel performs on the
        # image handle, which a PATH-search stat elsewhere would otherwise
        # launder into HANDLE_NAMED.  Same upper-bound convention as
        # SPAWN_IMAGE below.
        if key in ctx.spawned_anywhere:
            return HANDLE_SPAWN_IMAGE
        if key in inv.named_anywhere:
            return HANDLE_NAMED
        if key in inv.canon_ancestors_anywhere:
            return HANDLE_SHIM_INTERNAL
        if key in ctx.startup_dirs:
            return STARTUP_DIRECTORY
        if is_image_shaped(key):
            return LOADER_IMAGE
        return HANDLE_UNNAMED
    # Checked BEFORE the file-hook join, on purpose.  A `bash` that stats
    # `gcc.exe` while searching PATH names it through a file hook, and the
    # kernel's image open of the same file moments later is attributed to
    # the same `bash` pid.  Crediting the row as `classified` would launder
    # the image open; crediting it here folds the (small) classified stat
    # into the spawn instead, so SPAWN_IMAGE is an upper bound on image-open
    # traffic and CLASSIFIED a lower bound on hooked traffic -- the
    # conservative direction for the question asked.
    if key in ctx.spawned.get(row.pid, ()):
        return SPAWN_IMAGE
    hooks = inv.hooks_by_object.get((row.pid, key))
    if hooks:
        if hooks - PROCESS_HOOKS:
            return CLASSIFIED
        return SPAWN_IMAGE
    if key in inv.canon_ancestors.get(row.pid, ()):
        return SHIM_INTERNAL
    shimmed = row.pid in inv.processes
    if not shimmed and not _in_sandbox_tree(row.pid, census, inv, ctx.tree_cache):
        return UNSHIMMED_OUTSIDE
    if not is_image_shaped(key) and _under_workdir(key, inv.workdirs) and set(row.per_op) <= _OPEN_ONLY:
        ctx.startup_dirs.add(key)
        return STARTUP_DIRECTORY
    if not shimmed:
        return UNSHIMMED_IN_TREE
    return LOADER_IMAGE if is_image_shaped(key) else SHIMMED_OTHER


@dataclass
class Decomposition:
    by_cause: dict[str, dict[str, int]]
    rows_by_cause: dict[str, list[CensusRow]]
    total_ops: int
    passthrough_ops: int
    overlay_ops: int


def decompose(census: Census, inv: ShimInventory) -> Decomposition:
    by_cause = {c: {"ops": 0, "passthrough": 0, "overlay": 0, "rows": 0} for c in CAUSES}
    rows_by_cause: dict[str, list[CensusRow]] = {c: [] for c in CAUSES}
    spawned = spawned_images(census, inv)
    ctx = _Context(census, inv, spawned, set().union(*spawned.values()) if spawned else set())
    # pid-attributed rows first: their STARTUP_DIRECTORY verdicts feed the
    # handle-scoped pass (a current-directory handle is also queried by
    # handle).
    ordered = [r for r in census.rows if r.pid != 0] + [r for r in census.rows if r.pid == 0]
    for row in ordered:
        cause = classify_row(row, ctx)
        b = by_cause[cause]
        b["ops"] += row.total
        b["passthrough"] += row.passthrough
        b["overlay"] += row.overlay
        b["rows"] += 1
        rows_by_cause[cause].append(row)
    total = sum(r.total for r in census.rows)
    assert sum(b["ops"] for b in by_cause.values()) == total
    return Decomposition(
        by_cause,
        rows_by_cause,
        total,
        sum(r.passthrough for r in census.rows),
        sum(r.overlay for r in census.rows),
    )


# --------------------------------------------------------------------------
# Report.
# --------------------------------------------------------------------------


def _pct(n: int, d: int) -> str:
    return f"{100.0 * n / d:5.1f} %" if d else "   n/a"


def _dir_of(key: str, depth: int) -> str:
    parts = [p for p in key.split("\\") if p]
    return "\\" + "\\".join(parts[:depth]) if parts else "\\"


def render_report(
    census: Census,
    inv: ShimInventory,
    dec: Decomposition,
    counters: dict[str, int] | None,
    top: int,
) -> str:
    out: list[str] = []
    w = out.append
    w("=== AgentHarborFS escape census ===")
    w(
        f"census rows={len(census.rows)} dropped_ops={census.headers.get('census_dropped_ops')} "
        f"dropped_paths={census.headers.get('census_dropped_paths')} "
        f"originating processes={len(census.processes)}"
    )
    w(f"shim logs: {len(inv.processes)} shimmed processes, {inv.lines} lines")
    if counters is not None:
        w("identity (census per-op total == aggregate counter):")
        for op, censused in sorted(census.totals.items()):
            agg = counters.get(op)
            w(f"  {op:24} census={censused:>10} aggregate={agg!s:>10} {'OK' if agg == censused else 'MISMATCH'}")

    w("")
    if inv.bind_instances:
        bound = Counter(status for _, _, status in inv.bind_instances)
        w(
            f"device-map binding, per shim instance ({len(inv.bind_instances)} instances in "
            f"{len(inv.processes)} pids): " + ", ".join(f"{k}={v}" for k, v in sorted(bound.items()))
        )
        unbound_images = Counter(img for _, img, status in inv.bind_instances if status != "bound")
        if unbound_images:
            w("  unbound, by image: " + ", ".join(f"{k}={v}" for k, v in unbound_images.most_common(top)))
    else:
        w(
            "device-map binding: no `device-map status` lines (a shim predating them, or "
            "logs that could not be opened)"
        )
    w("")
    w(f"adapter operations: total={dec.total_ops}  passthrough={dec.passthrough_ops}  overlay={dec.overlay_ops}")
    w("")
    w(f"{'cause':32} {'ops':>10} {'share':>8} {'passthrough':>12} {'overlay':>10} {'rows':>8}  escape?")
    for cause in CAUSES:
        b = dec.by_cause[cause]
        if not b["rows"]:
            continue
        w(
            f"{cause:32} {b['ops']:>10} {_pct(b['ops'], dec.total_ops):>8} {b['passthrough']:>12} "
            f"{b['overlay']:>10} {b['rows']:>8}  {'ESCAPE' if cause in ESCAPE_CAUSES else ''}"
        )
    w("")
    for title, group in GROUPS:
        ops = sum(dec.by_cause[c]["ops"] for c in group)
        pt = sum(dec.by_cause[c]["passthrough"] for c in group)
        w(f"= {title:44} {ops:>10} {_pct(ops, dec.total_ops):>8}   passthrough={pt} ({_pct(pt, dec.passthrough_ops).strip()} of passthrough)")

    for cause in CAUSES:
        rows = dec.rows_by_cause[cause]
        if not rows:
            continue
        w("")
        w(f"--- {cause}: {len(rows)} rows, {dec.by_cause[cause]['ops']} ops ---")
        by_image: Counter = Counter()
        by_dir: Counter = Counter()
        by_ext: Counter = Counter()
        by_op: Counter = Counter()
        for r in rows:
            by_image[image_of(r.pid, census, inv) if r.pid else "<handle-scoped>"] += r.total
            key = drive_relative_key(r.path) or r.path
            by_dir[_dir_of(key, 3)] += r.total
            base = key.rsplit("\\", 1)[-1]
            by_ext[os.path.splitext(base)[1] or "<none>"] += r.total
            for op, n in r.per_op.items():
                by_op[op] += n
        w("  by process image: " + ", ".join(f"{k}={v}" for k, v in by_image.most_common(top)))
        w("  by top-level dir: " + ", ".join(f"{k}={v}" for k, v in by_dir.most_common(top)))
        w("  by extension:     " + ", ".join(f"{k}={v}" for k, v in by_ext.most_common(top)))
        w("  by callback:      " + ", ".join(f"{k}={v}" for k, v in by_op.most_common()))
        if cause == CLASSIFIED:
            reqs: Counter = Counter()
            for r in rows:
                key = drive_relative_key(r.path)
                for req, n in inv.reqs_by_object.get((r.pid, key or ""), Counter()).items():
                    reqs[req] += n
            w("  shim req kinds naming these objects (hook-line counts): "
              + ", ".join(f"{k}={v}" for k, v in reqs.most_common(top)))
        w("  top objects:")
        for r in sorted(rows, key=lambda r: (-r.total, r.path))[:top]:
            img = image_of(r.pid, census, inv) if r.pid else "-"
            w(f"    {r.total:>8} pt={r.passthrough:<7} ov={r.overlay:<7} pid={r.pid:<6} {img:22} {drive_relative_key(r.path) or r.path}")
    return "\n".join(out) + "\n"


def decomposition_json(census: Census, inv: ShimInventory, dec: Decomposition) -> dict:
    return {
        "total_ops": dec.total_ops,
        "passthrough_ops": dec.passthrough_ops,
        "overlay_ops": dec.overlay_ops,
        "by_cause": dec.by_cause,
        "groups": {
            title: sum(dec.by_cause[c]["ops"] for c in group) for title, group in GROUPS
        },
        "escape_ops": sum(dec.by_cause[c]["ops"] for c in ESCAPE_CAUSES),
        "shimmed_processes": len(inv.processes),
        "device_map": dict(Counter(status for _, _, status in inv.bind_instances)),
    }


def main(argv: Iterable[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--census", type=Path, required=True)
    ap.add_argument("--shim-logs", type=Path, required=True)
    ap.add_argument("--counters", type=Path)
    ap.add_argument("--top", type=int, default=15)
    ap.add_argument("--json", type=Path)
    ap.add_argument(
        "--branch",
        help="restrict to rows of this branch id (the host serves every session that "
        "reaches its mount; see branch_totals in the report)",
    )
    args = ap.parse_args(list(argv) if argv is not None else None)

    census = parse_census(args.census)
    totals = branch_totals(census)
    if len(totals) > 1 and not args.branch:
        sys.stdout.write(
            "WARNING: the census covers more than one branch -- more than one sandbox "
            "session reached this host.  Pass --branch to attribute one session: "
            + ", ".join(f"{b}={n}" for b, n in sorted(totals.items(), key=lambda kv: -kv[1]))
            + "\n"
        )
    if args.branch:
        census = restrict_to_branch(census, args.branch)
    inv = harvest_shim_logs(args.shim_logs)
    dec = decompose(census, inv)
    counters = parse_counters(args.counters) if args.counters else None
    if args.branch:
        # The aggregate counters span every branch; after restricting, the
        # identity no longer applies and printing it would read as a failure.
        counters = None
    sys.stdout.write(render_report(census, inv, dec, counters, args.top))
    if args.json:
        args.json.write_text(json.dumps(decomposition_json(census, inv, dec), indent=2), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
