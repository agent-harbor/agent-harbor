#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Agent Harbor E2E Performance Benchmark.

Measures the overhead that Agent Harbor (sandbox, AgentHarborFS, session recording)
adds on top of vanilla agent execution by driving ``ah sandbox`` with
various filesystem providers and comparing against a plain git-worktree
baseline.

See ``specs/Agent-Harbor-Benchmarks.md`` for the full specification.

Usage::

    python3 bench/ah_bench.py [OPTIONS]

    Options:
      --output PATH         JSON results file (default: bench-results.json)
      --detailed-output P   Detailed JSON (default: bench-results-detailed.json)
      --html PATH           Also generate an HTML report
      --projects LIST       Comma-separated project names (default: all)
      --configs LIST        Comma-separated config names (default: all available)
      --runs N              Measured runs per config (default: 3)
      --warmup N            Warmup runs per config (default: 1)
      --keep-clones         Don't delete cloned repos after benchmarking
      --ah-binary PATH      Path to the ``ah`` binary (default: auto-detect)
      --proxy-binary PATH   Path to ``llm-api-proxy`` (default: auto-detect)
      --repo-cache PATH     Directory to cache cloned repos (default: temp)
"""

from __future__ import annotations

import argparse
import atexit
import json
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, BinaryIO

# The bench snapshots and mounts the test filesystems through this checkout's
# per-worktree test snapshots daemon, so it selects that daemon for itself and
# every `ah` it starts: the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
os.environ["AH_DEV_MODE"] = "1"

BENCH_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(BENCH_DIR))


def _force_utf8_streams() -> None:
    """Make stdout/stderr UTF-8 so non-ASCII output cannot abort a bench run.

    On Windows, Python picks the console/ANSI code page (cp1252 here) when its
    output is redirected, and this harness prints U+2713 / U+2717 in the
    provider-availability table. That made `just bench-providers` die with

        UnicodeEncodeError: 'charmap' codec can't encode character '✓'

    *after* the work had succeeded -- the crash was in `print`, not in any
    check. A benchmark harness must not fail because of the code page its
    output happens to be piped through, so the streams are reconfigured up
    front rather than the characters removed: the table is easier to read with
    them, and every other platform already handled them.

    `errors="replace"` is deliberate belt-and-braces: if a stream cannot be
    reconfigured at all (an exotic wrapper without `reconfigure`), we would
    rather print a replacement glyph than lose a completed run's report.
    """

    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if reconfigure is None:
            continue
        try:
            reconfigure(encoding="utf-8", errors="replace")
        except (ValueError, OSError):
            # A detached or already-closed stream is not worth failing over.
            pass


_force_utf8_streams()

from analyze import (  # noqa: E402
    extract_phases_from_log,
    extract_prepopulate_ms,
    extract_script_phases,
    extract_timings,
)

REPO_ROOT = BENCH_DIR.parent
TARGET_DIR = Path(os.environ["CARGO_TARGET_DIR"]) if os.environ.get("CARGO_TARGET_DIR") else (REPO_ROOT / "target")

# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------

@dataclass
class BenchConfig:
    name: str
    description: str
    fs_snapshots: str | None  # None → vanilla or in-place
    sandbox: bool = True
    in_place: bool = False
    # Backstore mode override for AgentHarborFS cells.  `None` means "use
    # whatever the AgentHarborFS host's default is" (currently HostFs per
    # `FsConfig::for_workspace` — see specs/Configuration.md
    # § "[agentharborfs]").  Set to `"in-memory"` to compare against the
    # historical pre-`for_workspace` behavior.  Set to `"hostfs"` to
    # be explicit about the new default.  Forwarded to the AgentHarborFS
    # host via the `AH_AGENTHARBORFS_BACKSTORE` env var, which
    # `ensure_process_winfsp_host` translates into a `--backstore`
    # CLI flag.
    agentharborfs_backstore: str | None = None
    # Windows-only.  `None` means "use the shipping posture" (the § 5.8
    # per-process device map is installed — see
    # `ah_fs_snapshots::windows_interpose_safety_net_enabled`, which
    # defaults ON).  `False` requests the *measurement* posture: no device
    # map, therefore no WinFsp mount behind the interpose session, so the
    # cell prices FsCore plus FD forwarding with no transport anywhere in
    # the path.  Forwarded to the launcher via
    # `AGENTHARBORFS_INTERPOSE_SAFETY_NET=0`.
    #
    # This is deliberately a per-cell field rather than an operator-exported
    # env var: the whole point is that the resulting number lands in the same
    # JSON/HTML report as the cells it must be compared against, under a name
    # that says which posture produced it.
    windows_interpose_safety_net: bool | None = None
    # Free-text warning rendered next to this cell's name in the HTML report
    # and carried in the detailed JSON.  Exists for cells whose number is
    # only meaningful alongside a caveat — a reader who sees the ratio must
    # also see why it is not a shippable configuration.
    report_caveat: str | None = None


CONFIGS: list[BenchConfig] = [
    BenchConfig(
        name="in-place",
        description="Run directly in base repo (no isolation)",
        fs_snapshots=None, sandbox=False, in_place=True,
    ),
    BenchConfig(
        name="vanilla",
        description="Git worktree baseline (no Agent Harbor)",
        fs_snapshots=None, sandbox=False,
    ),
    BenchConfig(
        name="ah-in-place",
        description="Agent Harbor sandbox, snapshots disabled",
        fs_snapshots="disable",
    ),
    BenchConfig(
        name="ah-git",
        description="Agent Harbor sandbox, git shadow-commit provider",
        fs_snapshots="git",
    ),
    BenchConfig(
        name="ah-agentharborfs-fuse",
        description="Agent Harbor sandbox, AgentHarborFS FUSE overlay (HostFs backstore, default)",
        fs_snapshots="agentharborfs-fuse",
        agentharborfs_backstore="hostfs",
    ),
    BenchConfig(
        name="ah-agentharborfs-fuse-in-memory",
        description="Agent Harbor sandbox, AgentHarborFS FUSE overlay (in-memory backstore)",
        fs_snapshots="agentharborfs-fuse",
        agentharborfs_backstore="in-memory",
    ),
    BenchConfig(
        name="ah-agentharborfs-interpose",
        description="Agent Harbor sandbox, AgentHarborFS interpose overlay (HostFs backstore, default)",
        fs_snapshots="agentharborfs-interpose",
        agentharborfs_backstore="hostfs",
    ),
    BenchConfig(
        name="ah-zfs",
        description="Agent Harbor sandbox, ZFS snapshots",
        fs_snapshots="zfs",
    ),
    BenchConfig(
        name="ah-btrfs",
        description="Agent Harbor sandbox, Btrfs snapshots",
        fs_snapshots="btrfs",
    ),
]

IS_LINUX = platform.system() == "Linux"
IS_MACOS = platform.system() == "Darwin"
IS_WINDOWS = platform.system() == "Windows"


@dataclass
class ProjectDef:
    name: str
    repo_url: str
    commit_sha: str
    setup_command: str
    test_command: str
    worktree_setup_command: str
    language: str
    category: str
    description: str
    scenario_file: str = ""
    initial_prompt: str = ""
    tier: str = "full"  # ci, report, or full


def load_projects(catalog_path: Path) -> dict[str, ProjectDef]:
    """Load project definitions from projects.toml."""
    try:
        import tomllib
    except ModuleNotFoundError:
        try:
            import tomli as tomllib  # type: ignore[no-redef]
        except ModuleNotFoundError:
            return _parse_projects_toml_fallback(catalog_path)

    with open(catalog_path, "rb") as fh:
        data = tomllib.load(fh)

    projects: dict[str, ProjectDef] = {}
    for name, attrs in data.get("projects", {}).items():
        projects[name] = ProjectDef(
            name=name,
            repo_url=attrs["repo_url"],
            commit_sha=attrs["commit_sha"],
            setup_command=attrs.get("setup_command", ""),
            test_command=attrs["test_command"],
            worktree_setup_command=attrs.get("worktree_setup_command", attrs.get("setup_command", "")),
            language=attrs.get("language", "unknown"),
            category=attrs.get("category", "unknown"),
            description=attrs.get("description", ""),
            scenario_file=attrs.get("scenario_file", ""),
            initial_prompt=attrs.get("initial_prompt", ""),
            tier=attrs.get("tier", "full"),
        )
    return projects


def _parse_projects_toml_fallback(catalog_path: Path) -> dict[str, ProjectDef]:
    """Minimal TOML parser for the projects.toml subset we use."""
    import re

    text = catalog_path.read_text(encoding="utf-8")
    projects: dict[str, ProjectDef] = {}
    current_name: str | None = None
    current_attrs: dict[str, str] = {}

    def _flush() -> None:
        if current_name and current_attrs:
            projects[current_name] = ProjectDef(
                name=current_name,
                repo_url=current_attrs["repo_url"],
                commit_sha=current_attrs["commit_sha"],
                setup_command=current_attrs.get("setup_command", ""),
                test_command=current_attrs["test_command"],
                worktree_setup_command=current_attrs.get(
                    "worktree_setup_command", current_attrs.get("setup_command", "")
                ),
                language=current_attrs.get("language", "unknown"),
                category=current_attrs.get("category", "unknown"),
                description=current_attrs.get("description", ""),
                scenario_file=current_attrs.get("scenario_file", ""),
                initial_prompt=current_attrs.get("initial_prompt", ""),
                tier=current_attrs.get("tier", "full"),
            )

    header_re = re.compile(r"^\[projects\.(\w+)\]")
    kv_re = re.compile(r'^(\w+)\s*=\s*"((?:[^"\\]|\\.)*)"')

    for line in text.splitlines():
        line = line.strip()
        m = header_re.match(line)
        if m:
            _flush()
            current_name = m.group(1)
            current_attrs = {}
            continue
        m = kv_re.match(line)
        if m and current_name is not None:
            current_attrs[m.group(1)] = m.group(2)
    _flush()
    return projects


# ---------------------------------------------------------------------------
# Binary resolution
# ---------------------------------------------------------------------------

def find_binary(name: str, override: str | None = None) -> Path | None:
    """Find a binary in target/release, target/debug, or PATH."""
    if override:
        p = Path(override)
        if p.exists():
            return p
        if not p.is_absolute():
            repo_candidate = REPO_ROOT / p
            if repo_candidate.exists():
                return repo_candidate
            if IS_WINDOWS and not repo_candidate.suffix:
                repo_exe = repo_candidate.with_suffix(".exe")
                if repo_exe.exists():
                    return repo_exe
            if os.environ.get("CARGO_TARGET_DIR"):
                parts = p.parts
                if parts and parts[0] == "target":
                    target_candidate = TARGET_DIR.joinpath(*parts[1:])
                    if target_candidate.exists():
                        return target_candidate
                    if IS_WINDOWS and not target_candidate.suffix:
                        target_exe = target_candidate.with_suffix(".exe")
                        if target_exe.exists():
                            return target_exe
        raise FileNotFoundError(f"Specified binary not found: {override}")

    exe_suffix = ".exe" if IS_WINDOWS else ""
    for profile in ("release", "debug"):
        candidate = TARGET_DIR / profile / f"{name}{exe_suffix}"
        if candidate.exists() and os.access(str(candidate), os.X_OK):
            return candidate.resolve()

    which = shutil.which(name)
    if which:
        return Path(which).resolve()
    return None


_CARGO_PACKAGES = {"ah": "ah-cli", "llm-api-proxy": "llm-api-proxy"}
# The `agentharborfs` feature was removed (eee917fea) — AgentHarborFS support is now
# unconditional, so no extra cargo features are required to enable it.
_CARGO_FEATURES: dict[str, list[str]] = {}


_SKIP_REBUILD = False


def ensure_binary(name: str, override: str | None = None) -> Path:
    """Find and optionally rebuild a binary, returning its path.

    Unless --no-rebuild is set, runs cargo build --release to ensure
    the binary is up-to-date. Cargo's incremental compilation makes
    this fast when nothing has changed.
    """
    if override:
        path = find_binary(name, override)
        if path is not None:
            return path
        raise FileNotFoundError(f"Specified binary not found: {override}")

    if not _SKIP_REBUILD:
        pkg = _CARGO_PACKAGES.get(name, name)
        features = _CARGO_FEATURES.get(name, [])
        # Build the interpose serving binaries alongside ah so LD_PRELOAD
        # and the snapshots-daemon supervisor pick up release artifacts from
        # this checkout instead of stale debug or PATH-installed binaries.
        companion_pkgs: list[str] = []
        if name == "ah":
            companion_pkgs = [
                "agentharborfs-interpose-shim",
                "agentharborfs-daemon",
                "ah-fs-snapshots-daemon",
            ]
            # The WinFsp adapter host is a separate executable that `ah`
            # spawns to serve an AgentHarborFS mount, so it is needed by every
            # `agentharborfs-winfsp*` cell but is NOT pulled in as a
            # dependency of `ah-cli` -- nothing links it, `ah` locates it on
            # disk at run time. Omitting it here meant the WinFsp cells only
            # worked when some earlier build happened to have left the binary
            # in `target/release`. On a clean tree every one of them failed
            # with "starting agentharborfs-winfsp-host: locating
            # agentharborfs-winfsp-host.exe", reported as
            # "Failed to prepare writable workspace with any provider" --
            # which reads as an AgentHarborFS defect rather than a missing
            # build artifact.
            #
            # Windows-only: the crate's WinFsp bindings are gated on
            # `cfg(target_os = "windows")`, and the `agentharborfs-winfsp*`
            # providers are Windows-only cells, so building it elsewhere would
            # add cost (or fail) for no benefit.
            if sys.platform == "win32":
                companion_pkgs.append("agentharborfs-winfsp-host")
        extra_pkgs = [arg for p in companion_pkgs for arg in ("-p", p)]
        label = f"cargo build --release -p {pkg}" + "".join(
            f" -p {p}" for p in companion_pkgs
        )
        print(f"  Building {name} ({label}) ...")
        cmd = ["cargo", "build", "--release", "-p", pkg] + extra_pkgs
        if features:
            cmd += ["--features", ",".join(features)]
        subprocess.run(cmd, check=True, cwd=str(REPO_ROOT))

    path = find_binary(name)
    if path is None:
        raise FileNotFoundError(
            f"Binary '{name}' not found. Build with: cargo build --release -p {_CARGO_PACKAGES.get(name, name)}"
        )
    return path


# ---------------------------------------------------------------------------
# Data types
# ---------------------------------------------------------------------------

@dataclass
class RunResult:
    config_name: str
    project_name: str
    wall_clock_ms: float
    exit_code: int
    phases: dict[str, float]
    disk_usage_bytes: int | None = None
    timings: dict[str, Any] = field(default_factory=dict)
    error: str | None = None
    workspace_dirty: str | None = None
    # Per-phase cumulative working-tree size at the end of each phase,
    # populated for --run-script runs whose scripts source
    # bench/scripts/builtin/lib-ah-snapshot.sh. Bytes. Empty when the
    # script didn't emit AH_BENCH_PHASE_DISK markers (or AH_BENCH_PHASE_DISK=0
    # was set in the env to disable the per-phase du). The per-phase
    # delta — what each phase actually wrote — is `phase_disk[phase]
    # - phase_disk[prev_phase]` and is left to the renderer to compute.
    phase_disk: dict[str, int] = field(default_factory=dict)
    # Per-phase snapshot-usage figures reported by the provider after
    # each ``ah_snapshot`` call (only emitted when AH_BENCH_TAKE_SNAPSHOTS=1
    # and the cell runs a snapshot-capable backend). Each entry is
    # {'used': bytes|None, 'referenced': bytes|None, 'captures_content': bool}.
    # `used` is the on-disk delta unique to that snapshot — the real
    # cost — vs phase_disk which is the logical working-tree upper
    # bound. Empty when the backend doesn't introspect snapshots.
    phase_snap_usage: dict[str, dict[str, object]] = field(default_factory=dict)


def save_failed_run_logs(
    project_name: str,
    config_name: str,
    stdout_text: str,
    stderr_text: str,
    *,
    snapshot_mode: str | None = None,
) -> tuple[Path, Path]:
    """Persist captured failed-run output for post-run debugging.

    The optional snapshot mode is part of the artifact name because custom
    script matrices can execute the same project/config pair in ``none`` and
    ``taken`` mode back-to-back.  A nanosecond timestamp plus a random nonce
    keeps repeated failures collision-safe even when they occur within the
    same wall-clock second or in concurrent benchmark processes.

    Returns ``(stderr_path, stdout_path)`` so focused tests and callers that
    surface artifacts elsewhere can report the exact files.
    """
    import re

    log_dir = REPO_ROOT / "bench" / "failed-runs"
    log_dir.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    safe_project = re.sub(r"[^A-Za-z0-9_.-]+", "-", project_name)
    safe_config = re.sub(r"[^A-Za-z0-9_.-]+", "-", config_name)
    components = [safe_project, safe_config]
    if snapshot_mode is not None:
        safe_snapshot_mode = re.sub(r"[^A-Za-z0-9_.-]+", "-", snapshot_mode)
        components.append(f"snap-{safe_snapshot_mode}")
    unique_suffix = f"{time.time_ns()}-{uuid.uuid4().hex}"
    base_name = "-".join([*components, stamp, unique_suffix])
    stderr_path = log_dir / f"{base_name}.stderr.log"
    stdout_path = log_dir / f"{base_name}.stdout.log"
    stderr_path.write_text(stderr_text, encoding="utf-8")
    stdout_path.write_text(stdout_text, encoding="utf-8")
    print(
        f"    [Full stderr/stdout saved to "
        f"{log_dir / base_name}.{{stderr,stdout}}.log]",
        file=sys.stderr,
    )
    return stderr_path, stdout_path


# ---------------------------------------------------------------------------
# Disk usage measurement
# ---------------------------------------------------------------------------

def measure_dir_size(path: Path) -> int | None:
    """Measure directory size in bytes using du -sb."""
    if not path.exists():
        return None
    try:
        if IS_WINDOWS:
            result = subprocess.run(
                ["powershell", "-Command",
                 f"(Get-ChildItem -Recurse '{path}' | Measure-Object -Property Length -Sum).Sum"],
                capture_output=True, text=True, timeout=60,
            )
            return int(result.stdout.strip()) if result.returncode == 0 else None
        else:
            result = subprocess.run(
                ["du", "-sb", str(path)],
                capture_output=True, text=True, timeout=60,
            )
            if result.returncode == 0:
                return int(result.stdout.split()[0])
    except (subprocess.TimeoutExpired, ValueError, IndexError):
        pass
    return None


# ---------------------------------------------------------------------------
# Workspace integrity check
# ---------------------------------------------------------------------------

def verify_snapshot_cleanup(ah_binary: Path, repo_dir: Path, config_name: str) -> str | None:
    """Verify no leaked snapshots/branches remain after cleanup.

    Returns None if clean, or a description of leaked resources.
    """
    # Check for leaked AgentHarborFS branches.
    try:
        result = subprocess.run(
            [str(ah_binary), "agent", "fs", "branch", "list", "--json"],
            capture_output=True, text=True, timeout=10, cwd=str(repo_dir),
        )
        if result.returncode == 0 and result.stdout.strip():
            branches = json.loads(result.stdout)
            if isinstance(branches, list) and len(branches) > 0:
                return f"leaked {len(branches)} AgentHarborFS branch(es) after {config_name}"
    except (subprocess.TimeoutExpired, json.JSONDecodeError, FileNotFoundError):
        pass  # Not all providers support branch listing.
    return None


def _git_full_status(repo_dir: Path) -> tuple[bool, str]:
    """Return (ok, stdout) of a max-visibility git status.

    Both `--ignored=matching` and the default `--untracked-files=normal`
    are enabled so that every category of change is visible:
      * modified tracked files
      * untracked (new) files
      * ignored files that happen to exist on disk
    This is essential for benchmarks whose `.gitignore` masks the
    workload's primary outputs — Nim's, for example, lists `*.exe`,
    `csources_v3/`, `bin/*`, `nimcache*` and `dist` as ignored, so a
    plain `git status --porcelain` reports an empty diff after a
    full bootstrap. Without `--ignored`, integrity checks that
    expect to see (or not see) those artifacts produce false
    positives in both directions.
    """
    try:
        result = subprocess.run(
            ["git", "-C", str(repo_dir), "status", "--porcelain", "--ignored=matching"],
            capture_output=True, text=True, timeout=60,
        )
    except subprocess.TimeoutExpired:
        return False, "git status timed out"
    if result.returncode != 0:
        return False, f"git status failed: {result.stderr.strip()}"
    return True, result.stdout


def check_workspace_modified(repo_dir: Path) -> str | None:
    """Positive integrity check for in-place runs: expect at least one change.

    The companion to `check_workspace_clean`: where that function flags
    a sandbox arm whose isolation leaked, this one flags an in-place
    arm whose workload silently no-op'd (or, more practically, whose
    bench harness reset over-zealously cleaned the workspace BEFORE
    the run instead of after).

    Returns None when modifications are present (the expected state),
    or a short explanatory string when the workspace is unexpectedly
    clean.
    """
    ok, out = _git_full_status(repo_dir)
    if not ok:
        return out
    if not out.strip():
        return (
            "in-place run completed successfully but left the workspace "
            "byte-identical to its pre-run state — expected build artifacts "
            "or other modifications. Did the workload actually run, or did "
            "an earlier reset purge the artifacts before this check?"
        )
    return None


def snapshot_workspace_state(repo_dir: Path) -> set[str] | None:
    """Capture the workspace's pre-run change-set as a baseline.

    Returns the set of `git status --porcelain --ignored=matching`
    lines present *before* a sandbox run, or None if git status fails.

    The bench warms each base repo by running the project's build
    command in-place (`warm_project` → `make`, `cargo build`, etc.) so
    later measured runs hit a warm cache. That warmup legitimately
    leaves ignored build artifacts (`*.o`, `*.a`, `target/`, …) in the
    *base* repo, which `check_workspace_clean` would otherwise mistake
    for sandbox leakage — every correctly-isolating provider would be
    flagged "dirty" for artifacts it never touched. Capturing the
    post-warmup state as a baseline lets `check_workspace_clean` flag
    only entries the sandboxed run *added*, preserving genuine
    leak-detection while ignoring pre-existing warmup output.
    """
    ok, out = _git_full_status(repo_dir)
    if not ok:
        return None
    return set(out.splitlines())


def check_workspace_clean(
    repo_dir: Path, baseline: set[str] | None = None
) -> str | None:
    """Verify the original workspace gained no modifications during a sandbox run.

    A correctly-isolating sandbox (vanilla worktree, AgentHarborFS Fuse,
    AgentHarborFS Interpose, ZFS/Btrfs snapshots) must leave the original
    source repository byte-identical to its pre-run state — modified
    tracked files, new untracked files, AND new files that the
    project's `.gitignore` would normally hide (build artifacts,
    fetched submodules, generated intermediate state) are all
    violations. Earlier versions of this check passed
    `--untracked-files=no` to git status and omitted `--ignored=matching`,
    which silently masked sandbox leakage: on Nim — whose
    `.gitignore` lists `*.exe`, `csources_v3/`, `bin/*` etc. — a
    sandbox whose write-interposition was broken would dump a full
    Nim bootstrap into the source repo, the next cell's
    `git clean -ffdx` reset would purge it, and the integrity check
    would happily report "clean". With `--porcelain --ignored=matching`, the
    leak is visible immediately.

    `baseline` is the change-set captured by `snapshot_workspace_state`
    immediately before the run (post-warmup). When supplied, only
    entries that are *new* relative to the baseline are treated as
    leakage; pre-existing warmup artifacts are not flagged. The check
    is unchanged (and as strict as before) for any entry the sandboxed
    run actually introduced. When `baseline` is None (e.g. git status
    failed pre-run) the full post-run change-set is reported, matching
    the historical conservative behaviour.
    """
    ok, out = _git_full_status(repo_dir)
    if not ok:
        return out
    if baseline is not None:
        new_lines = [l for l in out.splitlines() if l not in baseline]
        modified = "\n".join(new_lines).strip()
    else:
        modified = out.strip()
    if modified:
        # Truncate giant artifact dumps (a leaked Nim bootstrap is
        # thousands of lines) so the summary table stays readable.
        line_count = modified.count("\n") + 1
        if line_count > 12:
            first_lines = "\n".join(modified.splitlines()[:10])
            return (
                f"workspace modified after sandbox run "
                f"({line_count} changed entries, including ignored):\n"
                f"{first_lines}\n... (+{line_count - 10} more)"
            )
        return f"workspace modified after sandbox run:\n{modified}"
    return None


# ---------------------------------------------------------------------------
# Project cloning
# ---------------------------------------------------------------------------

def _resolve_repo_source(repo_url: str) -> str:
    """Resolve special repo URL schemes to concrete sources.

    ``self://`` resolves to the local agent-harbor checkout (REPO_ROOT),
    enabling self-hosting benchmarks without network access.
    """
    if repo_url.startswith("self://"):
        return str(REPO_ROOT)
    return repo_url


def _resolve_self_commit_sha(commit_sha: str, source: str) -> str:
    """For ``self://`` projects, resolve symbolic refs (HEAD, main) against
    the local source repo so cached clones can be advanced to the latest tip.
    """
    try:
        result = subprocess.run(
            ["git", "-C", source, "rev-parse", commit_sha],
            capture_output=True, text=True, timeout=5,
        )
        if result.returncode == 0:
            return result.stdout.strip()
    except (subprocess.TimeoutExpired, Exception):
        pass
    return commit_sha


def clone_project(project: ProjectDef, cache_dir: Path, reference: Path | None = None) -> Path:
    """Clone (or reuse) a project repo at the pinned commit.

    When ``reference`` is set, uses ``git clone --reference`` to share
    objects from the local cache instead of fetching from the network.

    For Btrfs filesystems, creates a child subvolume so btrfs snapshots
    work (btrfs can only snapshot subvolumes, not arbitrary dirs).
    """
    dest = cache_dir / project.name

    # For self-hosting clones, resolve symbolic refs (HEAD/main/branch) against
    # the local source so the dest tracks whatever the user has checked out.
    is_self = project.repo_url.startswith("self://")
    repo_source = _resolve_repo_source(project.repo_url)
    target_sha = project.commit_sha
    if is_self:
        target_sha = _resolve_self_commit_sha(project.commit_sha, repo_source)

    if dest.exists():
        if is_self:
            # Refresh from the local source so cached clone picks up new commits.
            try:
                _run_quiet([
                    "git", "-C", str(dest), "fetch", "--no-tags", repo_source,
                    f"+{project.commit_sha}:refs/bench/self-target",
                ])
            except subprocess.CalledProcessError:
                # Fallback: fetch all branches.
                try:
                    _run_quiet(["git", "-C", str(dest), "fetch", repo_source])
                except subprocess.CalledProcessError:
                    pass
        _run_quiet(["git", "-C", str(dest), "checkout", target_sha, "--force"])
        # Clean untracked files so the cached repo matches a fresh clone.
        # `-ffdx` (double-f) recurses into nested git repositories — by
        # default `-fdx` SKIPS subdirs with their own `.git`, leaving
        # stale build artifacts inside e.g. `csources_v3/` or `dist/*`
        # from a previous interrupted run. Those stale `.o` files cause
        # the first cell to produce a non-functional binary even though
        # every phase reports success (observed as bench-nim's in-place
        # cell exit=1 after all phases completed).
        # Retry up to 3 times: AgentHarborFS-FUSE occasionally returns ENOTEMPTY
        # for rmdir() after concurrent unlink+readdir, which trips git-clean
        # on the first pass. A re-run reliably finishes the cleanup.
        last_err: subprocess.CalledProcessError | None = None
        for _ in range(3):
            try:
                _run_quiet(["git", "-C", str(dest), "clean", "-ffdx"])
                last_err = None
                break
            except subprocess.CalledProcessError as e:
                last_err = e
        if last_err is not None:
            raise last_err
        return dest

    # On Btrfs, create a child subvolume for the project.
    _maybe_create_btrfs_subvolume(dest)

    if reference and reference.exists():
        # Clone directly from the local cache — no network access needed.
        # --no-hardlinks because the dest is typically on a different filesystem.
        clone_cmd = ["git", "clone", "--no-hardlinks", str(reference), str(dest)]
        print(f"  Cloning {project.name} (local copy) ...")
    elif is_self:
        # Local self-hosting clone: --no-hardlinks ensures we get a real copy
        # rather than hardlinks that would break with CoW snapshots / sandbox
        # overlays.
        clone_cmd = ["git", "clone", "--no-hardlinks", repo_source, str(dest)]
        print(f"  Cloning {project.name} (self-host from {repo_source}) ...")
    else:
        # Full clone — matches how real developers work (no --depth).
        clone_cmd = ["git", "clone", project.repo_url, str(dest)]
        print(f"  Cloning {project.repo_url} @ {project.commit_sha} ...")
    _run_quiet(clone_cmd)

    try:
        _run_quiet(["git", "-C", str(dest), "checkout", target_sha])
    except subprocess.CalledProcessError:
        _run_quiet(["git", "-C", str(dest), "fetch", "--tags"])
        _run_quiet(["git", "-C", str(dest), "checkout", target_sha])

    return dest


def _maybe_create_btrfs_subvolume(path: Path) -> None:
    """If the parent dir is on Btrfs, create a child subvolume at path."""
    parent = path.parent
    if not parent.exists():
        return
    try:
        result = subprocess.run(
            ["stat", "-f", "-c", "%T", str(parent)],
            capture_output=True, text=True, timeout=5,
        )
        if result.returncode != 0 or result.stdout.strip() != "btrfs":
            return
        # Create subvolume (requires btrfs tools).
        if shutil.which("btrfs"):
            subprocess.run(
                ["btrfs", "subvolume", "create", str(path)],
                check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                timeout=10,
            )
            print(f"  Created Btrfs subvolume: {path.name}")
    except (subprocess.TimeoutExpired, subprocess.CalledProcessError, Exception):
        pass  # Not on Btrfs or subvolume creation failed; clone will work as regular dir.


_INTERPOSE_WARMED_REPO: Path | None = None


def _interpose_status_matches_repo(status: dict[str, Any] | None, repo_dir: Path) -> bool:
    """Return True when daemonctl status describes the requested repo."""
    if not status:
        return False
    if status.get("state") != "running" or status.get("healthy") is False:
        return False
    repo_root = status.get("repo_root")
    if not repo_root:
        return False
    try:
        return Path(str(repo_root)).resolve() == repo_dir.resolve()
    except OSError:
        return False


def _interpose_backstore_root(status: dict[str, Any] | None) -> Path | None:
    """Return the interpose HostFs backstore root reported by daemonctl."""
    if not status:
        return None
    raw = status.get("backstore_root")
    if not raw:
        return None
    try:
        return Path(str(raw)).resolve()
    except OSError:
        return None


def _interpose_status_is_unmounted(status: dict[str, Any] | None) -> bool:
    """Return True once no running interpose session remains."""
    if not status:
        return True
    return status.get("state") != "running" and not status.get("socket_path")


def _parse_interpose_status(stdout: str) -> dict[str, Any] | None:
    try:
        status = json.loads(stdout)
    except json.JSONDecodeError:
        return None
    return status if isinstance(status, dict) else None


def _query_interpose_status(daemonctl: Path, socket: str) -> dict[str, Any] | None:
    try:
        result = subprocess.run(
            [
                str(daemonctl),
                "--socket-path",
                socket,
                "interpose",
                "status",
                "--json",
                "--allow-not-ready",
            ],
            capture_output=True, text=True, timeout=15,
        )
    except (subprocess.TimeoutExpired, OSError):
        return None
    if result.returncode != 0:
        return None
    return _parse_interpose_status(result.stdout)


def _wait_interpose_unmounted(daemonctl: Path, socket: str, timeout_sec: float = 5.0) -> bool:
    deadline = time.monotonic() + timeout_sec
    while time.monotonic() < deadline:
        if _interpose_status_is_unmounted(_query_interpose_status(daemonctl, socket)):
            return True
        time.sleep(0.1)
    return False


def warm_interpose_daemon(repo_dir: Path, ah_binary: Path) -> bool:
    """Pre-spawn the AgentHarborFS interpose daemon once.

    The interpose daemon is a long-lived process managed by the
    ah-fs-snapshots-daemon supervisor. Pre-spawning it avoids a
    ~500ms cold-start penalty on the first benchmark run. Only
    needs to be called once per repo root — subsequent runs reuse the
    same daemon until the benchmark switches projects.
    """
    global _INTERPOSE_WARMED_REPO
    normalized_repo = repo_dir.resolve()
    if _INTERPOSE_WARMED_REPO == normalized_repo:
        return True

    daemonctl = find_binary("ah-fs-snapshots-daemonctl")
    if not daemonctl:
        return False

    socket = _find_daemon_socket(ah_binary)
    if not socket:
        return False

    try:
        cmd = [str(daemonctl)]
        cmd += ["--socket-path", socket]
        cmd += ["interpose", "mount", "--repo-root", str(repo_dir), "--json"]
        result = subprocess.run(
            cmd, capture_output=True, text=True, timeout=15,
        )
        if result.returncode == 0:
            status = _parse_interpose_status(result.stdout)
            if not _interpose_status_matches_repo(status, normalized_repo):
                status = _query_interpose_status(daemonctl, socket)
            if _interpose_status_matches_repo(status, normalized_repo):
                _INTERPOSE_WARMED_REPO = normalized_repo
                print(f"  Pre-spawned interpose daemon")
                return True
            print(
                "  Interpose pre-spawn failed verification "
                f"(expected repo {normalized_repo})",
                file=sys.stderr,
            )
        else:
            print(f"  Interpose pre-spawn failed (non-critical): {result.stderr[:100]}")
    except (subprocess.TimeoutExpired, Exception) as e:
        print(f"  Interpose pre-spawn failed (non-critical): {e}")
    return False


def reset_interpose_daemon(repo_dir: Path, ah_binary: Path) -> None:
    """Restart the interpose daemon so each benchmark cell gets a clean backstore."""
    global _INTERPOSE_WARMED_REPO
    _INTERPOSE_WARMED_REPO = None

    daemonctl = find_binary("ah-fs-snapshots-daemonctl")
    if not daemonctl:
        return

    socket = _find_daemon_socket(ah_binary)
    if not socket:
        return

    old_status = _query_interpose_status(daemonctl, socket)
    old_backstore = _interpose_backstore_root(old_status)

    for attempt in range(3):
        try:
            subprocess.run(
                [str(daemonctl), "--socket-path", socket, "interpose", "unmount"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=15,
            )
        except (subprocess.TimeoutExpired, Exception):
            pass

        if not _wait_interpose_unmounted(daemonctl, socket):
            _INTERPOSE_WARMED_REPO = None
            if attempt == 2:
                break
            time.sleep(0.25)
            continue

        if warm_interpose_daemon(repo_dir, ah_binary):
            status = _query_interpose_status(daemonctl, socket)
            new_backstore = _interpose_backstore_root(status)
            if old_backstore and new_backstore and old_backstore == new_backstore:
                _INTERPOSE_WARMED_REPO = None
                old_backstore = new_backstore
                if attempt == 2:
                    break
                time.sleep(0.25)
                continue
            return
        _INTERPOSE_WARMED_REPO = None
        if attempt < 2:
            time.sleep(0.25)

    raise RuntimeError(f"failed to reset AgentHarborFS interpose daemon for {repo_dir}")


def warm_project(project: ProjectDef, repo_dir: Path, level: str = "full") -> None:
    """Warm deps and build cache in the base repo.

    Levels:
        source-only: No warming (just the clone)
        deps: Run setup_command (install deps)
        full: Run setup_command + test_command (warm build cache)
    """
    if level == "source-only":
        print(f"  Warmup: source-only (no deps, no build)")
        return

    if project.setup_command:
        print(f"  Warming deps: {project.setup_command[:60]}...")
        subprocess.run(
            project.setup_command, shell=True, cwd=str(repo_dir),
            check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )

    if level == "deps":
        return

    warmup_timeout = max(TIMEOUT_SEC, 1200)
    print(f"  Warming build: {project.test_command[:60]}...")
    try:
        subprocess.run(
            project.test_command, shell=True, cwd=str(repo_dir),
            check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            timeout=warmup_timeout,
        )
    except subprocess.TimeoutExpired:
        print(f"  WARNING: warmup build timed out ({warmup_timeout}s limit), continuing anyway")


# ---------------------------------------------------------------------------
# Git worktree management
# ---------------------------------------------------------------------------

def create_vanilla_worktree(repo_dir: Path, work_dir: Path, index: int) -> Path:
    wt_path = work_dir / f"vanilla-wt-{index}"
    _run_quiet(["git", "-C", str(repo_dir), "worktree", "add", "--detach", str(wt_path)])
    return wt_path


def remove_vanilla_worktree(repo_dir: Path, wt_path: Path) -> None:
    try:
        _run_quiet(["git", "-C", str(repo_dir), "worktree", "remove", "--force", str(wt_path)])
    except subprocess.CalledProcessError:
        pass
    try:
        _run_quiet(["git", "-C", str(repo_dir), "worktree", "prune"])
    except subprocess.CalledProcessError:
        pass


# ---------------------------------------------------------------------------
# Run functions
# ---------------------------------------------------------------------------

# Default per-run timeout for the bench. The original 10-minute ceiling is
# fine for the small/CI projects but is far too short for self-hosting:
# `just test-rust` for agent-harbor can take 30–60 minutes cold. Allow up
# to two hours per run; individual projects' own timeouts (e.g. nextest's
# global-timeout in .config/nextest.toml) bound runaway tests.
TIMEOUT_SEC = int(os.environ.get("AH_BENCH_TIMEOUT_SEC", "7200"))


def run_in_place(
    project: ProjectDef,
    repo_dir: Path,
    work_dir: Path,
) -> RunResult:
    """Run the test command against a one-shot copy of the base repo.

    The copy step is excluded from the measured wall-clock. What this
    arm represents is "the cost of running the workload assuming the
    workspace is already there", with zero sandboxing/snapshot overhead.
    Running directly in `repo_dir` would mutate the shared cache
    (gitignored artifacts, .git pack accumulation, deps clones),
    polluting every downstream cell that bind-mounts or reads from
    the same path — order-of-cells would then matter and downstream
    failures would be spurious.
    """
    copy_root = work_dir / f"in-place-copy-{repo_dir.name}-{time.time_ns()}"
    try:
        subprocess.run(
            ["cp", "-a", f"{repo_dir}/.", str(copy_root)],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
            timeout=TIMEOUT_SEC,
        )
    except subprocess.CalledProcessError as e:
        stderr_msg = e.stderr.decode(errors="replace") if e.stderr else str(e)
        return RunResult(
            config_name="in-place", project_name=project.name,
            wall_clock_ms=0.0, exit_code=-1, phases={},
            error=f"failed to copy repo for in-place arm: {stderr_msg}",
        )

    try:
        spawn_ns = time.time_ns()
        result = subprocess.run(
            project.test_command, shell=True, cwd=str(copy_root),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            timeout=TIMEOUT_SEC,
        )
        wall_ns = time.time_ns() - spawn_ns
        wall_ms = round(wall_ns / 1_000_000, 2)

        return RunResult(
            config_name="in-place",
            project_name=project.name,
            wall_clock_ms=wall_ms,
            exit_code=result.returncode,
            phases={"command": wall_ms},
        )
    finally:
        subprocess.run(
            ["rm", "-rf", str(copy_root)],
            check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            timeout=600,
        )


def run_vanilla(
    project: ProjectDef,
    repo_dir: Path,
    work_dir: Path,
    run_index: int,
) -> RunResult:
    """Run in a git worktree — traditional isolation baseline.

    Timer wraps the FULL lifecycle: worktree creation, dep setup, test, cleanup.
    """
    wt_path: Path | None = None
    phases: dict[str, float] = {}
    spawn_ns = time.time_ns()

    try:
        # Phase 1: Workspace provisioning (git worktree add)
        wt_path = create_vanilla_worktree(repo_dir, work_dir, run_index)
        t1 = time.time_ns()
        phases["workspace_provision"] = round((t1 - spawn_ns) / 1e6, 2)

        # Phase 2: Dependency setup in worktree (the "worktree tax")
        if project.worktree_setup_command:
            subprocess.run(
                project.worktree_setup_command, shell=True, cwd=str(wt_path),
                check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                timeout=TIMEOUT_SEC,
            )
        t2 = time.time_ns()
        phases["dep_setup"] = round((t2 - t1) / 1e6, 2)

        # No sandbox setup for vanilla.
        phases["sandbox_setup"] = 0.0

        # Phase 3: Command execution
        # Capture stdout+stderr (PIPE) instead of /dev/null so that when the
        # run fails we can persist real diagnostics for offline analysis.
        # Build env that exposes the running daemon socket. Tests inside the
        # worktree resolve their daemon socket via ``DaemonClient::new``
        # (which honors ``AH_FS_SNAPSHOTS_DAEMON_SOCKET``); without this,
        # they fall back to a cwd-hash-derived socket that doesn't match the
        # daemon we actually started for the bench.
        env = os.environ.copy()
        if "AH_FS_SNAPSHOTS_DAEMON_SOCKET" not in env:
            ah_binary = TARGET_DIR / "release" / "ah"
            socket = _find_daemon_socket(ah_binary)
            if socket:
                env["AH_FS_SNAPSHOTS_DAEMON_SOCKET"] = socket
        result = subprocess.run(
            project.test_command, shell=True, cwd=str(wt_path),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env=env,
            timeout=TIMEOUT_SEC,
        )
        t3 = time.time_ns()
        phases["command"] = round((t3 - t2) / 1e6, 2)

        if result.returncode != 0:
            try:
                save_failed_run_logs(
                    project.name,
                    "vanilla",
                    (result.stdout or b"").decode(errors="replace"),
                    (result.stderr or b"").decode(errors="replace"),
                )
            except Exception as _e:
                print(f"    (could not save failed-run logs: {_e})", file=sys.stderr)

        # Measure disk usage before cleanup.
        disk_usage = measure_dir_size(wt_path)

        # Phase 4: Cleanup
        remove_vanilla_worktree(repo_dir, wt_path)
        wt_path = None  # prevent double-cleanup in finally
        t4 = time.time_ns()
        phases["cleanup"] = round((t4 - t3) / 1e6, 2)

        wall_ms = round((t4 - spawn_ns) / 1e6, 2)
        return RunResult(
            config_name="vanilla",
            project_name=project.name,
            wall_clock_ms=wall_ms,
            exit_code=result.returncode,
            phases=phases,
            disk_usage_bytes=disk_usage,
        )

    except subprocess.TimeoutExpired:
        wall_ms = round((time.time_ns() - spawn_ns) / 1e6, 2)
        return RunResult(
            config_name="vanilla", project_name=project.name,
            wall_clock_ms=wall_ms, exit_code=-1, phases=phases,
            error=f"timeout after {TIMEOUT_SEC}s",
        )
    except Exception as e:
        return RunResult(
            config_name="vanilla", project_name=project.name,
            wall_clock_ms=0, exit_code=-1, phases={}, error=str(e),
        )
    finally:
        if wt_path and wt_path.exists():
            remove_vanilla_worktree(repo_dir, wt_path)


def _bench_cache_dir(work_dir: Path, project_name: str) -> Path:
    """Host-side build cache handed to `warm-overlay` cells via `--overlay`.

    Kept OUTSIDE the workspace on purpose: a cache inside the measured
    checkout would be counted by the per-phase `du` disk figures and would
    trip the harness's workspace-integrity check. It is also stable across
    runs of the same project so a pre-populated cache can actually be reused —
    that reuse is what `warm-overlay` exists to measure.
    """
    return work_dir / "bench-cache" / project_name


def apply_agentharborfs_backstore_env(config: BenchConfig, env: dict[str, str]) -> None:
    """Translate ``BenchConfig.agentharborfs_backstore`` into the host env vars.

    The cell can request ``hostfs`` or ``in-memory``; the env var is read
    by the AH WinFsp / FUSE host launcher in ``ah-fs-snapshots`` and
    translated into a ``--backstore`` CLI flag on the spawned host.  When
    unset, the host picks ``FsConfig::for_workspace``'s default.

    For comparison cells we additionally point the ``hostfs`` backstore at
    a per-cell root under ``bench-tmp/`` and wipe it before each run, so
    every measurement starts from a clean slate (no cross-cell reflink
    sharing, no stale upper-layer files from a previous run distorting
    timings) and so the backstore never lands inside the *measured*
    checkout — where its blobs would both trip ``check_workspace_clean``
    and inflate the ``du -sb``/``wt_bytes`` disk figures the report
    attributes to the build itself.

    Shared by BOTH sandbox entry points.  ``run_custom_script`` (the
    ``--run-script`` path that ``just bench-nim`` uses) previously dropped
    ``config.agentharborfs_backstore`` on the floor, so the
    ``sandbox-agentharborfs-*-in-memory`` cells silently ran with the host's
    default HostFs backstore — i.e. they did not test the configuration
    their name and description advertise — and no scripted cell got the
    ``bench-tmp/`` relocation.
    """
    if not config.agentharborfs_backstore:
        return
    env["AH_AGENTHARBORFS_BACKSTORE"] = config.agentharborfs_backstore
    if config.agentharborfs_backstore == "hostfs":
        backstore_root = REPO_ROOT / "bench-tmp" / "agentharborfs-backstore" / config.name
        if backstore_root.exists():
            shutil.rmtree(backstore_root, ignore_errors=True)
        backstore_root.mkdir(parents=True, exist_ok=True)
        env["AH_AGENTHARBORFS_BACKSTORE_ROOT"] = str(backstore_root)


def apply_windows_interpose_safety_net_env(
    config: BenchConfig, env: dict[str, str]
) -> None:
    """Translate ``BenchConfig.windows_interpose_safety_net`` into the env var.

    ``AGENTHARBORFS_INTERPOSE_SAFETY_NET`` is read by
    ``ah_fs_snapshots::windows_interpose_safety_net_enabled`` — the single
    source of truth consulted by *both* the AgentHarborFS provider (which
    only mounts a WinFsp volume when the redirect will target it) and
    ``ah-cli``'s launcher (which installs the map).  Setting it to ``0``
    therefore removes the § 5.8 whole-drive device map **and** the WinFsp
    host behind it, leaving FD forwarding as the only mechanism in the path.

    Why the bench needs this as a cell rather than as an operator-exported
    variable: with the map installed, everything the shim does not hook
    transits ``agentharborfs-winfsp-host`` (observation O3 in
    ``docs/AgentHarborFS-Overhead-Research-Log.md``), so the default
    interpose cell prices the WinFsp transport too and cannot isolate
    FsCore's own cost.  A run-level env export would produce a number that
    looks like the ordinary interpose cell in the report.

    **This cell is a measurement configuration, not a shippable posture.**
    With the safety net off there is no second line of defence behind the
    shim: a syscall that escapes the shim's hook coverage reaches the *host*
    workspace instead of landing in the session's overlay.  See
    ``specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md`` § 5.8 and
    ``AgentHarborFsProvider::prepare_windows_interpose_workspace``.  The
    cell exists to attribute cost; ``report_caveat`` carries that warning
    into the report so a reader cannot see the ratio without it.

    ``None`` leaves the environment untouched so the cell inherits the
    shipping default (net ON) — the bench must never be the thing that
    quietly changes the production posture.
    """
    if config.windows_interpose_safety_net is None:
        return
    env["AGENTHARBORFS_INTERPOSE_SAFETY_NET"] = (
        "1" if config.windows_interpose_safety_net else "0"
    )


def apply_agentharborfs_cell_env(config: BenchConfig, env: dict[str, str]) -> None:
    """Apply every AgentHarborFS per-cell env override in one call.

    Both sandbox entry points (``run_ah_sandbox`` and ``run_custom_script``)
    must apply the identical set, otherwise a cell measures something other
    than what its name claims.  That has already happened once: the scripted
    path silently dropped ``agentharborfs_backstore``, so every
    ``*-in-memory`` cell ran with the host's default HostFs backstore.  One
    aggregating function makes a future override impossible to add to only
    one arm.
    """
    apply_agentharborfs_backstore_env(config, env)
    apply_windows_interpose_safety_net_env(config, env)


def run_ah_sandbox(
    project: ProjectDef,
    repo_dir: Path,
    config: BenchConfig,
    ah_binary: Path,
) -> RunResult:
    """Run through ``ah sandbox`` — capture stderr for phase extraction."""
    assert config.fs_snapshots is not None

    # ah-git creates a worktree (not CoW), so it needs dep setup like vanilla.
    # CoW providers (zfs, agentharborfs-*) share the base deps automatically.
    needs_dep_setup = config.fs_snapshots == "git" and project.worktree_setup_command
    if needs_dep_setup:
        full_cmd = f"{project.worktree_setup_command} && {project.test_command}"
    else:
        full_cmd = project.test_command

    # Append disk usage measurement inside the sandbox. The `du` output
    # goes to stdout with a marker prefix so we can parse it from the
    # captured output. Preserve the test command's exit code by capturing
    # it before the disk measurement (a trailing `; echo` would otherwise
    # mask any test failure as success).
    full_cmd = (
        f"{full_cmd}\n"
        '__ah_ec=$?\n'
        'echo "AH_BENCH_DU=$(du -sb . 2>/dev/null | cut -f1)"\n'
        'exit $__ah_ec\n'
    )

    cmd: list[str] = [str(ah_binary), "sandbox"]
    cmd += ["--fs-snapshots", config.fs_snapshots]
    # Mirror run_custom_script: benchmark projects (pip install, cargo fetch,
    # autotools configure, etc.) need network. The sandbox-vs-vanilla
    # comparison is only meaningful when both arms can finish their setup.
    cmd += ["--allow-network", "yes"]
    cmd += ["--"]
    cmd += ["sh", "-c", full_cmd]

    env = os.environ.copy()
    # Enable phase logging without verbose debug output.
    env["RUST_LOG"] = "warn,ah::sandbox::phases=info,ah::agent::phases=info"

    # Ensure the daemon socket is discoverable for snapshot providers.
    if "AH_FS_SNAPSHOTS_DAEMON_SOCKET" not in env:
        socket = _find_daemon_socket(ah_binary)
        if socket:
            env["AH_FS_SNAPSHOTS_DAEMON_SOCKET"] = socket

    apply_agentharborfs_cell_env(config, env)

    # Capture the pre-run change-set (post-warmup baseline) so the
    # post-run integrity check flags only artifacts the sandboxed run
    # itself introduced, not the build artifacts `warm_project` left in
    # the shared base repo. See `snapshot_workspace_state`.
    workspace_baseline = snapshot_workspace_state(repo_dir)

    try:
        spawn_ns = time.time_ns()
        result = subprocess.run(
            cmd, cwd=str(repo_dir),
            stdout=subprocess.PIPE,   # Capture for disk usage marker
            stderr=subprocess.PIPE,   # Capture for phase extraction
            env=env,
            timeout=TIMEOUT_SEC,
        )
        wall_ns = time.time_ns() - spawn_ns

        stderr_text = result.stderr.decode(errors="replace") if result.stderr else ""
        stdout_text = result.stdout.decode(errors="replace") if result.stdout else ""
        phases = extract_phases_from_log(stderr_text)

        # Parse disk usage from the AH_BENCH_DU marker in stdout.
        disk_usage = _parse_du_marker(stdout_text)

        # Show error details for failed runs.
        if result.returncode != 0:
            import re
            ansi = re.compile(r'\x1b\[[0-9;]*m')
            err_lines = [l for l in stderr_text.splitlines()
                         if "error" in l.lower() or "fail" in l.lower() or "not available" in l.lower()]
            for line in err_lines[-3:]:
                print(f"\n    {ansi.sub('', line).strip()}", file=sys.stderr)
            # Also persist the full captured stderr+stdout so root causes
            # that don't match the err_lines filter above (panics, build
            # errors, missing binaries, sandbox-internal traces) aren't
            # silently lost.
            try:
                save_failed_run_logs(
                    project.name, config.name, stdout_text, stderr_text,
                )
            except Exception as _e:
                print(f"    (could not save failed-run logs: {_e})", file=sys.stderr)

        # Workspace integrity check for sandbox modes.  `fs_snapshots=disable`
        # still runs in-place inside the project repo, so it must be cleaned
        # before later cells bind or snapshot the same cache path.
        workspace_dirty = check_workspace_clean(repo_dir, workspace_baseline)
        if workspace_dirty:
            print(f"\n    WARNING: {workspace_dirty}", file=sys.stderr)

        # Verify snapshot cleanup (no leaked branches/snapshots).
        snapshot_leak = verify_snapshot_cleanup(ah_binary, repo_dir, config.name)
        if snapshot_leak:
            print(f"\n    WARNING: {snapshot_leak}", file=sys.stderr)
            if workspace_dirty:
                workspace_dirty += f"; {snapshot_leak}"
            else:
                workspace_dirty = snapshot_leak

        return RunResult(
            config_name=config.name,
            project_name=project.name,
            wall_clock_ms=round(wall_ns / 1e6, 2),
            exit_code=result.returncode,
            phases=phases,
            disk_usage_bytes=disk_usage,
            workspace_dirty=workspace_dirty,
        )

    except subprocess.TimeoutExpired:
        wall_ns = time.time_ns() - spawn_ns
        return RunResult(
            config_name=config.name, project_name=project.name,
            wall_clock_ms=round(wall_ns / 1e6, 2), exit_code=-1, phases={},
            error=f"timeout after {TIMEOUT_SEC}s",
        )
    except Exception as e:
        return RunResult(
            config_name=config.name, project_name=project.name,
            wall_clock_ms=0, exit_code=-1, phases={}, error=str(e),
        )


# ---------------------------------------------------------------------------
# Custom script execution
# ---------------------------------------------------------------------------


def run_custom_script(
    script_path: Path,
    repo_dir: Path,
    config: BenchConfig,
    ah_binary: Path,
    work_dir: Path,
    show_output: bool = False,
    extra_env: dict[str, str] | None = None,
    snapshot_mode: str | None = None,
) -> RunResult:
    """Run a custom user script in a project repo via ah sandbox.

    For vanilla config, creates a git worktree and runs the script there.
    For AH configs, runs through ``ah sandbox --fs-snapshots <provider>``.
    The script receives the project repo as its working directory.

    ``extra_env`` is merged into the child process environment for every
    config path. Used by --snapshot-modes to toggle AH_BENCH_TAKE_SNAPSHOTS=1
    so the same script run twice produces both with-snapshot and
    without-snapshot measurements without duplicating the script.

    ``snapshot_mode`` is the user-facing mode label used to disambiguate
    failed-run artifacts. It is deliberately separate from ``extra_env`` so
    log names describe the matrix cell rather than infer policy from an
    implementation-detail environment value.
    """
    script_abs = script_path.resolve()
    extra_env = extra_env or {}
    # When showing output, let stdout/stderr inherit the terminal.
    # Stderr is always captured for AH sandbox configs (for phase extraction).
    out = None if show_output else subprocess.PIPE
    err_in_place = None if show_output else subprocess.PIPE

    if config.in_place:
        # Run against a one-shot copy of the cached repo, NOT the cache
        # itself. The copy step is excluded from the measured wall-clock
        # — what the in-place arm represents is "the cost of running the
        # build assuming the workspace is already there", with zero
        # sandboxing/snapshot overhead. Without the copy the in-place
        # arm would mutate the shared cache (gitignored artifacts, .git
        # pack accumulation, deps/checksums clones), polluting every
        # downstream cell that bind-mounts or reads from the same path.
        # Order-of-cells then matters and downstream failures become
        # spurious. cp -a preserves attrs; rm -rf cleans up untimed.
        copy_root = work_dir / f"in-place-copy-{repo_dir.name}-{time.time_ns()}"
        try:
            subprocess.run(
                ["cp", "-a", f"{repo_dir}/.", str(copy_root)],
                check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                timeout=TIMEOUT_SEC,
            )
        except subprocess.CalledProcessError as e:
            stderr_msg = e.stderr.decode(errors="replace") if e.stderr else str(e)
            return RunResult(
                config_name="in-place", project_name=repo_dir.name,
                wall_clock_ms=0.0, exit_code=-1, phases={},
                error=f"failed to copy repo for in-place arm: {stderr_msg}",
            )

        try:
            spawn_ns = time.time_ns()
            in_place_env = os.environ.copy()
            in_place_env.update(extra_env)
            # In-place mode: always capture stdout so we can parse the
            # script's AH_BENCH_PHASE_* markers, regardless of --show-output.
            # If show_output is on we replay the captured stdout afterwards.
            result = subprocess.run(
                ["bash", str(script_abs)], cwd=str(copy_root),
                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                env=in_place_env,
                timeout=TIMEOUT_SEC,
            )
            wall_ns = time.time_ns() - spawn_ns
            stdout_text = result.stdout.decode(errors="replace") if result.stdout else ""
            stderr_text = result.stderr.decode(errors="replace") if result.stderr else ""
            if show_output:
                sys.stdout.write(stdout_text)
                sys.stderr.write(stderr_text)
            script_phases, script_phase_disk, script_snap_usage = extract_script_phases(stdout_text)
            # Build the phases dict: the harness's coarse "command" total
            # plus the script's fine-grained sub-phases (csources-clone,
            # koch-boot, …). They coexist by name; the renderer sums the
            # script phases into the command bar and shows them as extra columns.
            merged_phases: dict[str, float] = {"command": round(wall_ns / 1e6, 2)}
            merged_phases.update(script_phases)
            # Cache pre-population is setup, not the thing under test — keep
            # `command` comparable between `cold` and `warm-overlay` cells.
            _prepop_ms = extract_prepopulate_ms(stdout_text)
            if _prepop_ms > 0.0:
                merged_phases["prepopulate"] = round(_prepop_ms, 2)
                merged_phases["command"] = round(
                    max(0.0, merged_phases["command"] - _prepop_ms), 2
                )
            # Positive integrity check for in-place: a successful build
            # should leave *some* mark on the workspace (build artifacts,
            # fetched submodules, generated state). The check runs against
            # the COPY, not the cache — the cache stays pristine. Pairs
            # with the negative integrity check on the isolation arms.
            integrity = None
            if result.returncode == 0:
                integrity = check_workspace_modified(copy_root)
            return RunResult(
                config_name="in-place", project_name=repo_dir.name,
                wall_clock_ms=round(wall_ns / 1e6, 2),
                exit_code=result.returncode,
                phases=merged_phases,
                phase_disk=script_phase_disk,
                phase_snap_usage=script_snap_usage,
                workspace_dirty=integrity,
            )
        finally:
            # Always clean up the copy (untimed). `rm -rf` swallows ENOENT
            # so a missing copy_root isn't an error.
            subprocess.run(
                ["rm", "-rf", str(copy_root)],
                check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                timeout=600,
            )

    if config.fs_snapshots is None:
        # Vanilla: git worktree.
        wt_path = None
        phases: dict[str, float] = {}
        spawn_ns = time.time_ns()
        try:
            wt_path = create_vanilla_worktree(repo_dir, work_dir, time.time_ns() % 100000)
            t1 = time.time_ns()
            phases["workspace_provision"] = round((t1 - spawn_ns) / 1e6, 2)

            vanilla_env = os.environ.copy()
            vanilla_env.update(extra_env)
            # Always capture stdout so the script's AH_BENCH_PHASE_*
            # markers reach the harness. With --show-output we replay
            # the captured streams to the terminal afterwards.
            result = subprocess.run(
                ["bash", str(script_abs)], cwd=str(wt_path),
                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                env=vanilla_env,
                timeout=TIMEOUT_SEC,
            )
            stdout_text = result.stdout.decode(errors="replace") if result.stdout else ""
            stderr_text = result.stderr.decode(errors="replace") if result.stderr else ""
            if show_output:
                sys.stdout.write(stdout_text)
                sys.stderr.write(stderr_text)
            # Show error details and persist logs for failed runs (even
            # without --show-output), mirroring the AH sandbox branch
            # below: without this, a failed vanilla cell leaves no
            # diagnostics behind (its worktree is removed on cleanup).
            if result.returncode != 0 and not show_output:
                err_lines = [l for l in stderr_text.splitlines()
                             if "error" in l.lower() or "fail" in l.lower()]
                if err_lines:
                    import re
                    ansi = re.compile(r'\x1b\[[0-9;]*m')
                    for line in err_lines[-3:]:
                        print(f"      {ansi.sub('', line).strip()}", file=sys.stderr)
                try:
                    save_failed_run_logs(
                        repo_dir.name,
                        "vanilla",
                        stdout_text,
                        stderr_text,
                        snapshot_mode=snapshot_mode,
                    )
                except Exception as e:
                    print(f"    (could not save failed-run logs: {e})", file=sys.stderr)
            t2 = time.time_ns()
            phases["command"] = round((t2 - t1) / 1e6, 2)

            # Merge script-emitted per-phase markers next to the
            # harness's workspace_provision / command / cleanup so the
            # JSON has both views (orchestration cost AND build phases).
            script_phases, script_phase_disk, script_snap_usage = extract_script_phases(stdout_text)
            phases.update(script_phases)
            # Cache pre-population is setup, not the thing under test — keep
            # `command` comparable between `cold` and `warm-overlay` cells.
            _prepop_ms = extract_prepopulate_ms(stdout_text)
            if _prepop_ms > 0.0:
                phases["prepopulate"] = round(_prepop_ms, 2)
                phases["command"] = round(max(0.0, phases["command"] - _prepop_ms), 2)

            disk_usage = measure_dir_size(wt_path)

            remove_vanilla_worktree(repo_dir, wt_path)
            wt_path = None
            t3 = time.time_ns()
            phases["cleanup"] = round((t3 - t2) / 1e6, 2)

            return RunResult(
                config_name="vanilla", project_name=repo_dir.name,
                wall_clock_ms=round((t3 - spawn_ns) / 1e6, 2),
                exit_code=result.returncode, phases=phases,
                disk_usage_bytes=disk_usage,
                phase_disk=script_phase_disk,
                phase_snap_usage=script_snap_usage,
            )
        except Exception as e:
            return RunResult(
                config_name="vanilla", project_name=repo_dir.name,
                wall_clock_ms=round((time.time_ns() - spawn_ns) / 1e6, 2),
                exit_code=-1, phases=phases, error=str(e),
            )
        finally:
            if wt_path and wt_path.exists():
                remove_vanilla_worktree(repo_dir, wt_path)

    # AH sandbox.
    assert config.fs_snapshots is not None
    cmd: list[str] = [str(ah_binary), "sandbox"]
    cmd += ["--fs-snapshots", config.fs_snapshots]
    # The bench measures FS overhead, not network isolation. The benchmark
    # scripts pull csources, submodules, depot_tools, cargo deps, etc. — all
    # of which the production agent workflow has access to. Without network
    # the build scripts halt at the first git/curl/pip step and the cell's
    # numbers stop being a meaningful FS-overhead measurement.
    cmd += ["--allow-network", "yes"]

    # `warm-overlay` cells hand the pre-populated host cache to the sandbox as
    # an Overlay-backed cache: reads fall through to the real directory, writes
    # copy up into the session upper and are discarded at teardown
    # (specs/Sandboxing/Local-Sandboxing-on-Windows.md §5.2). That is
    # what lets a benchmark measure a WARM build without the sandboxed run ever
    # mutating the operator's cache — the reason this is `--overlay` and not
    # `--mount-rw`.
    #
    # The directory is created here (empty is fine — the script fills it during
    # its unmeasured pre-population step) because `--overlay` needs a path that
    # exists at sandbox-launch time.
    cache_mode = extra_env.get("AH_BENCH_CACHE_MODE", "cold")
    if cache_mode == "warm-overlay":
        cache_dir = _bench_cache_dir(work_dir, project_name=repo_dir.name)
        cache_dir.mkdir(parents=True, exist_ok=True)
        cmd += ["--overlay", str(cache_dir)]
        if platform.system() == "Linux":
            # Only the static mode of the Linux sandbox applies an overlay.
            cmd += ["--mode", "static"]

    cmd += ["--"]
    cmd += ["bash", str(script_abs)]

    env = os.environ.copy()
    env["RUST_LOG"] = "warn,ah::sandbox::phases=info,ah::agent::phases=info"
    env.update(extra_env)
    if cache_mode == "warm-overlay":
        # Same path inside and outside the sandbox — that identity is the whole
        # point of the overlay class ("read existing host data at same path").
        env["AH_BENCH_CACHE_DIR"] = str(cache_dir)
    if "AH_FS_SNAPSHOTS_DAEMON_SOCKET" not in env:
        socket = _find_daemon_socket(ah_binary)
        if socket:
            env["AH_FS_SNAPSHOTS_DAEMON_SOCKET"] = socket
    # Same per-cell AgentHarborFS selections the non-scripted sandbox arm
    # applies (backstore mode, Windows interpose safety-net posture).
    # Without the backstore half the `sandbox-agentharborfs-*-in-memory`
    # cells ran with the host's *default* backstore, and every scripted
    # AgentHarborFS cell wrote its upper layer into the measured checkout.
    # `just bench-nim` runs entirely through this arm, so an override that
    # reaches only `run_ah_sandbox` reaches none of the real workloads.
    apply_agentharborfs_cell_env(config, env)

    try:
        spawn_ns = time.time_ns()
        # Sandbox: always capture both stdout (for du marker) and stderr (for phases).
        # We print them after the run when --show-output.
        result = subprocess.run(
            cmd, cwd=str(repo_dir),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env=env, timeout=TIMEOUT_SEC,
        )
        wall_ns = time.time_ns() - spawn_ns

        stderr_text = result.stderr.decode(errors="replace") if result.stderr else ""
        stdout_text = result.stdout.decode(errors="replace") if result.stdout else ""
        # The harness's coarse phases come from ``ah sandbox``'s
        # tracing on stderr; the script's fine-grained build phases
        # come from AH_BENCH_PHASE_* markers on stdout. Merge them so
        # a single ``phases`` dict carries both views.
        phases = extract_phases_from_log(stderr_text)
        script_phases, script_phase_disk, script_snap_usage = extract_script_phases(stdout_text)
        phases.update(script_phases)
        # Cache pre-population is setup, not the thing under test — keep
        # `command` comparable between `cold` and `warm-overlay` cells.
        _prepop_ms = extract_prepopulate_ms(stdout_text)
        if _prepop_ms > 0.0 and "command" in phases:
            phases["prepopulate"] = round(_prepop_ms, 2)
            phases["command"] = round(max(0.0, phases["command"] - _prepop_ms), 2)
        disk_usage = _parse_du_marker(stdout_text)

        # Show captured output when --show-output.
        if show_output:
            import re
            ansi = re.compile(r'\x1b\[[0-9;]*m')
            # Print stdout (minus the AH_BENCH_DU marker line).
            for line in stdout_text.splitlines():
                if not line.startswith("AH_BENCH_DU="):
                    print(line)
            # Print non-phase stderr lines.
            for line in stderr_text.splitlines():
                clean = ansi.sub('', line).strip()
                if clean and "ah::sandbox::phases" not in clean:
                    print(f"      {clean}", file=sys.stderr)

        # Show error details for failed runs (even without --show-output).
        if result.returncode != 0 and not show_output:
            err_lines = [l for l in stderr_text.splitlines()
                         if "error" in l.lower() or "fail" in l.lower() or "not available" in l.lower()]
            if err_lines:
                import re
                ansi = re.compile(r'\x1b\[[0-9;]*m')
                for line in err_lines[-3:]:
                    print(f"      {ansi.sub('', line).strip()}", file=sys.stderr)
            try:
                save_failed_run_logs(
                    repo_dir.name,
                    config.name,
                    stdout_text,
                    stderr_text,
                    snapshot_mode=snapshot_mode,
                )
            except Exception as e:
                print(f"    (could not save failed-run logs: {e})", file=sys.stderr)

        workspace_dirty = check_workspace_clean(repo_dir)

        return RunResult(
            config_name=config.name, project_name=repo_dir.name,
            wall_clock_ms=round(wall_ns / 1e6, 2),
            exit_code=result.returncode, phases=phases,
            disk_usage_bytes=disk_usage, workspace_dirty=workspace_dirty,
            phase_disk=script_phase_disk,
                phase_snap_usage=script_snap_usage,
        )
    except subprocess.TimeoutExpired:
        return RunResult(
            config_name=config.name, project_name=repo_dir.name,
            wall_clock_ms=round((time.time_ns() - spawn_ns) / 1e6, 2),
            exit_code=-1, phases={}, error=f"timeout after {TIMEOUT_SEC}s",
        )
    except Exception as e:
        return RunResult(
            config_name=config.name, project_name=repo_dir.name,
            wall_clock_ms=0, exit_code=-1, phases={}, error=str(e),
        )


# ---------------------------------------------------------------------------
# Mock LLM server management
# ---------------------------------------------------------------------------


@dataclass
class MockServer:
    process: subprocess.Popen[bytes]
    port: int
    request_log: Path

    def stop(self) -> None:
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()


def start_mock_server(
    proxy_binary: Path,
    scenario_file: Path,
    request_log: Path,
    agent_type: str = "claude-code",
) -> MockServer:
    """Start the llm-api-proxy test server and return its port."""
    port = _find_free_port()

    cmd = [
        str(proxy_binary),
        "test-server",
        "--port", str(port),
        "--scenario-file", str(scenario_file),
        "--agent-type", agent_type,
        "--request-log", str(request_log),
        "--minimize-logs",
    ]

    env = os.environ.copy()
    env["RUST_LOG"] = "warn"

    proc = subprocess.Popen(
        cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env,
    )
    atexit.register(lambda: _kill_proc(proc))
    _wait_for_port(port, timeout=10.0, proc=proc)

    return MockServer(process=proc, port=port, request_log=request_log)


def _find_free_port() -> int:
    import socket
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _wait_for_port(port: int, timeout: float = 10.0, proc: subprocess.Popen | None = None) -> None:
    import socket
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc and proc.poll() is not None:
            stderr = proc.stderr.read().decode(errors="replace") if proc.stderr else ""
            raise RuntimeError(f"Mock server exited early (rc={proc.returncode}): {stderr[:500]}")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.5):
                return
        except OSError:
            time.sleep(0.1)
    raise TimeoutError(f"Mock server did not start on port {port} within {timeout}s")


def _kill_proc(proc: subprocess.Popen) -> None:
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()


# ---------------------------------------------------------------------------
# Agent benchmark mode — scenario-driven with mock LLM server
# ---------------------------------------------------------------------------


def run_agent_vanilla(
    project: ProjectDef,
    repo_dir: Path,
    work_dir: Path,
    mock_port: int,
    request_log: Path,
    agent_name: str,
    run_index: int,
) -> RunResult:
    """Run a real agent in a git worktree with the mock LLM server (vanilla baseline)."""
    wt_path: Path | None = None
    phases: dict[str, float] = {}
    spawn_ns = time.time_ns()

    try:
        # Phase 1: Workspace provisioning
        wt_path = create_vanilla_worktree(repo_dir, work_dir, run_index)
        t1 = time.time_ns()
        phases["workspace_provision"] = round((t1 - spawn_ns) / 1e6, 2)

        # Phase 2: Dependency setup
        if project.worktree_setup_command:
            subprocess.run(
                project.worktree_setup_command, shell=True, cwd=str(wt_path),
                check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                timeout=TIMEOUT_SEC,
            )
        t2 = time.time_ns()
        phases["dep_setup"] = round((t2 - t1) / 1e6, 2)

        # Phase 3: Launch the agent pointed at the mock server
        # Clear request log before this run.
        request_log.write_text("")

        env = os.environ.copy()
        env["ANTHROPIC_BASE_URL"] = f"http://127.0.0.1:{mock_port}"
        session_key = f"bench-vanilla-{time.time_ns()}"
        env["ANTHROPIC_API_KEY"] = session_key
        env["OPENAI_BASE_URL"] = f"http://127.0.0.1:{mock_port}/v1"
        env["OPENAI_API_KEY"] = session_key

        agent_cmd = _build_agent_command(agent_name, project.initial_prompt)
        if not agent_cmd:
            return RunResult(
                config_name="vanilla", project_name=project.name,
                wall_clock_ms=0, exit_code=-1, phases=phases,
                error=f"Agent '{agent_name}' not found on PATH",
            )

        result = subprocess.run(
            agent_cmd, cwd=str(wt_path),
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            env=env, timeout=TIMEOUT_SEC,
        )
        t3 = time.time_ns()
        phases["command"] = round((t3 - t2) / 1e6, 2)

        # Extract timing from mock server request log.
        timings = extract_timings(request_log, spawn_ns)

        disk_usage = measure_dir_size(wt_path)

        # Phase 4: Cleanup
        remove_vanilla_worktree(repo_dir, wt_path)
        wt_path = None
        t4 = time.time_ns()
        phases["cleanup"] = round((t4 - t3) / 1e6, 2)

        wall_ms = round((t4 - spawn_ns) / 1e6, 2)
        return RunResult(
            config_name="vanilla",
            project_name=project.name,
            wall_clock_ms=wall_ms,
            exit_code=result.returncode,
            phases=phases,
            disk_usage_bytes=disk_usage,
            timings=timings,
        )

    except subprocess.TimeoutExpired:
        return RunResult(
            config_name="vanilla", project_name=project.name,
            wall_clock_ms=round((time.time_ns() - spawn_ns) / 1e6, 2),
            exit_code=-1, phases=phases, error=f"timeout after {TIMEOUT_SEC}s",
        )
    except Exception as e:
        return RunResult(
            config_name="vanilla", project_name=project.name,
            wall_clock_ms=0, exit_code=-1, phases={}, error=str(e),
        )
    finally:
        if wt_path and wt_path.exists():
            remove_vanilla_worktree(repo_dir, wt_path)


# Map user-facing agent names to `ah <agent>` subcommands.
_AH_AGENT_CMDS = {"claude-code": "claude", "codex": "codex", "opencode": "opencode"}


def run_agent_ah(
    project: ProjectDef,
    repo_dir: Path,
    config: BenchConfig,
    ah_binary: Path,
    mock_port: int,
    request_log: Path,
    agent_name: str = "claude-code",
) -> RunResult:
    """Run a real agent through 'ah <agent>' with the mock LLM server."""
    assert config.fs_snapshots is not None

    # Clear request log.
    request_log.write_text("")

    ah_cmd = _AH_AGENT_CMDS.get(agent_name, agent_name)

    # Use the new `ah <agent>` shorthand (e.g., `ah claude`) instead of
    # the deprecated `ah agent start --agent <agent>`.
    cmd: list[str] = [str(ah_binary), ah_cmd]
    cmd += ["--fs-snapshots", config.fs_snapshots]
    # Select working-copy mode based on provider:
    # - disable: in-place (no isolation)
    # - git: worktree (git shadow commits)
    # - zfs/btrfs/agentharborfs-*: cow-overlay (CoW snapshots)
    if config.fs_snapshots == "disable":
        cmd += ["--working-copy", "in-place"]
    elif config.fs_snapshots == "git":
        cmd += ["--working-copy", "worktree"]
    else:
        cmd += ["--working-copy", "cow-overlay"]
    cmd += ["--non-interactive"]
    # Pass LLM API URL via --llm-api flag (direct endpoint, not proxy session).
    cmd += ["--llm-api", f"http://127.0.0.1:{mock_port}"]
    cmd += ["--llm-api-key", f"bench-ah-{config.name}-{time.time_ns()}"]
    if project.initial_prompt:
        cmd.append(project.initial_prompt)

    env = os.environ.copy()
    env["RUST_LOG"] = "warn,ah::sandbox::phases=info,ah::agent::phases=info"
    # Ensure no stale LLM env vars from vanilla runs interfere.
    for key in ["ANTHROPIC_BASE_URL", "ANTHROPIC_API_KEY", "OPENAI_BASE_URL", "OPENAI_API_KEY"]:
        env.pop(key, None)
    if "AH_FS_SNAPSHOTS_DAEMON_SOCKET" not in env:
        socket = _find_daemon_socket(ah_binary)
        if socket:
            env["AH_FS_SNAPSHOTS_DAEMON_SOCKET"] = socket

    try:
        spawn_ns = time.time_ns()
        result = subprocess.run(
            cmd, cwd=str(repo_dir),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env, timeout=TIMEOUT_SEC,
        )
        wall_ns = time.time_ns() - spawn_ns

        stderr_text = result.stderr.decode(errors="replace") if result.stderr else ""
        stdout_text = result.stdout.decode(errors="replace") if result.stdout else ""
        phases = extract_phases_from_log(stderr_text)
        timings = extract_timings(request_log, spawn_ns)

        # Log error details for failed runs.
        if result.returncode != 0 and wall_ns < 5_000_000_000:  # < 5s = likely startup failure
            err_snippet = (stderr_text + stdout_text).strip()[-200:]
            if err_snippet:
                print(f"\n    Agent error: {err_snippet[:150]}", file=sys.stderr)

        workspace_dirty = check_workspace_clean(repo_dir)

        return RunResult(
            config_name=config.name,
            project_name=project.name,
            wall_clock_ms=round(wall_ns / 1e6, 2),
            exit_code=result.returncode,
            phases=phases,
            timings=timings,
            workspace_dirty=workspace_dirty,
        )

    except subprocess.TimeoutExpired:
        return RunResult(
            config_name=config.name, project_name=project.name,
            wall_clock_ms=round((time.time_ns() - spawn_ns) / 1e6, 2),
            exit_code=-1, phases={}, error=f"timeout after {TIMEOUT_SEC}s",
        )
    except Exception as e:
        return RunResult(
            config_name=config.name, project_name=project.name,
            wall_clock_ms=0, exit_code=-1, phases={}, error=str(e),
        )


def _build_agent_command(agent_name: str, prompt: str) -> list[str] | None:
    """Build the CLI command for a vanilla agent launch."""
    if agent_name == "claude-code":
        binary = shutil.which("claude")
        if not binary:
            return None
        cmd = [binary, "--print"]
        if prompt:
            cmd.append(prompt)
        return cmd
    elif agent_name == "codex":
        binary = shutil.which("codex")
        if not binary:
            return None
        cmd = [binary, "exec"]
        if prompt:
            cmd.append(prompt)
        return cmd
    elif agent_name == "opencode":
        binary = shutil.which("opencode")
        if not binary:
            return None
        cmd = [binary]
        if prompt:
            cmd += ["--prompt", prompt]
        return cmd
    return None


# ---------------------------------------------------------------------------
# Results aggregation
# ---------------------------------------------------------------------------

def _median(values: list[float]) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    mid = len(s) // 2
    return s[mid] if len(s) % 2 else (s[mid - 1] + s[mid]) / 2


def aggregate_runs(runs: list[RunResult]) -> dict[str, Any]:
    """Compute median wall-clock time from successful runs (no errors, exit code 0)."""
    ok_runs = [r for r in runs if r.error is None and r.exit_code == 0]
    wall_times = sorted(r.wall_clock_ms for r in ok_runs)
    failed = len(runs) - len(ok_runs)
    if not wall_times:
        return {"median_ms": None, "min_ms": None, "max_ms": None, "runs": 0, "failed": failed, "total": len(runs)}

    return {
        "median_ms": round(_median(wall_times), 2),
        "min_ms": wall_times[0],
        "max_ms": wall_times[-1],
        "runs": len(wall_times),
        "failed": failed,
        "total": len(runs),
    }


def aggregate_phases(runs: list[RunResult]) -> dict[str, float]:
    """Compute median for each phase across runs."""
    ok_runs = [r for r in runs if r.error is None and r.exit_code == 0 and r.phases]
    if not ok_runs:
        return {}

    phase_names: set[str] = set()
    for r in ok_runs:
        phase_names.update(r.phases.keys())

    result: dict[str, float] = {}
    for name in sorted(phase_names):
        values = sorted(r.phases.get(name, 0.0) for r in ok_runs)
        result[name] = round(_median(values), 2)
    return result


def aggregate_disk(runs: list[RunResult]) -> int | None:
    """Compute median disk usage across runs."""
    values = sorted(r.disk_usage_bytes for r in runs if r.disk_usage_bytes is not None and r.exit_code == 0)
    if not values:
        return None
    return int(_median([float(v) for v in values]))


def build_benchmark_json(
    all_results: dict[str, dict[str, list[RunResult]]],
    cell_caveats: dict[str, str] | None = None,
) -> list[dict[str, Any]]:
    """Build ``customSmallerIsBetter`` JSON for github-action-benchmark.

    ``cell_caveats`` is appended to the wall-clock entry's ``extra`` string
    (the only free-text field the ``customSmallerIsBetter`` schema offers),
    so a cell whose number is not a shippable configuration cannot appear in
    the summary artifact — or on a dashboard rendering it — stripped of that
    fact. See `cell_caveats_for`.
    """
    entries: list[dict[str, Any]] = []
    caveats = cell_caveats or {}

    for project_name, configs in sorted(all_results.items()):
        vanilla_agg = aggregate_runs(configs.get("vanilla", []))
        vanilla_median = vanilla_agg.get("median_ms")

        for config_name, runs in sorted(configs.items()):
            agg = aggregate_runs(runs)
            median = agg.get("median_ms")
            if median is None:
                continue

            ratio_str = ""
            if vanilla_median and config_name != "vanilla" and config_name != "in-place":
                ratio = median / vanilla_median
                ratio_str = f" ({ratio:.2f}x vs vanilla)"

            caveat = caveats.get(config_name.split("/")[-1])
            extra = f"{median:.0f} ms{ratio_str}"
            if caveat:
                extra = f"{extra} -- {caveat}"
            entries.append({
                "name": f"{project_name} / {config_name} / wall_clock",
                "unit": "ms",
                "value": median,
                "extra": extra,
            })

            # Per-phase entries.
            phases = aggregate_phases(runs)
            for phase_name, phase_ms in phases.items():
                entries.append({
                    "name": f"{project_name} / {config_name} / phase_{phase_name}",
                    "unit": "ms",
                    "value": phase_ms,
                    "extra": f"{phase_ms:.0f} ms",
                })

            # Disk usage.
            disk = aggregate_disk(runs)
            if disk is not None:
                entries.append({
                    "name": f"{project_name} / {config_name} / disk_usage",
                    "unit": "bytes",
                    "value": disk,
                    "extra": _format_bytes(disk),
                })

    return entries


def cell_caveats_for(configs: list[BenchConfig]) -> dict[str, str]:
    """Collect ``BenchConfig.report_caveat`` keyed by bare config name.

    Separated from the matrix so both report pipelines (standard and
    ``--run-script``) can attach the same warnings without either having to
    know how the other labels its cells.
    """
    return {c.name: c.report_caveat for c in configs if c.report_caveat}


def build_detailed_json(
    all_results: dict[str, dict[str, list[RunResult]]],
    cell_caveats: dict[str, str] | None = None,
) -> dict[str, Any]:
    """Build a detailed results JSON with all timing and phase data.

    ``cell_caveats`` maps a **bare** config name (as in ``BenchConfig.name``)
    to a warning that must travel with the number. The ``--run-script``
    pipeline labels its cells ``"<warmup>/<snap>/<config>"``, so the lookup
    matches on the last path component — that way one caveat table serves
    both pipelines and a cell cannot lose its warning by being run through
    the scripted path (which is the path every real-compilation workload,
    including ``just bench-nim``, takes).
    """
    caveats = cell_caveats or {}
    output: dict[str, Any] = {
        "generated_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "platform": {
            "os": platform.system(),
            "arch": platform.machine(),
            "release": platform.release(),
        },
        "projects": {},
    }

    for project_name, configs in sorted(all_results.items()):
        project_data: dict[str, Any] = {}
        for config_name, runs in sorted(configs.items()):
            agg = aggregate_runs(runs)
            phases = aggregate_phases(runs)
            disk = aggregate_disk(runs)
            phase_disk_agg = aggregate_phase_disk(runs)
            phase_snap_usage_agg = aggregate_phase_snap_usage(runs)

            run_details = []
            for r in runs:
                entry: dict[str, Any] = {
                    "wall_clock_ms": r.wall_clock_ms,
                    "exit_code": r.exit_code,
                    "error": r.error,
                    "phases": r.phases,
                    "disk_usage_bytes": r.disk_usage_bytes,
                }
                if r.phase_disk:
                    entry["phase_disk_bytes"] = r.phase_disk
                if r.phase_snap_usage:
                    # Per-phase snapshot-usage figures emitted by the
                    # provider's snapshot_usage probe (Milestone 1 ZFS,
                    # Milestone 3 AgentHarborFS-FUSE, Milestone 4 btrfs).
                    # Each value is {'used': bytes|None, 'referenced':
                    # bytes|None, 'captures_content': bool}; None
                    # marks "not yet reported by this backend" and
                    # `captures_content=False` flags metadata-only
                    # snapshots (AgentHarborFS interpose) where positive
                    # byte counts would be misleading.
                    entry["phase_snap_usage"] = r.phase_snap_usage
                if r.workspace_dirty:
                    entry["workspace_dirty"] = r.workspace_dirty
                run_details.append(entry)

            cell: dict[str, Any] = {
                "aggregate": agg,
                "phases": phases,
                "disk_usage_bytes": disk,
                "runs": run_details,
            }
            if phase_disk_agg:
                cell["phase_disk_bytes"] = phase_disk_agg
            if phase_snap_usage_agg:
                # Median per-phase snapshot byte counts. Used by the
                # HTML report's ↳ snap row and by downstream analyzers
                # that want a single representative figure per phase
                # without folding through `runs[*].phase_snap_usage`.
                cell["phase_snap_usage"] = phase_snap_usage_agg
            caveat = caveats.get(config_name.split("/")[-1])
            if caveat:
                cell["caveat"] = caveat
            project_data[config_name] = cell
        output["projects"][project_name] = project_data

    return output


def aggregate_phase_disk(runs: list[RunResult]) -> dict[str, int]:
    """Compute median per-phase cumulative working-tree size across runs.

    Same shape contract as aggregate_phases: takes the median across
    successful runs to suppress outliers from a single bad sample.
    Returns an empty dict when no run carried phase-disk markers (i.e.
    the script didn't source lib-ah-snapshot.sh, or AH_BENCH_PHASE_DISK=0
    was set in env to disable per-phase du).
    """
    ok_runs = [r for r in runs if r.error is None and r.exit_code == 0 and r.phase_disk]
    if not ok_runs:
        return {}
    phase_names: set[str] = set()
    for r in ok_runs:
        phase_names.update(r.phase_disk.keys())
    out: dict[str, int] = {}
    for name in phase_names:
        values = sorted(r.phase_disk.get(name, 0) for r in ok_runs)
        out[name] = int(_median([float(v) for v in values]))
    return out


def aggregate_phase_snap_usage(
    runs: list[RunResult],
) -> dict[str, dict[str, object]]:
    """Compute median per-phase snapshot byte counts across runs.

    Each entry mirrors the raw `RunResult.phase_snap_usage` shape:
        {'used': Optional[int], 'referenced': Optional[int],
         'captures_content': bool}

    The aggregation takes the median across successful runs for each
    numeric field (None values are dropped before computing the
    median; if every run reports None the aggregated value stays None).
    `captures_content` is True if any run reports True — once a
    backend introspects, it always introspects; mixed values would
    only happen if the provider changed mid-suite.

    Returns an empty dict when no run carried snap-usage markers
    (e.g. snap=none mode, or the provider's default trait impl
    returned None).
    """
    ok_runs = [
        r for r in runs
        if r.error is None and r.exit_code == 0 and r.phase_snap_usage
    ]
    if not ok_runs:
        return {}
    phase_names: set[str] = set()
    for r in ok_runs:
        phase_names.update(r.phase_snap_usage.keys())
    out: dict[str, dict[str, object]] = {}
    for name in phase_names:
        used_vals: list[float] = []
        ref_vals: list[float] = []
        captures = False
        for r in ok_runs:
            entry = r.phase_snap_usage.get(name)
            if not isinstance(entry, dict):
                continue
            u = entry.get("used")
            if isinstance(u, int):
                used_vals.append(float(u))
            ref = entry.get("referenced")
            if isinstance(ref, int):
                ref_vals.append(float(ref))
            if bool(entry.get("captures_content")):
                captures = True
        out[name] = {
            "used": int(_median(used_vals)) if used_vals else None,
            "referenced": int(_median(ref_vals)) if ref_vals else None,
            "captures_content": captures,
        }
    return out


# ---------------------------------------------------------------------------
# HTML report generation
# ---------------------------------------------------------------------------

def generate_html_report(
    detailed_json: dict[str, Any],
    benchmark_json: list[dict[str, Any]],
    output_path: Path,
    *,
    sidecar_data_url: str | None = None,
) -> None:
    """Generate the HTML report.

    Two modes:
    - ``sidecar_data_url=None`` (default): inline the JSON into the HTML so
      the file is self-contained and can be shared as a single artifact.
    - ``sidecar_data_url="<relative-or-absolute-url>"``: write only
      ``window.BENCH_DATA_URL = <url>``; the template fetches the JSON
      at view time. This keeps the report and its data in lock-step
      across re-runs without re-rendering, at the cost of needing to
      serve the directory over http:// (most browsers block file://
      fetch for security).
    """
    template_path = BENCH_DIR / "report" / "index.html"
    if template_path.exists():
        template = template_path.read_text(encoding="utf-8")
        if sidecar_data_url is not None:
            replacement = (
                f"window.BENCH_DATA_URL = {json.dumps(sidecar_data_url)};\n"
                f"window.BENCH_SUMMARY = {json.dumps(benchmark_json)};"
            )
        else:
            replacement = (
                f"window.BENCH_DATA = {json.dumps(detailed_json)};\n"
                f"window.BENCH_SUMMARY = {json.dumps(benchmark_json)};"
            )
        html = template.replace("/* BENCH_DATA_PLACEHOLDER */", replacement)
    else:
        html = (
            f"<!DOCTYPE html><html><head><title>Agent Harbor Benchmarks</title></head>"
            f"<body><pre>{json.dumps(detailed_json, indent=2)}</pre></body></html>"
        )
    output_path.write_text(html, encoding="utf-8")
    print(f"HTML report: {output_path}")


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

def _run_quiet(cmd: list[str], **kwargs: Any) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, **kwargs)


_BENCH_RUNTIME_PREFIX = "ah-bench-"
_BENCH_RUNTIME_OWNER_FILE = ".owner.json"
_BENCH_RUNTIME_LOCK_FILE = ".benchmark.lock"

# Windows-only: the byte offset at which the advisory lock is placed.
# ``msvcrt.locking`` installs a *mandatory* byte-range lock, so locking
# byte 0 — where the owner JSON is written — would make the metadata
# unreadable from every other handle (the contention owner-report below,
# ``read_text`` in tests, or any external inspector all fail with
# ``PermissionError``). Locking a single sentinel byte far beyond any real
# content instead (Windows permits locks past EOF) keeps ``[0, len)``
# readable while still giving two harnesses a shared byte to contend on.
# This mirrors SQLite's "pending byte" technique.
_WINDOWS_LOCK_BYTE_OFFSET = 0x4000_0000


class BenchmarkAlreadyRunningError(RuntimeError):
    """Raised when shared benchmark state is already owned by another run."""


def _global_benchmark_lock_dir() -> Path:
    """Return one per-user lock directory shared by every git worktree."""
    override = os.environ.get("AH_BENCH_LOCK_DIR")
    if override:
        return Path(override).expanduser()
    if IS_WINDOWS:
        base = Path(os.environ.get("LOCALAPPDATA", tempfile.gettempdir()))
        return base / "AgentHarbor" / "bench-harness"
    runtime = os.environ.get("XDG_RUNTIME_DIR")
    if runtime:
        return Path(runtime) / "agent-harbor" / "bench-harness"
    return Path.home() / ".cache" / "agent-harbor" / "bench-harness"


def _acquire_benchmark_lock(lock_dir: Path) -> BinaryIO:
    """Acquire the cross-process lock protecting shared benchmark state.

    Although per-run work directories are isolated, provider daemons, repo
    caches, FUSE mounts, interpose state, and default report paths are shared.
    Concurrent harnesses therefore cannot produce trustworthy results. The
    lock is advisory but all harness entry points acquire it before sweeping or
    creating runtime state.
    """
    lock_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    if not IS_WINDOWS:
        # The fallback lives below ~/.cache, whose default permissions are
        # often world-readable. Keep both the owner metadata and the lock
        # itself private even when the parent cache directory is not.
        lock_dir.chmod(0o700)
    lock_path = lock_dir / _BENCH_RUNTIME_LOCK_FILE
    open_flags = os.O_RDWR | os.O_CREAT
    if hasattr(os, "O_BINARY"):
        open_flags |= os.O_BINARY
    if not IS_WINDOWS and hasattr(os, "O_NOFOLLOW"):
        # The per-user directory already prevents other users from replacing
        # the entry. O_NOFOLLOW additionally avoids clobbering a symlink left
        # by an earlier local process or a manually configured override.
        open_flags |= os.O_NOFOLLOW
    descriptor = os.open(lock_path, open_flags, 0o600)
    if not IS_WINDOWS:
        os.fchmod(descriptor, 0o600)
    handle = os.fdopen(descriptor, "r+b", buffering=0)
    try:
        if IS_WINDOWS:
            import msvcrt

            # Lock the sentinel byte (see _WINDOWS_LOCK_BYTE_OFFSET) rather
            # than byte 0 so the owner metadata at the start of the file
            # stays readable from other handles.
            handle.seek(_WINDOWS_LOCK_BYTE_OFFSET)
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as e:
        try:
            handle.seek(0)
            owner = json.loads(
                handle.read().decode(errors="replace").strip("\0\r\n ")
            )
            if not isinstance(owner, dict):
                owner = {}
        except (OSError, ValueError):
            owner = {}
        handle.close()
        details: list[str] = []
        owner_pid = owner.get("pid")
        owner_started_ns = owner.get("started_ns")
        if isinstance(owner_pid, int) and not isinstance(owner_pid, bool):
            details.append(f"pid={owner_pid}")
        if isinstance(owner_started_ns, int) and not isinstance(owner_started_ns, bool):
            details.append(f"started_ns={owner_started_ns}")
        detail = f" Current owner: {', '.join(details)}." if details else ""
        raise BenchmarkAlreadyRunningError(
            f"another benchmark harness is already using shared state under "
            f"{lock_dir}.{detail} Wait for it to finish before retrying."
        ) from e

    owner = {
        "pid": os.getpid(),
        "started_ns": time.time_ns(),
    }
    handle.seek(0)
    handle.truncate()
    handle.write((json.dumps(owner) + "\n").encode())
    handle.flush()
    return handle


def _release_benchmark_lock(handle: BinaryIO) -> None:
    """Release a handle returned by ``_acquire_benchmark_lock``."""
    if handle.closed:
        return
    try:
        if IS_WINDOWS:
            import msvcrt

            handle.seek(_WINDOWS_LOCK_BYTE_OFFSET)
            msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl

            fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
    finally:
        handle.close()


def _process_is_alive(pid: int) -> bool:
    """Conservatively determine whether an owner PID still exists.

    A false positive merely retains a stale directory for another cleanup
    pass; a false negative could delete a live benchmark's workspace. Errors
    and permission denials therefore resolve to ``True``.
    """
    if pid <= 0:
        return False
    if IS_WINDOWS:
        try:
            import ctypes
            from ctypes import wintypes

            process_query_limited_information = 0x1000
            still_active = 259
            kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
            kernel32.OpenProcess.restype = wintypes.HANDLE
            kernel32.GetExitCodeProcess.argtypes = [wintypes.HANDLE, wintypes.LPDWORD]
            kernel32.GetExitCodeProcess.restype = wintypes.BOOL
            kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
            kernel32.CloseHandle.restype = wintypes.BOOL

            handle = kernel32.OpenProcess(process_query_limited_information, False, pid)
            if not handle:
                error = ctypes.get_last_error()
                # ERROR_INVALID_PARAMETER is what OpenProcess reports for a
                # PID that does not exist. Access denial and unknown failures
                # remain conservative live results.
                return error != 87
            try:
                exit_code = wintypes.DWORD()
                if not kernel32.GetExitCodeProcess(handle, ctypes.byref(exit_code)):
                    return True
                return exit_code.value == still_active
            finally:
                kernel32.CloseHandle(handle)
        except (AttributeError, OSError):
            return True

    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except OSError:
        return True
    return True


def _sweep_stale_bench_runtime(runtime_parent: Path) -> list[Path]:
    """Remove only dead, harness-owned run directories below ``runtime_parent``.

    Older harness versions removed the shared parent recursively at startup,
    which could delete another concurrently running benchmark. Every new run
    owns a unique ``ah-bench-*`` child with a PID marker. Live, unmarked, and
    malformed children are retained conservatively; only a well-formed child
    whose owner is confirmed dead is eligible for removal.
    """
    removed: list[Path] = []
    try:
        children = list(runtime_parent.iterdir())
    except FileNotFoundError:
        return removed

    for child in children:
        if (
            not child.name.startswith(_BENCH_RUNTIME_PREFIX)
            or child.is_symlink()
            or not child.is_dir()
        ):
            continue
        owner_path = child / _BENCH_RUNTIME_OWNER_FILE
        try:
            owner = json.loads(owner_path.read_text(encoding="utf-8"))
            pid = owner.get("pid") if isinstance(owner, dict) else None
            if isinstance(pid, bool) or not isinstance(pid, int) or pid <= 0:
                raise ValueError("owner marker must contain a positive integer pid")
        except FileNotFoundError:
            print(
                f"  Retaining unowned benchmark runtime directory: {child}",
                file=sys.stderr,
            )
            continue
        except (OSError, ValueError) as e:
            print(
                f"  Retaining benchmark runtime directory with invalid owner "
                f"marker {owner_path}: {e}",
                file=sys.stderr,
            )
            continue

        if owner.get("keep") is True:
            continue
        if _process_is_alive(pid):
            continue

        print(f"  Sweeping stale benchmark runtime: {child}")
        try:
            shutil.rmtree(child)
        except FileNotFoundError:
            pass  # Another concurrent sweeper removed the same dead run.
        except OSError as e:
            print(f"    WARNING: could not remove {child}: {e}", file=sys.stderr)
            continue
        removed.append(child)

    return removed


def _create_bench_runtime_root(runtime_parent: Path) -> Path:
    """Sweep dead owned runs, then create and mark this process's run root."""
    _sweep_stale_bench_runtime(runtime_parent)
    run_root = Path(tempfile.mkdtemp(prefix=_BENCH_RUNTIME_PREFIX, dir=str(runtime_parent)))
    owner_path = run_root / _BENCH_RUNTIME_OWNER_FILE
    try:
        owner_path.write_text(
            json.dumps({"pid": os.getpid(), "created_ns": time.time_ns()}) + "\n",
            encoding="utf-8",
        )
    except OSError:
        shutil.rmtree(run_root, ignore_errors=True)
        raise
    return run_root


def _mark_bench_runtime_retained(run_root: Path) -> None:
    """Make a ``--keep-clones`` run durable across later startup sweeps."""
    owner_path = run_root / _BENCH_RUNTIME_OWNER_FILE
    owner = json.loads(owner_path.read_text(encoding="utf-8"))
    if not isinstance(owner, dict):
        raise ValueError(f"invalid benchmark runtime owner marker: {owner_path}")
    owner["keep"] = True
    owner["retained_ns"] = time.time_ns()
    replacement = owner_path.with_suffix(".json.new")
    replacement.write_text(json.dumps(owner) + "\n", encoding="utf-8")
    replacement.replace(owner_path)


# Map each config to the test filesystem root it needs.
# None means any filesystem works (no special requirement).
_CONFIG_FS_ROOTS: dict[str, str | None] = {
    "in-place": None,
    "vanilla": None,
    "ah-in-place": None,
    "ah-git": None,
    "ah-zfs": "zfs",
    "ah-btrfs": "btrfs",
    # AgentHarborFS FUSE requires the source repo to reside inside a FUSE mount so
    # that the sandbox can probe ``.agentharborfs/control`` to discover the host.
    "ah-agentharborfs-fuse": "fuse",
    "ah-agentharborfs-fuse-in-memory": "fuse",
    "ah-agentharborfs-interpose": None,  # interpose works with any directory (LD_PRELOAD)
}


def _detect_test_fs_roots() -> dict[str, Path]:
    """Detect available test filesystem roots.

    Uses the worktree-specific paths from daemonctl when available,
    falling back to the persistent test filesystem paths.
    """
    roots: dict[str, Path] = {}

    # ZFS test dataset — find via zfs get mountpoint.
    zfs_path = _find_zfs_test_dataset()
    if zfs_path:
        roots["zfs"] = zfs_path

    # Btrfs test subvolume
    btrfs_path = Path.home() / ".cache/agent-harbor/btrfs_mount/test_subvol"
    if btrfs_path.is_dir():
        roots["btrfs"] = btrfs_path

    # AgentHarborFS FUSE mount — prefer worktree-specific mount from daemonctl
    fuse_path = _find_fuse_mount()
    if fuse_path and fuse_path.is_dir():
        roots["fuse"] = fuse_path

    return roots


def _find_zfs_test_dataset() -> Path | None:
    """Find the ZFS test dataset mount point.

    Checks both native dataset (rpool/AH_test_zfs/test_dataset) and
    file-backed pool (AH_test_zfs/test_dataset) via `zfs get mountpoint`.
    """
    if not shutil.which("zfs"):
        return None

    # Try candidate dataset names.
    candidates = ["AH_test_zfs/test_dataset"]

    # Check if there's a native dataset under the host pool.
    try:
        result = subprocess.run(
            ["zfs", "list", "-H", "-o", "name"],
            capture_output=True, text=True, timeout=5,
        )
        if result.returncode == 0:
            for line in result.stdout.splitlines():
                if line.strip().endswith("/AH_test_zfs/test_dataset"):
                    candidates.insert(0, line.strip())
    except (subprocess.TimeoutExpired, Exception):
        pass

    for dataset in candidates:
        try:
            result = subprocess.run(
                ["zfs", "get", "-H", "-o", "value", "mountpoint", dataset],
                capture_output=True, text=True, timeout=5,
            )
            if result.returncode == 0:
                mp = Path(result.stdout.strip())
                if mp.is_dir():
                    return mp
        except (subprocess.TimeoutExpired, Exception):
            continue

    return None


def _find_fuse_mount() -> Path | None:
    """Find the AgentHarborFS FUSE mount point.

    Prefers the live mount reported by `daemonctl fuse status` (the daemon
    can choose a path other than the default — e.g. `/tmp/agentharborfs` —
    depending on its config), then falls back to the configured default
    via `print-mount-point`, then to the persistent test mount at
    `~/.cache/agent-harbor/fuse_mount`.
    """
    daemonctl = find_binary("ah-fs-snapshots-daemonctl")
    if daemonctl:
        # Live mount reported by the running daemon. This is authoritative
        # whenever the daemon mounted at a path other than the
        # `print-mount-point` default (e.g. tests that pin a tmpfs path).
        try:
            result = subprocess.run(
                [str(daemonctl), "fuse", "status", "--json"],
                capture_output=True, text=True, timeout=5,
            )
            if result.returncode == 0:
                import json as _json
                doc = _json.loads(result.stdout)
                mp = doc.get("mount_point") or ""
                if mp:
                    path = Path(mp)
                    if path.is_dir() and (path / ".agentharborfs" / "control").exists():
                        return path
        except (subprocess.TimeoutExpired, Exception):
            pass

        try:
            result = subprocess.run(
                [str(daemonctl), "print-mount-point"],
                capture_output=True, text=True, timeout=5,
            )
            if result.returncode == 0:
                path = Path(result.stdout.strip())
                if path.is_dir() and (path / ".agentharborfs" / "control").exists():
                    return path
        except (subprocess.TimeoutExpired, Exception):
            pass

    # Fallback: search for worktree-specific mounts in XDG_RUNTIME_DIR.
    # Linux/macOS only. The Windows AgentHarborFS *WinFsp* transport is driven
    # by ioctl on the mount rather than a POSIX-style /run/user socket, and
    # `os.getuid()` itself is Unix-only. (The interpose transport does run a
    # daemon on Windows, but over a named pipe — see `_find_daemon_socket`.)
    if not IS_WINDOWS:
        import glob
        runtime = os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
        for pattern in [f"{runtime}/agentharborfs-*"]:
            for p in sorted(glob.glob(pattern)):
                try:
                    control = Path(p) / ".agentharborfs" / "control"
                    if control.exists():
                        return Path(p)
                except OSError:
                    continue  # Stale FUSE mount

    # Fallback: persistent test mount. Wrap in try/except because a stale
    # mount can return ENOTCONN ("Transport endpoint is not connected") on
    # is_dir(), which would crash the entire bench harness.
    try:
        persistent = Path.home() / ".cache/agent-harbor/fuse_mount"
        if persistent.is_dir() and (persistent / ".agentharborfs" / "control").exists():
            return persistent
    except OSError:
        pass  # Stale FUSE mount; nothing to do here.

    return None


def _zfs_available() -> bool:
    """Return True when a supported host has the ``zfs`` userland.

    Kernel/OS support alone is not runtime availability: the provider invokes
    the ``zfs`` CLI and the benchmark additionally needs its dedicated test
    dataset. The dataset is checked separately by ``_provider_availability``.
    """
    return (IS_LINUX or IS_MACOS) and shutil.which("zfs") is not None


def _agentharborfs_fuse_available() -> tuple[bool, str]:
    """Return (available, reason) for the agentharborfs-fuse provider.

    Despite the historical ``-fuse`` suffix the provider is **not**
    FUSE-specific — it is the "kernel-level overlay" variant of AgentHarborFS,
    backed by a different driver on each OS. See
    ``specs/AgentHarborFS/AgentHarborFS.md`` § "Conceptual Model" for the
    cross-platform table that pairs each kernel overlay with its
    worldview-swap mechanism.

      * Linux:   FUSE via libfuse (always present in a sandboxed dev shell).
                 Worldview-swap: user + mount namespaces.
      * macOS:   FSKit (with macFUSE/FUSE-T fallback). macFUSE installs
                 as a kext bundle under `/Library/Filesystems/macfuse.fs`
                 (or legacy `osxfuse.fs`). Not present on a stock macOS;
                 many developer machines have it, others don't.
                 Worldview-swap: ``chroot(2)`` (root-privileged).
      * Windows: WinFsp — installs under `%ProgramFiles%\\WinFsp` and
                 ships ``launcher-{x64,a64}.exe`` plus a registry key
                 at ``HKLM\\SOFTWARE\\WOW6432Node\\WinFsp\\InstallDir``.
                 Worldview-swap: ``subst`` / ``DefineDosDevice``.
                 ``agentharborfs-winfsp-host.exe`` is auto-spawned by the
                 provider on demand (see
                 ``crates/ah-fs-snapshots/src/agentharborfs.rs``
                 ``ensure_process_winfsp_host``) so a pre-mounted drive
                 is NOT a prerequisite — WinFsp being *installed* is
                 the only host-side requirement.

    The reason string is what gets printed by the
    `--list-providers` debug entry so the user can see *why* a
    config is being filtered out.
    """
    if IS_LINUX:
        return True, "libfuse (always available on Linux dev shells)"
    if IS_MACOS:
        for candidate in (
            "/Library/Filesystems/macfuse.fs",
            "/Library/Filesystems/osxfuse.fs",
        ):
            if Path(candidate).is_dir():
                return True, f"macFUSE installed ({candidate})"
        return False, (
            "macFUSE not installed — install via `brew install --cask macfuse` "
            "or download from https://osxfuse.github.io/ to enable agentharborfs-fuse"
        )
    if IS_WINDOWS:
        # WinFsp's installer drops:
        #   * `<InstallDir>\bin\launcher-x64.exe` (or `-a64.exe` on
        #     arm64; the legacy `-x86.exe` is shipped too but only the
        #     arch-matched binary actually launches).
        #   * `<InstallDir>\bin\winfsp-x64.dll` (the user-mode FSP
        #     runtime our daemon load-links against; without this DLL
        #     the daemon can't mount).
        #   * Registry key `HKLM\SOFTWARE\WOW6432Node\WinFsp\InstallDir`
        #     pointing at the install root.
        # The old detection probed for `winfsp.launcher.exe` (a name
        # that has never existed in any WinFsp release) and so reported
        # "not installed" on every Windows host that actually had
        # WinFsp.  Probe the real launcher name + the registry key.
        #
        # NOTE: this probe answers "can the kernel-overlay transport
        # run at all?" — the `agentharborfs-fuse` cell *label* is separately
        # gated out on Windows in `_build_script_matrix` (see
        # `_CELL_NAME_PLATFORM_GATES`) because "FUSE" is a Linux/macOS
        # kernel concept; on Windows the same transport surfaces as
        # `agentharborfs-winfsp`. Returning True here still lets a
        # Windows-labelled `agentharborfs-winfsp` cell (whose canonical
        # provider aliases back to `agentharborfs-fuse`) run.
        import platform as _platform
        arch_tag = "a64" if _platform.machine().lower() in ("arm64", "aarch64") else "x64"
        launcher_name = f"launcher-{arch_tag}.exe"
        # Registry first — definitive, no guessing about Program Files.
        try:
            import winreg  # type: ignore
            for hive in (winreg.HKEY_LOCAL_MACHINE,):
                for subkey in (r"SOFTWARE\WOW6432Node\WinFsp", r"SOFTWARE\WinFsp"):
                    try:
                        with winreg.OpenKey(hive, subkey) as k:
                            install_dir, _ = winreg.QueryValueEx(k, "InstallDir")
                            launcher = Path(install_dir) / "bin" / launcher_name
                            if launcher.exists():
                                return True, f"WinFsp installed at {install_dir} (registry)"
                    except OSError:
                        continue
        except ImportError:
            pass
        # Fall back to Program Files probe with the correct launcher name.
        for env in ("PROGRAMFILES(X86)", "PROGRAMFILES"):
            base = os.environ.get(env)
            if base and (Path(base) / "WinFsp" / "bin" / launcher_name).exists():
                return True, f"WinFsp installed under {base}\\WinFsp"
        return False, (
            "WinFsp not installed — download from https://winfsp.dev/ to "
            "enable agentharborfs-fuse on Windows (provider name `agentharborfs-fuse` is "
            "a cross-platform alias that maps to WinFsp on Windows, FUSE on "
            "Linux, macFUSE on macOS)"
        )
    return False, f"agentharborfs-fuse not supported on this platform ({platform.system()})"


def _shared_fskit_mount_point() -> Path | None:
    """Resolve the shared FSKit mount the way the provider does, read-only.

    Mirrors ``AgentHarborFsProvider::discover_existing_fskit_mount``
    (``crates/ah-fs-snapshots/src/agentharborfs.rs``) candidate order:

      1. ``$AGENTHARBORFS_FSKIT_MOUNT_POINT``
      2. the current-mount pointer written by ``create-test-filesystems.sh``
         (``~/.cache/agent-harbor/fskit_mount.current``), whose *contents* are
         the real per-mount path
      3. the legacy fixed path ``~/.cache/agent-harbor/fskit_mount``

    A candidate counts only if it is an actual mount point, which is what
    distinguishes a live volume from a leftover empty directory (the pointer is
    routinely stale — it keeps naming a mount that has since been torn down).
    The provider additionally runs a `snapshot_list` liveness RPC; that is
    deliberately not replicated here because these probes must stay read-only.
    """
    candidates: list[Path] = []
    env_path = os.environ.get("AGENTHARBORFS_FSKIT_MOUNT_POINT", "").strip()
    if env_path:
        candidates.append(Path(env_path))
    cache = Path.home() / ".cache" / "agent-harbor"
    pointer = cache / "fskit_mount.current"
    try:
        if pointer.is_file():
            recorded = pointer.read_text(encoding="utf-8").strip()
            if recorded:
                candidates.append(Path(recorded))
    except OSError:
        pass
    candidates.append(cache / "fskit_mount")

    for candidate in candidates:
        try:
            if candidate.is_dir() and os.path.ismount(candidate):
                return candidate
        except OSError:
            continue
    return None


def _agentharborfs_fskit_available() -> tuple[bool, str]:
    """Return (available, reason) for the FSKit transport.

    FSKit is Apple's native filesystem framework, macOS 15.4+ only,
    and requires the `AgentHarborFS` extension to be installed and activated.
    Availability probes must be read-only because they run before the global
    benchmark lock; ``pluginkit`` provides the same registration check used by
    ``scripts/check-test-filesystems.sh`` without mounting a smoke workspace.
    """
    if not IS_MACOS:
        return False, f"FSKit is macOS-only (current OS: {platform.system()})"
    try:
        version = platform.mac_ver()[0]
        if not version:
            return False, "could not determine macOS version (platform.mac_ver returned empty)"
        major, minor = (int(x) for x in version.split(".")[:2])
        if (major, minor) < (15, 4):
            return False, f"FSKit requires macOS 15.4+, found {version}"
        pluginkit = shutil.which("pluginkit")
        if pluginkit is None:
            return False, "`pluginkit` is unavailable, so FSKit registration cannot be verified"
        result = subprocess.run(
            [pluginkit, "-m", "-p", "com.apple.fskit.fsmodule"],
            capture_output=True,
            text=True,
            timeout=10,
        )
        extension_id = "com.agentharbor.AgentHarbor.AgentHarborFS"
        if result.returncode != 0 or extension_id not in result.stdout:
            return False, (
                "AgentHarborFS is not registered with pluginkit; activate it in "
                "System Settings → General → Login Items & Extensions → File "
                "System Extensions"
            )
        # Registration is necessary but NOT sufficient: `overlay_fskit`
        # provisioning reuses a *shared, already-mounted* volume and fails hard
        # when there is none. `AgentHarborFsProvider::shared_fskit_mount_usable`
        # (crates/ah-fs-snapshots/src/agentharborfs.rs) is the provider-side gate, and
        # its doc comment is explicit that a host without a usable shared mount
        # must report the mode *unavailable* "rather than attempted and failed".
        #
        # Without this check the probe reported `agentharborfs-fskit` as available on a
        # host with no shared mount, so the cell ran, provisioning created a
        # throwaway mount it could not hand across the process boundary, and the
        # workload then executed against a bare directory with no source repo —
        # surfacing as an opaque `exit=2` in ~90ms with a 0ms command phase.
        #
        # Kept read-only (no mounting, no RPC) because availability probes run
        # before the global benchmark lock — see this function's docstring.
        mount_point = _shared_fskit_mount_point()
        if mount_point is None:
            return False, (
                "no usable shared FSKit mount was found (checked "
                "$AGENTHARBORFS_FSKIT_MOUNT_POINT, ~/.cache/agent-harbor/"
                "fskit_mount.current, ~/.cache/agent-harbor/fskit_mount); "
                "run `just create-test-filesystems` to provision one"
            )
        return True, (
            f"macOS {version} supports FSKit; AgentHarborFS is registered; "
            f"shared mount {mount_point}"
        )
    except (ValueError, IndexError) as e:
        return False, f"could not parse macOS version: {e}"
    except (subprocess.TimeoutExpired, OSError) as e:
        return False, f"FSKit registration probe failed: {e}"


def _agentharborfs_interpose_available() -> tuple[bool, str]:
    """Interpose hooks syscalls in-process via a shared-library shim."""
    if IS_LINUX:
        return True, "LD_PRELOAD on Linux"
    if IS_MACOS:
        return True, "DYLD_INSERT_LIBRARIES on macOS"
    if IS_WINDOWS:
        return True, "Detours DLL injection on Windows"
    return False, f"interpose not supported on this platform ({platform.system()})"


# Suffixes a provider name may carry to select a *variant* of one transport,
# in the order they are stripped: `<base>[-<backstore>][-no-safety-net]`.
#
# They live here, in one place, because four separate functions have to strip
# them identically — `_provider_platform_support`, `_provider_availability`,
# `_provider_required_fs_key` and `_build_script_matrix`. A suffix understood
# by only some of them yields the worst possible failure: a cell that appears
# in the report under the variant's name while having silently run the base
# configuration. That has happened before with `-in-memory` (see
# `ScriptedCellBackstoreTests`), which is why the parsing is shared rather
# than repeated.
_BACKSTORE_SUFFIXES = ("-in-memory", "-hostfs")

# Windows measurement variant: drop the § 5.8 per-process device map (and with
# it the WinFsp mount it targets) from an interpose session, so the cell prices
# FsCore + FD forwarding with no transport in the path. See
# `apply_windows_interpose_safety_net_env` for why this is a measurement
# configuration and not a shippable posture.
_NO_SAFETY_NET_SUFFIX = "-no-safety-net"


@dataclass(frozen=True)
class ProviderVariant:
    """A provider name split into its transport and its variant selectors."""

    base: str
    backstore: str | None
    safety_net_off: bool


def _decompose_provider(name: str) -> ProviderVariant:
    """Split a `--fs` provider name into base transport plus variant flags.

    Only `agentharborfs-*` names carry variant suffixes; every other provider
    is returned unchanged so a filesystem literally named `foo-hostfs` could
    never be silently reinterpreted.
    """
    base = name
    safety_net_off = False
    backstore: str | None = None
    if base.startswith("agentharborfs-") and base.endswith(_NO_SAFETY_NET_SUFFIX):
        base = base[: -len(_NO_SAFETY_NET_SUFFIX)]
        safety_net_off = True
    if base.startswith("agentharborfs-"):
        for suffix in _BACKSTORE_SUFFIXES:
            if base.endswith(suffix):
                base = base[: -len(suffix)]
                backstore = suffix[1:]
                break
    return ProviderVariant(
        base=base, backstore=backstore, safety_net_off=safety_net_off
    )


def _provider_platform_support(name: str) -> tuple[bool, str]:
    """Return whether a provider is meaningful on the current platform.

    This deliberately answers only the static compatibility question. Runtime
    prerequisites (CLI tools, activated transports, and writable benchmark
    roots) belong to ``_provider_availability``. Keeping the two concepts
    separate lets cross-platform matrices skip genuinely inapplicable cells
    while treating a missing prerequisite for a supported, explicitly
    requested cell as a benchmark configuration failure.
    """
    if name in ("disable", "git"):
        return True, "platform-independent"
    if name == "zfs":
        if IS_LINUX or IS_MACOS:
            return True, f"ZFS is supported on {platform.system()}"
        return False, f"zfs not supported on this platform ({platform.system()})"
    if name == "btrfs":
        if IS_LINUX:
            return True, "Btrfs is supported on Linux"
        return False, f"btrfs is Linux-only (current OS: {platform.system()})"
    if name == "agentharborfs-fuse":
        if IS_LINUX or IS_MACOS or IS_WINDOWS:
            return True, f"AgentHarborFS kernel overlay is supported on {platform.system()}"
        return False, f"agentharborfs-fuse not supported on this platform ({platform.system()})"
    if name == "agentharborfs-winfsp":
        if IS_WINDOWS:
            return True, "WinFsp transport is supported on Windows"
        return False, f"agentharborfs-winfsp is Windows-only (current OS: {platform.system()})"
    if name == "agentharborfs-fskit":
        if not IS_MACOS:
            return False, f"FSKit is macOS-only (current OS: {platform.system()})"
        try:
            version = platform.mac_ver()[0]
            if not version:
                return False, "could not determine macOS version"
            major, minor = (int(x) for x in version.split(".")[:2])
            if (major, minor) < (15, 4):
                return False, f"FSKit requires macOS 15.4+, found {version}"
            return True, f"FSKit is supported on macOS {version}"
        except (ValueError, IndexError) as e:
            return False, f"could not parse macOS version: {e}"
    if name == "agentharborfs-interpose":
        if IS_LINUX or IS_MACOS or IS_WINDOWS:
            return True, f"AgentHarborFS interpose is supported on {platform.system()}"
        return False, f"interpose not supported on this platform ({platform.system()})"
    if name == "agentharborfs":
        for variant in (
            "agentharborfs-winfsp",
            "agentharborfs-fuse",
            "agentharborfs-fskit",
            "agentharborfs-interpose",
        ):
            ok, reason = _provider_platform_support(variant)
            if ok:
                return True, f"auto-select can use {variant}: {reason}"
        return False, "no AgentHarborFS transport is supported on this platform"
    variant = _decompose_provider(name)
    if variant.base == name:
        # No variant suffix was recognised, so recursing would loop forever.
        return False, f"unknown provider '{name}'"
    if variant.base == "agentharborfs-interpose" and variant.backstore == "in-memory":
        return (
            False,
            "supervised AgentHarborFS interpose currently supports HostFs backstores only",
        )
    if variant.safety_net_off:
        # The safety net *is* the § 5.8 Windows device map; there is no such
        # mechanism to disable on POSIX, where the interpose shim redirects
        # unaided. Offering the cell elsewhere would advertise a distinction
        # the platform does not have.
        if variant.base != "agentharborfs-interpose":
            return (
                False,
                f"'{_NO_SAFETY_NET_SUFFIX.lstrip('-')}' applies only to "
                "agentharborfs-interpose (it removes the Windows § 5.8 "
                f"device map), not to '{variant.base}'",
            )
        if not IS_WINDOWS:
            return False, (
                f"'{name}' is Windows-only: the safety net it removes is the "
                "§ 5.8 per-process DOS device map, which has no POSIX "
                f"counterpart (current OS: {platform.system()})"
            )
    return _provider_platform_support(variant.base)


_TEST_FS_ROOT_DESCRIPTIONS: dict[str, tuple[str, str]] = {
    "zfs": (
        "ZFS benchmark dataset `AH_test_zfs/test_dataset`",
        "run `just create-test-filesystems`, then `just check-test-filesystems`",
    ),
    "btrfs": (
        "Btrfs benchmark subvolume `~/.cache/agent-harbor/btrfs_mount/test_subvol`",
        "run `just create-test-filesystems`, then `just check-test-filesystems`",
    ),
    "fuse": (
        "live AgentHarborFS mount exposing `.agentharborfs/control`",
        "run `just bench-ah-mount-fuse`, then `just check-test-filesystems`",
    ),
}


def _provider_required_fs_key(name: str) -> str | None:
    """Return the dedicated benchmark-root key required by a provider."""
    normalized = _decompose_provider(name).base
    normalized = _FS_PROVIDER_ALIASES.get(normalized, normalized)
    if normalized == "zfs":
        return "zfs"
    if normalized == "btrfs":
        return "btrfs"
    if normalized == "agentharborfs-fuse" and not IS_WINDOWS:
        return "fuse"
    return None


def _test_fs_root_availability(
    fs_key: str,
    test_fs_roots: dict[str, Path],
) -> tuple[bool, str]:
    """Validate that a detected benchmark root is usable by clone/run cells."""
    description, setup_hint = _TEST_FS_ROOT_DESCRIPTIONS[fs_key]
    root = test_fs_roots.get(fs_key)
    if root is None:
        return False, f"required {description} was not detected; {setup_hint}"
    try:
        if not root.is_dir():
            return False, f"required {description} is not a directory at {root}; {setup_hint}"
        if not os.access(root, os.W_OK):
            return False, f"required {description} is not writable at {root}; {setup_hint}"
        if fs_key == "btrfs":
            fs_type = subprocess.run(
                ["stat", "-f", "-c", "%T", str(root)],
                capture_output=True,
                text=True,
                timeout=5,
            )
            detected_type = fs_type.stdout.strip().lower()
            if fs_type.returncode != 0 or detected_type != "btrfs":
                detail = detected_type or fs_type.stderr.strip() or f"exit={fs_type.returncode}"
                return False, (
                    f"configured Btrfs root {root} is not mounted as Btrfs "
                    f"(detected {detail}); {setup_hint}"
                )
            is_subvolume, detail = _btrfs_root_is_subvolume(root)
            if not is_subvolume:
                return False, (
                    f"configured Btrfs root {root} is not a usable subvolume "
                    f"({detail}); {setup_hint}"
                )
        if fs_key == "fuse" and not (root / ".agentharborfs" / "control").exists():
            return False, (
                f"AgentHarborFS root {root} does not expose `.agentharborfs/control`; {setup_hint}"
            )
    except (OSError, subprocess.TimeoutExpired) as e:
        return False, f"could not inspect required {description} at {root}: {e}; {setup_hint}"
    return True, f"benchmark root={root}"


def _btrfs_root_is_subvolume(root: Path) -> tuple[bool, str]:
    """Validate a Btrfs subvolume without requiring privileged tree search.

    ``btrfs subvolume show`` is the preferred check, but recent kernels can
    reject its tree-search ioctl with ``EPERM`` for an otherwise writable
    subvolume. Btrfs reserves inode 256 for every subvolume root, so callers
    that have already verified the filesystem type can use that invariant as
    a conservative fallback:
    https://btrfs.readthedocs.io/en/latest/Subvolumes.html
    """
    subvolume = subprocess.run(
        ["btrfs", "subvolume", "show", str(root)],
        capture_output=True,
        text=True,
        timeout=5,
    )
    if subvolume.returncode == 0:
        return True, "validated by btrfs subvolume show"

    detail = subvolume.stderr.strip() or f"exit={subvolume.returncode}"
    try:
        inode = root.stat().st_ino
    except OSError as error:
        return False, f"{detail}; could not inspect root inode: {error}"
    if inode == 256:
        return True, f"validated by Btrfs root inode 256 after: {detail}"
    return False, f"{detail}; root inode is {inode}, expected 256"


def _snapshot_supervisor_availability() -> tuple[bool, str]:
    """Probe the snapshots supervisor required by POSIX daemon providers."""
    if IS_WINDOWS:
        return True, "Windows providers do not use the snapshots supervisor"
    daemonctl = find_binary("ah-fs-snapshots-daemonctl")
    if daemonctl is None:
        return False, (
            "`ah-fs-snapshots-daemonctl` is unavailable; build the snapshots "
            "daemon and run `just start-ah-fs-snapshots-daemon`"
        )
    try:
        result = subprocess.run(
            [str(daemonctl), "ping"],
            capture_output=True,
            text=True,
            timeout=5,
            cwd=str(REPO_ROOT),
        )
    except (OSError, subprocess.TimeoutExpired) as e:
        return False, (
            f"snapshots supervisor ping failed: {e}; run "
            "`just start-ah-fs-snapshots-daemon`"
        )
    output = (result.stdout + result.stderr).strip()
    if result.returncode != 0 or "pong" not in output.lower():
        detail = output.splitlines()[-1] if output else f"exit={result.returncode}"
        return False, (
            f"snapshots supervisor is not responding ({detail}); run "
            "`just start-ah-fs-snapshots-daemon`"
        )
    return True, f"snapshots supervisor responded via {daemonctl}"


def _provider_availability(
    name: str,
    test_fs_roots: dict[str, Path] | None = None,
    system_wide: bool = False,
) -> tuple[bool, str]:
    """Return actual runtime availability for a snapshot provider.

    The result is the single source of truth for matrix selection and
    ``--list-providers``. On the default isolated benchmark path, a provider
    that needs a dedicated test filesystem is available only when that root
    has actually been detected and is writable. ``--system-wide`` explicitly
    opts out of the test-root requirement.
    """
    supported, support_reason = _provider_platform_support(name)
    if not supported:
        return False, support_reason

    # Resolve variant suffixes for transport-specific runtime probes while
    # preserving them in the final reason.
    variant = _decompose_provider(name)
    base_name = variant.base
    backstore = variant.backstore

    if base_name in ("disable", "git"):
        runtime_reason = "always available"
    elif base_name == "zfs":
        if not _zfs_available():
            if IS_MACOS:
                return False, (
                    "OpenZFS userland is missing; install it with "
                    "`brew install --cask openzfs`, then run "
                    "`just create-test-filesystems`"
                )
            return False, (
                "`zfs` is not on PATH; install the ZFS userland, then run "
                "`just create-test-filesystems`"
            )
        runtime_reason = "`zfs` userland is on PATH"
    elif base_name == "btrfs":
        if shutil.which("btrfs") is None:
            return False, (
                "`btrfs` is not on PATH; install btrfs-progs, then run "
                "`just create-test-filesystems`"
            )
        runtime_reason = "`btrfs` userland is on PATH"
    elif base_name in ("agentharborfs-fuse", "agentharborfs-winfsp"):
        ok, runtime_reason = _agentharborfs_fuse_available()
        if not ok:
            return False, runtime_reason
    elif base_name == "agentharborfs-fskit":
        ok, runtime_reason = _agentharborfs_fskit_available()
        if not ok:
            return False, runtime_reason
    elif base_name == "agentharborfs-interpose":
        ok, runtime_reason = _agentharborfs_interpose_available()
        if not ok:
            return False, runtime_reason
    elif base_name == "agentharborfs":
        return False, (
            "the benchmark requires an explicit AgentHarborFS transport so it can "
            "place the source repo on the correct filesystem; choose "
            "`agentharborfs-fuse`, `agentharborfs-fskit`, or `agentharborfs-interpose`"
        )
    else:
        return False, f"unknown provider '{name}'"

    fs_key = _provider_required_fs_key(name)
    if fs_key == "fuse" and system_wide:
        return False, (
            "`--system-wide` cannot run POSIX agentharborfs-fuse cells because the "
            "source repo must live below a root exposing `.agentharborfs/control`; "
            "omit `--system-wide` and run `just bench-ah-mount-fuse`"
        )
    if fs_key is not None and not system_wide:
        roots = test_fs_roots if test_fs_roots is not None else _detect_test_fs_roots()
        root_ok, root_reason = _test_fs_root_availability(fs_key, roots)
        if not root_ok:
            return False, root_reason
        runtime_reason = f"{runtime_reason}; {root_reason}"
    elif fs_key is not None:
        runtime_reason = f"{runtime_reason}; using system-wide filesystem"

    if base_name in ("zfs", "btrfs", "agentharborfs-fuse", "agentharborfs-interpose"):
        supervisor_ok, supervisor_reason = _snapshot_supervisor_availability()
        if not supervisor_ok:
            return False, supervisor_reason
        runtime_reason = f"{runtime_reason}; {supervisor_reason}"

    if backstore is not None:
        runtime_reason = f"{runtime_reason}; backstore={backstore}"
    if variant.safety_net_off:
        runtime_reason = (
            f"{runtime_reason}; § 5.8 safety net OFF (measurement posture — "
            "no device map, no WinFsp mount, reduced defence-in-depth)"
        )
    return True, runtime_reason


def _is_config_available(
    config: BenchConfig,
    test_fs_roots: dict[str, Path] | None = None,
    system_wide: bool = False,
) -> bool:
    """Check whether a config has all runtime prerequisites."""
    if config.fs_snapshots is None:
        return True
    return _provider_availability(
        config.fs_snapshots,
        test_fs_roots=test_fs_roots,
        system_wide=system_wide,
    )[0]


def _filter_configs(
    configs: list[BenchConfig],
    selected_names: str | None,
) -> list[BenchConfig]:
    """Apply the CLI's comma-separated config filter to any matrix.

    Standard and custom-script benchmarks build their matrices separately,
    but ``--configs`` has the same documented meaning for both. Keeping the
    selection here prevents custom workloads from silently running every
    expensive cell when a contributor requests a focused reproduction.
    """
    if selected_names is None:
        return configs
    selected = {name.strip() for name in selected_names.split(",")}
    return [config for config in configs if config.name in selected]


def _requested_unavailable_standard_configs(
    selected_names: str | None,
    test_fs_roots: dict[str, Path],
    system_wide: bool,
) -> list[tuple[str, str]]:
    """Return explicit standard config selections that cannot execute.

    The default standard matrix means "all available" and may omit optional
    providers. Once a caller names a config via ``--configs``, silently
    filtering it would turn an empty or partial run into a false pass, so both
    unknown names and missing runtime prerequisites are hard preflight errors.
    """
    if selected_names is None:
        return []

    configs_by_name = {config.name: config for config in CONFIGS}
    failures: list[tuple[str, str]] = []
    for name in (part.strip() for part in selected_names.split(",")):
        if not name:
            continue
        config = configs_by_name.get(name)
        if config is None:
            choices = ", ".join(configs_by_name)
            failures.append((name, f"unknown config; expected one of: {choices}"))
            continue
        if config.fs_snapshots is None:
            continue
        available, reason = _provider_availability(
            config.fs_snapshots,
            test_fs_roots=test_fs_roots,
            system_wide=system_wide,
        )
        if not available:
            failures.append((name, reason))
    return failures


def _print_provider_availability(
    test_fs_roots: dict[str, Path] | None = None,
    system_wide: bool = False,
) -> None:
    """Pretty-print the per-provider availability matrix for this host.

    Wired up via `--list-providers`. The output is exactly the provider axis
    requested by ``just bench-nim``. Platform-inapplicable entries are normal
    cross-platform skips, while a missing runtime prerequisite on a supported
    provider is identified as a blocking preflight failure.
    """
    roots = (
        test_fs_roots
        if test_fs_roots is not None
        else (_detect_test_fs_roots() if not system_wide else {})
    )
    print(f"Host: {platform.system()} ({platform.release()}, {platform.machine()})")
    if system_wide:
        print("Filesystem mode: system-wide (dedicated test roots not required)")
    else:
        detected = ", ".join(f"{key}={path}" for key, path in roots.items()) or "none"
        print(f"Detected benchmark roots: {detected}")
    print(f"Provider availability for `just bench-nim`:")
    print()
    available: list[str] = []
    platform_skips: list[str] = []
    blocking: list[str] = []
    for name in _bench_nim_fs_providers():
        gate_reason = _cell_name_gate_reason(name)
        if gate_reason is not None:
            marker = "✗"
            line = f"  {marker} {name:<22} gated on {platform.system()}: {gate_reason}"
            platform_skips.append(name)
            print(line)
            continue
        supported, support_reason = _provider_platform_support(name)
        if not supported:
            print(f"  ✗ {name:<22} {support_reason}")
            platform_skips.append(name)
            continue
        ok, reason = _provider_availability(
            name, test_fs_roots=roots, system_wide=system_wide,
        )
        marker = "✓" if ok else "✗"
        line = f"  {marker} {name:<22} {reason}"
        if ok:
            available.append(name)
        else:
            blocking.append(name)
        print(line)
    print()
    # In-place and vanilla worktrees are intrinsically runnable, but an
    # explicit recipe with any blocking provider exits before executing the
    # matrix. Call these cells "currently runnable" rather than promising that
    # a partially available recipe will silently execute them.
    extra_configs = ["in-place", "vanilla-worktree"]
    sandboxed = [_script_cell_name(provider) for provider in available]
    print(f"Currently runnable cells: {extra_configs + sandboxed}")
    if platform_skips:
        print(
            f"Platform-inapplicable cells that will be skipped: "
            f"{[_script_cell_name(provider) for provider in platform_skips]}"
        )
    if blocking:
        print(
            f"Unavailable requested cells that block `just bench-nim`: "
            f"{[_script_cell_name(provider) for provider in blocking]}"
        )


def _fs_key_for_config(config: BenchConfig) -> str | None:
    """Return the test-filesystem key a config needs, or None for any FS.

    Cross-OS subtlety: ``agentharborfs-fuse`` on Linux/macOS uses
    a "source repo lives inside the FUSE/FSKit mount" launch pattern, so
    those configs need ``test_fs_roots["fuse"]`` to point at the mount.
    On Windows the same provider name uses ``subst`` / ``DefineDosDevice``
    instead — the source repo stays at its normal drive letter and the
    launcher swaps the drive at process-start time
    (see ``specs/AgentHarborFS/AgentHarborFS.md`` § "Conceptual Model" and the
    Windows branch of ``prepare_writable_workspace`` in
    ``crates/ah-fs-snapshots/src/agentharborfs.rs``). The Windows provider also
    lazy-spawns ``agentharborfs-winfsp-host.exe`` via ``ensure_process_winfsp_host``
    when no mount is detected, so a pre-existing mount is NOT a
    prerequisite. Returning ``"fuse"`` on Windows would incorrectly gate
    these cells out of the matrix; return None instead so the cell runs
    and the provider's lazy-spawn path takes care of bringing WinFsp up.
    """
    # Check static map first (for the predefined CONFIGS).
    static = _CONFIG_FS_ROOTS.get(config.name)
    if static is not None:
        return static
    # Dynamic configs from --run-script matrix — derive from fs_snapshots.
    if config.fs_snapshots == "zfs":
        return "zfs"
    if config.fs_snapshots == "btrfs":
        return "btrfs"
    if config.fs_snapshots == "agentharborfs-fuse":
        if IS_WINDOWS:
            # Windows uses subst, not "repo lives inside the mount"; the
            # provider auto-spawns the WinFsp host on demand. No
            # pre-existing test-FS root required.
            return None
        # POSIX FUSE/FSKit mode requires the source repo to reside inside
        # the AgentHarborFS mount so the provider can walk up to find
        # `.agentharborfs/control` (see FuseWorkspace::discover in
        # crates/ah-fs-snapshots).
        return "fuse"
    # agentharborfs-interpose hooks syscalls in the child process and forwards
    # them to the daemon — the source repo can live on any filesystem on
    # every supported OS.
    return None


def _get_repo_dir_for_config(
    config: BenchConfig,
    project: ProjectDef,
    default_cache: Path,
    test_fs_roots: dict[str, Path],
    system_wide: bool,
) -> Path | None:
    """Determine where to clone the project for this config.

    Returns None if the config requires a test filesystem that isn't available.
    """
    if system_wide:
        return default_cache / project.name

    fs_key = _fs_key_for_config(config)
    if fs_key is None:
        return default_cache / project.name

    root = test_fs_roots.get(fs_key)
    if root is None:
        return None  # Test filesystem not available

    return root / "bench-repos" / project.name


# Projects whose working set is too big to fit in the daemon's default
# InMemory backstore.  For these the bench remounts the FUSE on HostFs at
# the start of the project loop, spilling content blobs to disk.
_HOSTFS_BACKSTORE_PROJECTS = {"agent-harbor-full"}


def _ensure_fuse_backstore_for_project(
    project: ProjectDef, ah_binary: Path, override: str = "auto",
) -> None:
    """For workloads too big to fit in the daemon's default InMemory backstore,
    remount the FUSE mount with a HostFs backstore (spills writes to disk).
    The daemon already exposes ``daemonctl fuse unmount`` / ``fuse mount``
    over its Unix socket; both are unprivileged for a user that owns the
    daemon socket, so no sudo is needed here.

    ``override``:
      - ``"auto"`` (default): switch to HostFs only for projects in the
        allow-list (currently ``agent-harbor-full``).  Original behaviour.
      - ``"hostfs"``: force HostFs for *every* project this run.
      - ``"in-memory"``: force InMemory for every project this run
        (remounts only if the daemon is currently on HostFs).
    """
    if override == "auto":
        if project.name not in _HOSTFS_BACKSTORE_PROJECTS:
            return
        desired = "hostfs"
    elif override == "hostfs":
        desired = "hostfs"
    elif override == "in-memory":
        desired = "in-memory"
    else:
        return
    daemonctl = ah_binary.parent / "ah-fs-snapshots-daemonctl"
    if not daemonctl.exists():
        return
    # Inspect current status.
    try:
        r = subprocess.run(
            [str(daemonctl), "fuse", "status"],
            capture_output=True, text=True, timeout=5,
        )
    except (subprocess.TimeoutExpired, FileNotFoundError):
        return
    if r.returncode != 0:
        return
    current_hostfs = "HostFs" in r.stdout
    if desired == "hostfs" and current_hostfs:
        return  # Already on HostFs.
    if desired == "in-memory" and not current_hostfs:
        return  # Already on InMemory (or some other non-HostFs mode).

    # Need to remount. Discover the existing mount point so we can re-use it.
    mp = None
    for line in r.stdout.splitlines():
        line = line.strip()
        if line.startswith("mount_point:"):
            mp = line.split(":", 1)[1].strip()
            break
    if not mp:
        try:
            r2 = subprocess.run(
                [str(daemonctl), "print-mount-point"],
                capture_output=True, text=True, timeout=5,
            )
            if r2.returncode == 0:
                mp = r2.stdout.strip()
        except (subprocess.TimeoutExpired, FileNotFoundError):
            return
    if not mp:
        return

    mount_cmd = [str(daemonctl), "fuse", "mount", "--mount-point", mp, "--allow-other"]
    if desired == "hostfs":
        # HostFs root under the bench tmp tree so it's cleanable.
        hostfs_root = REPO_ROOT / "tmp" / "agentharborfs-hostfs"
        hostfs_root.mkdir(parents=True, exist_ok=True)
        mount_cmd += ["--backstore", "hostfs", "--hostfs-root", str(hostfs_root)]
        print(f"  Remounting daemon FUSE with HostFs backstore at {hostfs_root} ...")
    else:  # in-memory
        mount_cmd += ["--backstore", "in-memory"]
        print("  Remounting daemon FUSE with InMemory backstore ...")
    subprocess.run(
        [str(daemonctl), "fuse", "unmount"],
        capture_output=True, text=True, timeout=10,
    )
    r3 = subprocess.run(
        mount_cmd, capture_output=True, text=True, timeout=30,
    )
    if r3.returncode != 0:
        print(
            f"    WARNING: {desired} remount failed (rc={r3.returncode}); "
            f"continuing with the existing backstore: {r3.stderr[-300:]}",
            file=sys.stderr,
        )


def _check_daemon_health(config: BenchConfig, ah_binary: Path) -> None:
    """Best-effort liveness probe for the ah-fs-snapshots-daemon.

    The daemon is a long-lived privileged process; if it crashes mid-bench,
    subsequent runs of snapshot-backed configs will silently produce wrong
    numbers (or hang) — so emit a loud warning the moment we notice. Only
    runs for configs that actually depend on the daemon.
    """
    if config.fs_snapshots not in ("zfs", "btrfs", "agentharborfs-fuse", "agentharborfs-interpose"):
        return
    daemonctl = ah_binary.parent / "ah-fs-snapshots-daemonctl"
    if not daemonctl.exists():
        return
    try:
        r = subprocess.run(
            [str(daemonctl), "ping"],
            capture_output=True, text=True, timeout=5,
        )
        if r.returncode != 0 or "pong" not in (r.stdout + r.stderr):
            print(
                f"\n    WARNING: ah-fs-snapshots-daemon ping failed after a "
                f"{config.name} run (rc={r.returncode}). Inspect logs under "
                f"$XDG_RUNTIME_DIR/agentharborfsd/*/logs/.", file=sys.stderr,
            )
    except (subprocess.TimeoutExpired, FileNotFoundError):
        print(
            f"\n    WARNING: ah-fs-snapshots-daemon ping timed out after a "
            f"{config.name} run; the daemon may be hung.", file=sys.stderr,
        )


_DAEMON_SOCKET_CACHE: str | None = None


def _find_daemon_socket(ah_binary: Path) -> str | None:
    """Discover the ah-fs-snapshots-daemon socket path."""
    global _DAEMON_SOCKET_CACHE
    if _DAEMON_SOCKET_CACHE is not None:
        return _DAEMON_SOCKET_CACHE

    # Try daemonctl first.
    daemonctl = ah_binary.parent / "ah-fs-snapshots-daemonctl"
    if not daemonctl.exists():
        daemonctl_which = shutil.which("ah-fs-snapshots-daemonctl")
        if daemonctl_which:
            daemonctl = Path(daemonctl_which)

    if daemonctl.exists():
        try:
            result = subprocess.run(
                [str(daemonctl), "print-socket-path"],
                capture_output=True, text=True, timeout=5, cwd=str(REPO_ROOT),
            )
            if result.returncode == 0:
                path = result.stdout.strip()
                if path and Path(path).exists():
                    _DAEMON_SOCKET_CACHE = path
                    return path
        except (subprocess.TimeoutExpired, Exception):
            pass

    # Fallback: search common paths. Linux/macOS only.
    #
    # This function locates the *`ah-fs-snapshots-daemon`* Unix socket, which
    # genuinely does not exist on Windows: the WinFSP adapter — the Windows
    # transport that ships — is driven by ioctl on the mount, with no
    # snapshots daemon in the loop.
    #
    # Do NOT read this as "Windows has no daemon at all". A
    # `--fs-snapshots agentharborfs-interpose` session spawns a per-session
    # `agentharborfs-daemon` on a *named pipe*, which is a different process,
    # a different protocol and not discoverable through this path. That
    # over-generalization used to be quoted here as spec authority; see
    # specs/Sandboxing/Local-Sandboxing-on-Windows.md section 1.1 and
    # specs/FS-Snapshots/FS-Snapshots-Overview.md, both corrected
    # 2026-09-16. If a future caller needs the interpose daemon, it must look
    # for the pipe, not for this socket.
    if not IS_WINDOWS:
        import glob
        runtime = os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
        for pattern in [f"{runtime}/agentharborfsd/*/ah-fs-snapshots-daemon", f"{runtime}/agentharborfsd/ah-fs-snapshots-daemon"]:
            for p in glob.glob(pattern):
                if Path(p).exists():
                    _DAEMON_SOCKET_CACHE = p
                    return p

    return None


def _parse_du_marker(stdout: str) -> int | None:
    """Parse AH_BENCH_DU=<bytes> from sandbox stdout."""
    import re
    m = re.search(r"AH_BENCH_DU=(\d+)", stdout)
    if m:
        return int(m.group(1))
    return None


@dataclass
class WarmupVariant:
    """A warmup configuration for the test matrix."""
    name: str               # Display name (e.g. "none", "deps", "full", "my-setup.sh")
    level: str              # Project warmup level: "source-only", "deps", "full"
    script: Path | None     # Optional custom warmup script to run after project warmup


# Every fs-snapshot provider the bench knows how to drive. `_is_config_available`
# filters this list per platform at run time, so a single entry like `zfs` covers
# Linux unconditionally + macOS-when-OpenZFS-is-installed. `agentharborfs` is the
# auto-select variant; the explicit `agentharborfs-fuse`/`agentharborfs-fskit`/
# `agentharborfs-interpose` entries pin a specific transport so a cross-platform
# matrix run records each transport's overhead separately.
#
# `agentharborfs-winfsp` is the Windows spelling of the kernel-mount transport
# that `agentharborfs-fuse` names on POSIX (libfuse on Linux, macFUSE on macOS,
# WinFSP on Windows).  See `ah sandbox --help` and
# `crates/ah-cli/src/sandbox.rs::FsProviderArg` for the matching decoder.
# Both names produce the same cell so a cross-platform matrix
# invocation can pass either.
#
# IMPORTANT for reading results: these entries are peers on the *axis*, not
# peers as products.  On Windows, `agentharborfs-winfsp` is the transport that
# ships to end users and is the one whose cost matters commercially;
# `agentharborfs-interpose` is a measurement instrument (it prices FsCore with
# no transport in the data path) and is explicitly not recommended for
# production.  A report that presents them as two equivalent options invites
# the wrong conclusion.  See
# specs/Sandboxing/Local-Sandboxing-on-Windows.md section 1.1.
#
# Note also that `_FS_PROVIDER_ALIASES` below normalizes the WinFsp spelling to
# the FUSE one for `BenchConfig.name`, so the *identity* a cell carries through
# `analyze.py` is the FUSE one while its label says WinFSP.  That is the
# mechanism by which a cell has previously been reported under the wrong
# transport (see the regression tests in `test_ah_bench.py`).
_ALL_FS_PROVIDERS = [
    "disable",
    "git",
    "zfs",
    "btrfs",
    "agentharborfs-fuse",
    "agentharborfs-winfsp",
    "agentharborfs-fuse-in-memory",
    "agentharborfs-winfsp-in-memory",
    "agentharborfs-fskit",
    "agentharborfs-interpose",
    "agentharborfs-interpose-no-safety-net",
]

# Map the Windows alias to the canonical name so the BenchConfig name
# the rest of the harness sees stays platform-stable.  Reports / JSON /
# HTML still surface the alias in the cell label via
# `_build_script_matrix`'s `name = f"sandbox-{provider}"` so users see
# "WinFSP" on Windows runs.
_FS_PROVIDER_ALIASES: dict[str, str] = {
    "agentharborfs-winfsp": "agentharborfs-fuse",
    "agentharborfs-winfsp-in-memory": "agentharborfs-fuse-in-memory",
}


def _bench_nim_fs_providers() -> list[str]:
    """Return the exact provider axis used by the ``just bench-nim`` recipe.

    The kernel-overlay transport has a platform-native public name: FUSE on
    POSIX hosts and WinFsp on Windows. Keeping this choice here lets both the
    recipe and ``--list-providers`` use one source of truth instead of claiming
    that a differently labelled cell will run.
    """
    providers = ["disable", "zfs", "btrfs"]
    if IS_WINDOWS:
        providers.extend(("agentharborfs-winfsp", "agentharborfs-winfsp-in-memory"))
    else:
        providers.extend(("agentharborfs-fuse", "agentharborfs-fuse-in-memory"))
    providers.extend(("agentharborfs-fskit", "agentharborfs-interpose"))
    if IS_WINDOWS:
        # The cell that decomposes the Windows overhead. With the § 5.8 device
        # map installed (the default, and the previous last entry above),
        # everything the shim does not hook transits the WinFsp host — so
        # `sandbox-agentharborfs-interpose` prices FsCore *plus* the transport
        # and the two cannot be separated from it. Removing the map leaves FD
        # forwarding alone in the path, and the difference between the two
        # interpose cells in the same run is the transport's contribution.
        # `_provider_platform_support` gates it to Windows, so it is absent
        # from the POSIX axis rather than skipped there.
        providers.append("agentharborfs-interpose-no-safety-net")
    return providers


# Per-platform cell-label gates. A cell whose *user-facing name*
# advertises a POSIX kernel API (FUSE) has no business running on
# Windows even when the underlying provider probe (WinFsp) would
# report the transport available — the label promises semantics the
# transport does not deliver, and cross-platform matrices should
# advertise the transport by its native label (`agentharborfs-winfsp`)
# there instead. Cells matched here are dropped from
# `_build_script_matrix` with a printed skip-reason, mirroring the
# `ci-skip-tracker` "prerequisite genuinely unavailable" pattern
# from `docs/contributors/how-to-run-all-test-suites-to-fix-issues.md`.
#
# The keys are original provider names as accepted on the `--fs`
# command line (before alias resolution); values are the
# platforms on which the resulting `sandbox-<provider>` cell is
# gated out, with the reason surfaced to the operator.
_CELL_NAME_PLATFORM_GATES: dict[str, dict[str, str]] = {
    "agentharborfs-fuse": {
        "Windows": (
            "FUSE is a Linux/macOS kernel concept — Windows has no libfuse. "
            "Use `--fs agentharborfs-winfsp` on Windows to run the WinFsp-backed "
            "kernel-overlay transport under its native label."
        ),
    },
    "agentharborfs-fuse-in-memory": {
        "Windows": (
            "FUSE is a Linux/macOS kernel concept — Windows has no libfuse. "
            "Use `--fs agentharborfs-winfsp-in-memory` on Windows to run the "
            "WinFsp-backed kernel-overlay transport under its native label."
        ),
    },
}


def _cell_name_gate_reason(provider: str) -> str | None:
    """Return the skip reason if this provider's cell label is gated on this OS.

    See `_CELL_NAME_PLATFORM_GATES` for the source-of-truth table.
    """
    gates = _CELL_NAME_PLATFORM_GATES.get(provider)
    if not gates:
        return None
    return gates.get(platform.system())


def _script_fs_providers(fs_arg: str | None) -> list[str]:
    """Parse the custom-script provider axis without losing request order."""
    if fs_arg is None or fs_arg == "all":
        return list(_ALL_FS_PROVIDERS)
    if fs_arg == "bench-nim":
        return _bench_nim_fs_providers()
    return [provider.strip() for provider in fs_arg.split(",") if provider.strip()]


def _script_cell_name(provider: str) -> str:
    """Return the user-facing matrix cell for a provider argument."""
    return "sandbox-only" if provider == "disable" else f"sandbox-{provider}"


def _requested_unavailable_script_cells(
    *,
    sandbox: str,
    fs_arg: str | None,
    selected_names: str | None,
    test_fs_roots: dict[str, Path],
    system_wide: bool,
) -> list[tuple[str, str]]:
    """Return explicitly requested cells missing runtime prerequisites.

    ``--fs all`` means "all available" and cross-platform recipes include
    provider names that are statically inapplicable on some hosts. Those cells
    remain informative skips. In contrast, a platform-supported provider named
    by an explicit ``--fs`` list (or selected explicitly via ``--configs``)
    must have its runtime prerequisites; otherwise a non-zero preflight failure
    prevents an incomplete matrix from being reported as passing.
    """
    selected: set[str] | None = None
    if selected_names is not None:
        selected = {name.strip() for name in selected_names.split(",") if name.strip()}
    explicit_fs = fs_arg is not None and fs_arg != "all"
    failures: list[tuple[str, str]] = []

    providers = (
        _script_fs_providers(fs_arg) if sandbox in ("yes", "both") else []
    )
    matrix_names: set[str] = set()
    if sandbox in ("no", "both"):
        matrix_names.update(("in-place", "vanilla-worktree"))
    if sandbox in ("yes", "both"):
        matrix_names.update(_script_cell_name(provider) for provider in providers)
    if selected is not None:
        for name in sorted(selected - matrix_names):
            available_names = ", ".join(sorted(matrix_names)) or "none"
            failures.append(
                (
                    name,
                    "config is not part of the requested --sandbox/--fs matrix; "
                    f"available selections: {available_names}",
                )
            )

    for provider in providers:
        cell_name = _script_cell_name(provider)
        explicitly_requested = (
            cell_name in selected if selected is not None else explicit_fs
        )
        if not explicitly_requested:
            continue

        gate_reason = _cell_name_gate_reason(provider)
        if gate_reason is not None:
            # The label itself is inapplicable on this OS (for example a FUSE
            # cell on Windows). Cross-platform recipes intentionally contain
            # these and receive the normal surfaced skip from matrix building.
            if selected is not None and cell_name in selected:
                failures.append((cell_name, gate_reason))
            continue

        supported, support_reason = _provider_platform_support(provider)
        if not supported:
            if (
                support_reason.startswith("unknown provider")
                or (selected is not None and cell_name in selected)
            ):
                failures.append((cell_name, support_reason))
            continue

        available, reason = _provider_availability(
            provider,
            test_fs_roots=test_fs_roots,
            system_wide=system_wide,
        )
        if not available:
            failures.append((cell_name, reason))

    return failures


def _build_script_matrix(
    sandbox: str = "both",
    fs_arg: str | None = None,
    test_fs_roots: dict[str, Path] | None = None,
    system_wide: bool = False,
) -> list[BenchConfig]:
    """Build a list of BenchConfigs from --sandbox and --fs flags.

    The matrix is the cross product of sandbox modes × fs-snapshot providers.

    sandbox:
        "yes"  — only sandboxed configs
        "no"   — only non-sandboxed configs (in-place, vanilla worktree)
        "both" — both sandboxed and non-sandboxed

    fs_arg:
        Comma-separated providers (e.g. "disable,git,zfs"), or "all".
        None defaults to all available.
    """
    configs: list[BenchConfig] = []

    fs_providers = _script_fs_providers(fs_arg)

    # Non-sandboxed configs.
    if sandbox in ("no", "both"):
        configs.append(BenchConfig(
            name="in-place", description="Direct execution (no isolation)",
            fs_snapshots=None, sandbox=False, in_place=True,
        ))
        configs.append(BenchConfig(
            name="vanilla-worktree", description="Git worktree (no Agent Harbor)",
            fs_snapshots=None, sandbox=False,
        ))

    # Sandboxed configs — one per fs provider.
    #
    # Supports a backstore-mode suffix on AgentHarborFS providers that can
    # select a backstore in-process. `agentharborfs-fuse-in-memory` maps to
    # `agentharborfs-fuse` and requests the in-memory backstore via the
    # `AH_AGENTHARBORFS_BACKSTORE` env var. Interpose is excluded because
    # the supervised interpose manager launches HostFs unconditionally.
    if sandbox in ("yes", "both"):
        for provider in fs_providers:
            gate_reason = _cell_name_gate_reason(provider)
            if gate_reason is not None:
                # Cell-label platform gate — surface the skip reason so
                # `just bench-*` runs don't leave the user wondering why
                # a POSIX-named cell disappeared on Windows (or vice versa).
                print(f"  Skipping sandbox-{provider}: {gate_reason}")
                continue
            available, reason = _provider_availability(
                provider,
                test_fs_roots=test_fs_roots,
                system_wide=system_wide,
            )
            if not available:
                print(f"  Skipping {_script_cell_name(provider)}: {reason}")
                continue
            variant = _decompose_provider(provider)
            backstore_override = variant.backstore
            # Resolve Windows-friendly alias (agentharborfs-winfsp →
            # agentharborfs-fuse) so the ah CLI / daemon receives the
            # canonical name they understand.  We keep `name` (the
            # cell label) at the alias so report output reads
            # "sandbox-agentharborfs-winfsp" on Windows.
            real_provider = _FS_PROVIDER_ALIASES.get(variant.base, variant.base)
            name = _script_cell_name(provider)
            desc = f"AH sandbox, fs-snapshots={real_provider}"
            if backstore_override:
                desc += f", backstore={backstore_override}"
            safety_net: bool | None = None
            caveat: str | None = None
            if variant.safety_net_off:
                safety_net = False
                desc += ", § 5.8 safety net OFF"
                # Stated in the cell's own metadata, not only in this comment,
                # because the number is only interpretable with the caveat
                # attached. `report_caveat` reaches the detailed JSON and the
                # HTML row; a reader who sees the ratio sees this next to it.
                caveat = (
                    "MEASUREMENT CONFIGURATION, NOT A SHIPPABLE POSTURE. "
                    "AGENTHARBORFS_INTERPOSE_SAFETY_NET=0 removes the § 5.8 "
                    "per-process device map and the WinFsp mount it targets, so "
                    "this cell prices FsCore + FD forwarding with no transport in "
                    "the path. The cost of that: with no safety net, a syscall "
                    "that escapes the shim's hook coverage reaches the HOST "
                    "workspace instead of the session overlay. Compare against "
                    "sandbox-agentharborfs-interpose (same run) to attribute the "
                    "transport's share; do not read it as a shipping option."
                )
            configs.append(BenchConfig(
                name=name,
                description=desc,
                fs_snapshots=real_provider,
                sandbox=True,
                agentharborfs_backstore=backstore_override,
                windows_interpose_safety_net=safety_net,
                report_caveat=caveat,
            ))

    return configs


_WARMUP_LEVEL_MAP = {"none": "source-only", "deps": "deps", "full": "full"}


def _build_warmup_matrix(args: argparse.Namespace) -> list[WarmupVariant]:
    """Build the warmup variant list from --warmup-level and --warmup-script.

    Rules:
    - --warmup-level accepts comma-separated values (none, deps, full).
      Each produces a variant.
    - --warmup-script can be repeated. Each adds a variant that runs the
      script after a "full" project warmup.
    - When only --warmup-script is specified (no --warmup-level), the
      "none" level is NOT included. To include it, pass
      --warmup-level none explicitly.
    - When neither is specified, a single "none" variant is used
      (run-script default: pristine repo).
    """
    has_explicit_levels = "--warmup-level" in sys.argv
    warmup_scripts = [Path(s).resolve() for s in (args.warmup_script or [])]

    # Parse levels.
    if has_explicit_levels:
        level_names = [l.strip() for l in args.warmup_level.split(",")]
    elif warmup_scripts:
        # Scripts specified without levels: don't include "none".
        level_names = []
    else:
        # Default for run-script: pristine repo.
        level_names = ["none"]

    variants: list[WarmupVariant] = []

    for name in level_names:
        level = _WARMUP_LEVEL_MAP.get(name, "source-only")
        variants.append(WarmupVariant(name=name, level=level, script=None))

    for script in warmup_scripts:
        if not script.exists():
            print(f"Error: warmup script not found: {script}", file=sys.stderr)
            sys.exit(1)
        variants.append(WarmupVariant(
            name=script.stem,
            level="full",
            script=script,
        ))

    if not variants:
        variants.append(WarmupVariant(name="none", level="source-only", script=None))

    return variants


def _find_main_checkout_cache() -> Path:
    """Find the repo cache in the main git checkout.

    In a worktree, resolves to the main checkout's resources/bench-repos/.
    This ensures all worktrees share the same downloaded repos.
    """
    try:
        # git rev-parse --git-common-dir gives the shared .git dir
        # (same for main checkout and worktrees).
        result = subprocess.run(
            ["git", "-C", str(REPO_ROOT), "rev-parse", "--git-common-dir"],
            capture_output=True, text=True, timeout=5,
        )
        if result.returncode == 0:
            common_git = Path(result.stdout.strip())
            if not common_git.is_absolute():
                common_git = (REPO_ROOT / common_git).resolve()
            main_root = common_git.parent
            return main_root / "resources" / "bench-repos"
    except (subprocess.TimeoutExpired, Exception):
        pass
    return REPO_ROOT / "resources" / "bench-repos"


def _format_bytes(b: int) -> str:
    for unit, div in [("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10)]:
        if b >= div:
            return f"{b / div:.1f} {unit}"
    return f"{b} B"


def _summarize_snap_usage(
    phase_snap: dict[str, dict[str, object]],
) -> tuple[str, bool]:
    """Sum per-phase `used` bytes for the live + summary table column.

    Returns
    -------
    (display_str, captures_content_seen)
        ``display_str`` is `_format_bytes(total)` when at least one
        phase reported a numeric `used`; `--` otherwise. The boolean
        signals whether ANY phase had `captures_content=True` (i.e.
        the provider can in principle report — useful to distinguish
        "no data because metadata-only" from "no data because
        provider doesn't introspect").
    """
    if not phase_snap:
        return ("--", False)
    total = 0
    have_any = False
    captures = False
    for entry in phase_snap.values():
        if not isinstance(entry, dict):
            continue
        if bool(entry.get("captures_content")):
            captures = True
        used = entry.get("used")
        if isinstance(used, int):
            total += used
            have_any = True
    if not have_any:
        return ("--", captures)
    return (_format_bytes(total), captures)


def _format_phase_snap_inline(
    phases: dict[str, float],
    phase_snap: dict[str, dict[str, object]],
) -> str:
    """Render `[csources-clone=123/snap=1.0KB, …]` for the live row.

    The phase-time entries always render (preserving the existing
    `[phase=ms, …]` layout). When a phase has a recorded snapshot
    `used` byte count, append `/snap=<fmt>` so the byte cost is
    visible alongside the time without expanding to a second line.
    Phases without snap data render unchanged.
    """
    if not phases:
        return ""
    parts: list[str] = []
    for k, v in phases.items():
        snap_entry = phase_snap.get(k) if phase_snap else None
        snap_str = ""
        if isinstance(snap_entry, dict):
            used = snap_entry.get("used")
            if isinstance(used, int):
                snap_str = f"/snap={_format_bytes(used)}"
        parts.append(f"{k}={v:.0f}{snap_str}")
    return " [" + ", ".join(parts) + "]"


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

def main() -> None:
    parser = argparse.ArgumentParser(description="Agent Harbor E2E Performance Benchmark")
    parser.add_argument("--output", default="bench-results.json")
    parser.add_argument("--detailed-output", default="bench-results-detailed.json")
    parser.add_argument("--html", default=None)
    parser.add_argument("--projects", default=None, help="Comma-separated project names")
    parser.add_argument("--configs", default=None, help="Comma-separated config names")
    parser.add_argument("--runs", type=int, default=3, help="Measured runs per config")
    parser.add_argument("--warmup", type=int, default=1, help="Warmup runs per config")
    parser.add_argument("--keep-clones", action="store_true")
    parser.add_argument("--ah-binary", default=None)
    parser.add_argument("--proxy-binary", default=None)
    parser.add_argument("--repo-cache", default=None)
    parser.add_argument(
        "--system-wide", action="store_true",
        help="Use system-wide daemon and real filesystem (not test filesystems)",
    )
    parser.add_argument(
        "--mode", default="sandbox", choices=["sandbox", "agent", "all"],
        help="Benchmark mode: sandbox (fast), agent (full pipeline), all (both)",
    )
    parser.add_argument(
        "--warmup-level", default="full",
        help="Pre-warming level(s), comma-separated: none, deps, full. "
             "Multiple values create a warmup matrix. Default: full for "
             "standard benchmarks, none for --run-script.",
    )
    parser.add_argument(
        "--agent", default="claude-code",
        help="Agent to benchmark in agent mode (claude-code, codex, opencode)",
    )
    parser.add_argument(
        "--tier", default=None, choices=["ci", "report", "full"],
        help="Run projects up to this tier: ci (fast ~2min), report (medium ~10min), full (all ~60+min)",
    )
    parser.add_argument(
        "--run-script", default=None, metavar="SCRIPT",
        help="Run a custom script across a test matrix. The script receives "
             "the project repo as cwd. Use --sandbox and --fs-snapshots to "
             "define the matrix. Reports timing and disk usage per config.",
    )
    parser.add_argument(
        "--sandbox", default=None, choices=["yes", "no", "both"],
        help="Sandbox mode for --run-script: yes (always sandbox), "
             "no (never sandbox), both (test with and without). "
             "Default: both.",
    )
    parser.add_argument(
        "--fs", default=None,
        help="Comma-separated snapshot providers for --run-script "
             "(e.g. 'disable,git,zfs,agentharborfs-fuse'). "
             "Use 'all' for all available, or 'bench-nim' for the exact "
             "platform-native provider axis used by `just bench-nim`. "
             "Default: all.",
    )
    parser.add_argument(
        "--warmup-script", action="append", default=[], metavar="SCRIPT",
        help="Custom warmup script (repeatable). Each adds a warmup variant "
             "to the matrix. When specified without --warmup-levels, the "
             "'none' level is excluded — add '--warmup-levels none' to include it.",
    )
    parser.add_argument(
        "--show-output", action="store_true",
        help="Show stdout/stderr from executed scripts (for --run-script).",
    )
    parser.add_argument(
        "--cache-modes", default="cold",
        help=(
            "Comma-separated build-cache axis for --run-script. Each mode "
            "produces a separate cell and sets AH_BENCH_CACHE_MODE in the "
            "child env. Values: 'cold' (cache guaranteed empty — every run "
            "builds from scratch; the historical behaviour) and "
            "'warm-overlay' (the script pre-populates a host-side cache, and "
            "the sandbox receives it as '--overlay <dir>' so reads fall "
            "through to it while writes copy up into the session upper and "
            "are discarded at teardown, per the Overlay-backed cache class in "
            "specs/Sandboxing/Local-Sandboxing-on-Windows.md §5.2). "
            "Pre-population time is EXCLUDED from the measurement — the "
            "script brackets it with ah_prepopulate_begin/ah_prepopulate_end "
            "and the harness subtracts it. Example: '--cache-modes "
            "cold,warm-overlay' measures both cache states head-to-head."
        ),
    )
    parser.add_argument(
        "--snapshot-modes", default="none",
        help=(
            "Comma-separated snapshot-mode axis for --run-script. Each mode "
            "produces a separate cell in the matrix and sets "
            "AH_BENCH_TAKE_SNAPSHOTS in the child env to drive the script's "
            "per-phase ah_snapshot helper. Values: 'none' (no snapshots "
            "taken, AH_BENCH_TAKE_SNAPSHOTS=0), 'taken' "
            "(AH_BENCH_TAKE_SNAPSHOTS=1). The default 'none' preserves "
            "backward-compatible behaviour. Example: '--snapshot-modes "
            "none,taken' runs every cell twice and tags results so you can "
            "compare per-phase snapshot overhead head-to-head with vanilla "
            "and sandbox-only baselines."
        ),
    )
    parser.add_argument(
        "--no-rebuild", action="store_true",
        help="Skip rebuilding Rust binaries (use existing binaries as-is).",
    )
    parser.add_argument(
        "--fuse-backstore", choices=["auto", "in-memory", "hostfs"], default="auto",
        help=(
            "Override which backstore the daemon's FUSE mount should use for "
            "this bench invocation.  `auto` (default) keeps the historical "
            "behaviour: project-defined projects in the hostfs allow-list "
            "(currently just `agent-harbor-full`) auto-switch to HostFs; "
            "everything else uses the daemon's pre-existing backstore.  "
            "Set `in-memory` or `hostfs` explicitly to force one backstore "
            "for ALL projects in this run.  HostFs persists content blobs "
            "in `tmp/agentharborfs-hostfs` and is required when the bench's "
            "writable workspace exceeds the daemon's `memory.max_bytes_in_memory` "
            "budget (~64 GiB); InMemory is faster for small workloads."
        ),
    )

    parser.add_argument(
        "--list-providers",
        action="store_true",
        help=(
            "Print the per-provider availability matrix for this host "
            "and exit. Use this to see which `just bench-nim` providers are "
            "runnable, platform-inapplicable skips, or blocking on a missing "
            "runtime prerequisite."
        ),
    )

    args = parser.parse_args()

    if args.list_providers:
        roots = _detect_test_fs_roots() if not args.system_wide else {}
        _print_provider_availability(roots, system_wide=args.system_wide)
        return

    # Serialize before any potentially expensive rebuild. A second harness
    # compiling release binaries while another run is timing would consume
    # CPU and disk bandwidth and invalidate the active benchmark even if the
    # second process were rejected later. Provider listing above remains an
    # intentionally lock-free, read-only diagnostic.
    try:
        benchmark_lock = _acquire_benchmark_lock(_global_benchmark_lock_dir())
    except BenchmarkAlreadyRunningError as e:
        print(f"Error: {e}", file=sys.stderr)
        sys.exit(1)
    atexit.register(_release_benchmark_lock, benchmark_lock)

    global _SKIP_REBUILD
    _SKIP_REBUILD = args.no_rebuild

    # Resolve binaries.
    ah_binary = ensure_binary("ah", args.ah_binary)
    print(f"ah binary: {ah_binary}")

    # Load projects.
    catalog_path = BENCH_DIR / "projects.toml"
    all_projects = load_projects(catalog_path)

    if args.projects:
        selected = [n.strip() for n in args.projects.split(",")]
        projects = {n: all_projects[n] for n in selected if n in all_projects}
    else:
        projects = all_projects

    # Filter by tier (cumulative: ci < report < full).
    if args.tier:
        tier_levels = {"ci": {"ci"}, "report": {"ci", "report"}, "full": {"ci", "report", "full"}}
        allowed_tiers = tier_levels.get(args.tier, {"ci", "report", "full"})
        projects = {n: p for n, p in projects.items() if p.tier in allowed_tiers}

    # Detect test filesystem roots.
    test_fs_roots = _detect_test_fs_roots() if not args.system_wide else {}
    if not args.system_wide:
        print(f"Test filesystems: {', '.join(f'{k}={v}' for k, v in test_fs_roots.items()) or 'none'}")

    if not args.run_script:
        unavailable_standard = _requested_unavailable_standard_configs(
            args.configs,
            test_fs_roots=test_fs_roots,
            system_wide=args.system_wide,
        )
        if unavailable_standard:
            print(
                "Error: requested benchmark configs are unavailable:",
                file=sys.stderr,
            )
            for config_name, reason in unavailable_standard:
                print(f"  {config_name}: {reason}", file=sys.stderr)
            print(
                "Provision the listed prerequisites and rerun, or remove "
                "those configs from the explicit selection. No benchmark "
                "runtime state was created.",
                file=sys.stderr,
            )
            sys.exit(1)

    # Filter standard benchmark configs using actual runtime prerequisites,
    # not merely OS support. Custom-script matrices perform an additional
    # explicit-request preflight below because their provider axis comes from
    # ``--fs`` rather than the static CONFIGS table.
    configs = _filter_configs(
        [
            config
            for config in CONFIGS
            if _is_config_available(
                config,
                test_fs_roots=test_fs_roots,
                system_wide=args.system_wide,
            )
        ],
        args.configs,
    )

    # Validate custom-script selections before creating or sweeping any
    # benchmark runtime state. A missing provider root is a configuration
    # error, so no clone/work directory should be touched before it is
    # reported to the caller.
    script_path: Path | None = None
    if args.run_script:
        script_path = Path(args.run_script).resolve()
        if not script_path.exists():
            print(f"Error: script not found: {script_path}", file=sys.stderr)
            sys.exit(1)
        unavailable_requested = _requested_unavailable_script_cells(
            sandbox=args.sandbox or "both",
            fs_arg=args.fs,
            selected_names=args.configs,
            test_fs_roots=test_fs_roots,
            system_wide=args.system_wide,
        )
        if unavailable_requested:
            print(
                "Error: requested benchmark cells are unavailable:",
                file=sys.stderr,
            )
            for cell_name, reason in unavailable_requested:
                print(f"  {cell_name}: {reason}", file=sys.stderr)
            print(
                "Provision the listed prerequisites and rerun, or remove "
                "those cells from the explicit selection. No benchmark "
                "runtime state was created.",
                file=sys.stderr,
            )
            sys.exit(1)

    print(f"Projects: {list(projects.keys())}")
    print(f"Configs: {[c.name for c in configs]}")
    print(f"Runs: {args.runs} measured + {args.warmup} warmup")
    print()

    # Set up temp dirs.
    # Anchor tmp_root under <REPO_ROOT>/tmp/ so bench runtime state
    # (clones, sandbox work dirs, logs) lives on the workspace ZFS
    # volume instead of the small NixOS-overlay /tmp on rootfs.  A
    # full-build self-host bench spools many GB through tmp_root;
    # when it lands in /tmp, rootfs hits ENOSPC and *other* tests
    # mid-run start failing with "No space left on device".
    #
    # If REPO_ROOT/tmp is not writable by the current user (for example
    # because a previous sudoed bench/test run left behind a root-owned
    # directory tree that we cannot reclaim), fall back to the system
    # tempdir so the bench still produces results instead of dying with
    # PermissionError before any project even clones.
    _bench_tmp_parent = REPO_ROOT / "tmp" / "bench-runtime"
    try:
        _bench_tmp_parent.mkdir(parents=True, exist_ok=True)
    except PermissionError:
        fallback = Path(tempfile.gettempdir()) / "ah-bench-runtime"
        fallback.mkdir(parents=True, exist_ok=True)
        print(
            f"WARNING: {_bench_tmp_parent} not writable; "
            f"using fallback tempdir {fallback}"
        )
        _bench_tmp_parent = fallback
    tmp_root = _create_bench_runtime_root(_bench_tmp_parent)
    # Repo cache: default to resources/bench-repos/ in the main checkout.
    # This persists across runs and is shared with worktrees.
    if args.repo_cache:
        repo_cache = Path(args.repo_cache)
    else:
        repo_cache = _find_main_checkout_cache()
    repo_cache.mkdir(parents=True, exist_ok=True)
    print(f"Repo cache: {repo_cache}")

    # Only PID-owned children below ``tmp/bench-runtime`` are safe to reap at
    # startup. Fixed paths such as ``tmp/agentharborfs-hostfs`` can remain mounted
    # in the long-lived snapshots daemon after the benchmark process exits,
    # and persistent/nested repo caches may belong to another concurrent run.
    # Never recursively sweep those shared paths here; their owning lifecycle
    # or explicit maintenance commands must clean them.

    work_dir = tmp_root / "work"
    work_dir.mkdir(parents=True, exist_ok=True)

    def cleanup() -> None:
        if not tmp_root.exists():
            return
        if args.keep_clones:
            try:
                _mark_bench_runtime_retained(tmp_root)
                print(f"Retained benchmark runtime: {tmp_root}")
            except (OSError, ValueError) as e:
                print(
                    f"WARNING: could not mark retained benchmark runtime "
                    f"{tmp_root}: {e}",
                    file=sys.stderr,
                )
            return
        shutil.rmtree(str(tmp_root), ignore_errors=True)
    atexit.register(cleanup)

    # Resolve proxy binary for agent mode.
    proxy_binary = None
    if args.mode in ("agent", "all"):
        proxy_binary = ensure_binary("llm-api-proxy", args.proxy_binary)
        print(f"llm-api-proxy binary: {proxy_binary}")

    logs_dir = tmp_root / "logs"
    logs_dir.mkdir(parents=True, exist_ok=True)

    # --- Custom script mode ---
    if args.run_script:
        assert script_path is not None

        # Build the config matrix from --sandbox and --fs flags.
        script_configs = _build_script_matrix(
            sandbox=args.sandbox or "both",
            fs_arg=args.fs,
            test_fs_roots=test_fs_roots,
            system_wide=args.system_wide,
        )
        script_configs = _filter_configs(script_configs, args.configs)

        # Build the warmup matrix.
        warmup_variants = _build_warmup_matrix(args)

        # Build the snapshot-mode matrix.
        # Each mode is a tuple (label, env-dict). The env-dict is merged
        # into the child env of every config in that mode's run, so a
        # benchmark script using AH_BENCH_TAKE_SNAPSHOTS toggles its
        # per-phase ah_snapshot calls without any other harness changes.
        snapshot_mode_names = [s.strip() for s in args.snapshot_modes.split(",") if s.strip()]
        snapshot_modes: list[tuple[str, dict[str, str]]] = []
        for name in snapshot_mode_names:
            if name == "none":
                snapshot_modes.append(("none", {"AH_BENCH_TAKE_SNAPSHOTS": "0"}))
            elif name == "taken":
                snapshot_modes.append(("taken", {"AH_BENCH_TAKE_SNAPSHOTS": "1"}))
            else:
                print(f"Error: unknown snapshot mode '{name}' (expected 'none' or 'taken')", file=sys.stderr)
                sys.exit(1)
        if not snapshot_modes:
            snapshot_modes = [("none", {"AH_BENCH_TAKE_SNAPSHOTS": "0"})]

        # Build-cache axis.  Same shape as the snapshot axis: the harness only
        # sets env vars, and the benchmark script decides what to do with them.
        #
        #   cold          The cache is guaranteed EMPTY.  The script points its
        #                 compiler cache at a per-run directory inside the
        #                 workspace, so every run measures a from-scratch build.
        #                 This is the historical behaviour.
        #
        #   warm-overlay  The script PRE-POPULATES a host-side cache directory
        #                 before any measured phase, and the sandbox receives it
        #                 as `--overlay <dir>`.  Per
        #                 specs/Sandboxing/Local-Sandboxing-on-Windows.md
        #                 §5.2 the "Overlay-backed cache" class reads existing
        #                 host data at the same path while writes copy up into
        #                 the session upper and are discarded at teardown — so a
        #                 warm cache accelerates the build without the sandbox
        #                 ever polluting the operator's real cache.
        #
        # Pre-population is deliberately NOT part of the measurement: the script
        # wraps it in `ah_prepopulate_begin`/`ah_prepopulate_end`, which emit
        # AH_BENCH_PREPOPULATE_* markers that the harness subtracts from the
        # measured command time (see `_strip_prepopulate_ms`).
        cache_mode_names = [c.strip() for c in args.cache_modes.split(",") if c.strip()]
        cache_modes: list[tuple[str, dict[str, str]]] = []
        for name in cache_mode_names:
            if name == "cold":
                cache_modes.append(("cold", {"AH_BENCH_CACHE_MODE": "cold"}))
            elif name == "warm-overlay":
                cache_modes.append(("warm-overlay", {"AH_BENCH_CACHE_MODE": "warm-overlay"}))
            else:
                print(
                    f"Error: unknown cache mode '{name}' (expected 'cold' or 'warm-overlay')",
                    file=sys.stderr,
                )
                sys.exit(1)
        if not cache_modes:
            cache_modes = [("cold", {"AH_BENCH_CACHE_MODE": "cold"})]

        print(f"Custom script: {script_path}")
        print(f"Warmup matrix: {[w.name for w in warmup_variants]}")
        print(f"Snapshot modes: {[m[0] for m in snapshot_modes]}")
        print(f"Cache modes: {[m[0] for m in cache_modes]}")
        print(f"Config matrix: {[c.name for c in script_configs]}")
        print()

        all_script_results: dict[str, RunResult] = {}

        for project_name, project in projects.items():
            print(f"=== Project: {project_name} ({project.category}) ===")

            # Phase 1: Clone all needed repos upfront (into default cache
            # and each test filesystem) so cloning output doesn't interleave
            # with benchmark results.
            print(f"  Preparing repos...")
            default_repo_dir = clone_project(project, repo_cache)
            cloned_fs_dirs: dict[str, Path] = {"default": default_repo_dir}
            for config in script_configs:
                if not _is_config_available(
                    config,
                    test_fs_roots=test_fs_roots,
                    system_wide=args.system_wide,
                ):
                    continue
                fs_key = _fs_key_for_config(config) or "default"
                if fs_key in cloned_fs_dirs:
                    continue
                repo_dir_for_config = _get_repo_dir_for_config(
                    config, project, repo_cache, test_fs_roots, args.system_wide,
                )
                if repo_dir_for_config is None:
                    continue
                repo_dir_for_config.parent.mkdir(parents=True, exist_ok=True)
                try:
                    cloned_fs_dirs[fs_key] = clone_project(project, repo_dir_for_config.parent, default_repo_dir)
                except subprocess.CalledProcessError:
                    print(f"  WARNING: clone into {fs_key} filesystem failed, skipping those configs")

            # Phase 2: For each warmup variant, warm all clones then run configs.
            for warmup in warmup_variants:
                print(f"  --- Warmup: {warmup.name} ---")

                # Warm each clone for this variant.
                for fs_key, repo_dir in cloned_fs_dirs.items():
                    warm_project(project, repo_dir, warmup.level)
                    if warmup.script:
                        subprocess.run(
                            ["bash", str(warmup.script)], cwd=str(repo_dir),
                            check=False, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, timeout=1200,
                        )

                # Iterate over snapshot modes × configs. The mode env is
                # merged into the child env so the same script binary
                # exercises both arms without script-side branching beyond
                # AH_BENCH_TAKE_SNAPSHOTS.
                # Snapshot axis x cache axis. Iterating the precomputed
                # cross-product keeps this a single loop, so the per-cell body
                # below is shared by both axes.
                mode_matrix = [
                    (sn, se, cn, ce)
                    for sn, se in snapshot_modes
                    for cn, ce in cache_modes
                ]
                for snap_name, snap_env, cache_name, cache_env in mode_matrix:
                    if len(snapshot_modes) > 1 or len(cache_modes) > 1:
                        print(f"  -- Snapshot mode: {snap_name} | Cache mode: {cache_name} --")
                    for config in script_configs:
                        if not _is_config_available(
                            config,
                            test_fs_roots=test_fs_roots,
                            system_wide=args.system_wide,
                        ):
                            continue

                        fs_key = _fs_key_for_config(config) or "default"
                        repo_dir = cloned_fs_dirs.get(fs_key)
                        if repo_dir is None:
                            continue

                        # Skip the snapshot-taken arm for configs that
                        # cannot meaningfully take snapshots: in-place,
                        # vanilla, and AH-sandbox-with-snapshots-disabled
                        # all have no AgentHarborFS mount, so AH_BENCH_TAKE_SNAPSHOTS=1
                        # is just a wasted no-op. Including them would
                        # double the matrix and dilute the comparison.
                        if snap_name == "taken" and (
                            config.in_place
                            or config.fs_snapshots is None
                            or config.fs_snapshots == "disable"
                        ):
                            continue

                        if config.fs_snapshots == "agentharborfs-interpose":
                            reset_interpose_daemon(repo_dir, ah_binary)

                        result = run_custom_script(
                            script_path, repo_dir, config, ah_binary,
                            work_dir, args.show_output,
                            extra_env={**snap_env, **cache_env},
                            snapshot_mode=snap_name,
                        )
                        key = (
                            f"{project_name}/{warmup.name}/{snap_name}/"
                            f"{cache_name}/{config.name}"
                        )
                        all_script_results[key] = result

                        status = "OK" if result.exit_code == 0 else f"exit={result.exit_code}"
                        disk_str = _format_bytes(result.disk_usage_bytes) if result.disk_usage_bytes else "--"
                        # snap_used surfaces the per-phase
                        # `phase_snap_usage` totals committed by the
                        # provider after each `ah_snapshot` call —
                        # the real CoW cost, vs. `disk=` which is the
                        # logical working-tree upper bound. Renders
                        # as `--` when the cell ran snap=none, when
                        # the backend doesn't introspect, or when
                        # the session is metadata-only (interpose).
                        snap_used_str, _ = _summarize_snap_usage(
                            result.phase_snap_usage,
                        )
                        phases_str = _format_phase_snap_inline(
                            result.phases, result.phase_snap_usage,
                        )
                        snap_tag = f" snap={snap_name}" if len(snapshot_modes) > 1 else ""
                        if len(cache_modes) > 1:
                            snap_tag = f"{snap_tag} cache={cache_name}"
                        print(
                            f"    {config.name:<28}{snap_tag:<14} "
                            f"{result.wall_clock_ms:>8.0f}ms ({status})  "
                            f"disk={disk_str} snap_used={snap_used_str}"
                            f"{phases_str}"
                        )

                        if result.workspace_dirty:
                            print(f"      WARNING: {result.workspace_dirty}", file=sys.stderr)

                        # Reset repo if the run modified it. This covers in-place
                        # configs and sandbox providers that leak changes (e.g.
                        # sandbox-only, sandbox-git, agentharborfs-interpose).
                        # The clean step uses --force twice ("-ffdx") so it
                        # recurses into nested git repositories — by default,
                        # `git clean -fdx` SKIPS subdirs that have their own
                        # `.git` (e.g. the Nim bench's csources_v3, dist/*).
                        # Stale build artifacts in those nested repos cause
                        # subsequent cells to start from inconsistent state
                        # — silent ABI mismatches, partial linkage, etc. The
                        # double-force tells git to descend and clean them too.
                        if result.workspace_dirty or config.in_place:
                            _run_quiet(["git", "-C", str(repo_dir), "checkout", ".", "--force"])
                            # Retry git clean: on AgentHarborFS-FUSE, concurrent
                            # readdir+unlink during the clean can leave a
                            # directory not-yet-empty for the first rmdir
                            # call (the daemon settles the readdir cache
                            # within a beat). A re-run reliably finishes.
                            last_err: subprocess.CalledProcessError | None = None
                            for _ in range(3):
                                try:
                                    _run_quiet(["git", "-C", str(repo_dir), "clean", "-ffdx"])
                                    last_err = None
                                    break
                                except subprocess.CalledProcessError as e:
                                    last_err = e
                            if last_err is not None:
                                # Fall back to rm -rf on whatever git left
                                # behind so the next cell still starts clean;
                                # raise only if even that fails.
                                _run_quiet([
                                    "find", str(repo_dir),
                                    "-mindepth", "1", "-maxdepth", "1",
                                    "!", "-name", ".git",
                                    "-exec", "rm", "-rf", "{}", "+",
                                ])
                                _run_quiet(["git", "-C", str(repo_dir), "checkout", ".", "--force"])

            print()

        # Print summary table. Compute a baseline (vanilla / snap=none) and
        # show each cell's wall time as both ms and a ratio vs that baseline,
        # which is the direct answer to "what does AgentHarborFS + snapshots cost
        # me over a clean worktree?"
        print("=== Results ===\n")
        # `Disk` is the working-tree logical size (du -sb at the end
        # of the run). `SnapUsed` is the per-phase snapshot byte
        # cost summed across phases — the real CoW delta committed
        # to the backing store after each `ah_snapshot` call. They
        # answer two different questions: Disk is "how big does the
        # workspace look to the app?" and SnapUsed is "how much did
        # the snapshot infrastructure actually persist?". For
        # metadata-only sessions (AgentHarborFS interpose) and snap=none
        # cells, SnapUsed renders as `--`.
        header = (
            f"{'Project/Warmup/Snap/Config':<60} {'Time':>10} "
            f"{'Disk':>12} {'SnapUsed':>10} "
            f"{'vsVanilla':>10} {'Status':>8}"
        )
        print(header)
        print("-" * len(header))

        # Group by project so vanilla baseline picks the right reference.
        per_project_baseline: dict[str, float] = {}
        for key, r in all_script_results.items():
            # Key shape: "<project>/<warmup>/<snap>/<config>"
            parts = key.split("/")
            if len(parts) < 4:
                continue
            proj, _warmup, _snap, cfg = parts[0], parts[1], parts[2], "/".join(parts[3:])
            if cfg.startswith("vanilla") and r.exit_code == 0 and proj not in per_project_baseline:
                per_project_baseline[proj] = r.wall_clock_ms

        for key, r in sorted(all_script_results.items()):
            status = "OK" if r.exit_code == 0 else f"FAIL({r.exit_code})"
            disk_str = _format_bytes(r.disk_usage_bytes) if r.disk_usage_bytes else "--"
            snap_used_str, _ = _summarize_snap_usage(r.phase_snap_usage)
            proj = key.split("/", 1)[0]
            baseline = per_project_baseline.get(proj)
            ratio_str = "--"
            if baseline and r.exit_code == 0:
                ratio_str = f"{r.wall_clock_ms / baseline:.2f}x"
            print(
                f"{key:<60} {r.wall_clock_ms:>9.0f}ms "
                f"{disk_str:>12} {snap_used_str:>10} "
                f"{ratio_str:>10} {status:>8}"
            )

        # Reshape run-script results into the same nested dict the
        # detailed/summary/HTML pipeline already understands:
        #   project -> config_label -> [RunResult]
        # where config_label encodes the (warmup × snapshot-mode × config)
        # tuple as "<warmup>/<snap>/<config>". --run-script collects one
        # run per cell (no --runs replication), so the list always has
        # exactly one entry; the existing aggregator handles that fine.
        script_results_nested: dict[str, dict[str, list[RunResult]]] = {}
        for key, r in all_script_results.items():
            parts = key.split("/", 3)
            if len(parts) < 4:
                continue
            proj, warmup, snap, config_tail = parts
            label = f"{warmup}/{snap}/{config_tail}"
            script_results_nested.setdefault(proj, {}).setdefault(label, []).append(r)

        script_caveats = cell_caveats_for(script_configs)
        benchmark_json = build_benchmark_json(script_results_nested, script_caveats)
        detailed_json = build_detailed_json(script_results_nested, script_caveats)

        output_path = Path(args.output)
        output_path.write_text(json.dumps(benchmark_json, indent=2) + "\n", encoding="utf-8")
        print(f"Benchmark JSON: {output_path}")

        detailed_path = Path(args.detailed_output)
        detailed_path.write_text(json.dumps(detailed_json, indent=2) + "\n", encoding="utf-8")
        print(f"Detailed JSON: {detailed_path}")

        if args.html:
            # Embed the *relative* path to the detailed JSON so the report
            # works when both files are served from the same directory.
            # The template falls back to inline data if the fetch fails
            # (e.g. file:// opens that block local fetch), so we also keep
            # the inline data path available by passing sidecar_data_url
            # only when the JSON sits next to the HTML.
            html_path = Path(args.html)
            try:
                # If both outputs are in the same directory, prefer the
                # bare filename so the report is portable.
                if html_path.resolve().parent == detailed_path.resolve().parent:
                    sidecar = detailed_path.name
                else:
                    sidecar = str(detailed_path.resolve())
            except (OSError, ValueError):
                sidecar = None
            generate_html_report(
                detailed_json, benchmark_json, html_path,
                sidecar_data_url=sidecar,
            )

        failed_cells = [(key, r) for key, r in all_script_results.items() if r.exit_code != 0]
        if failed_cells:
            print(f"\n=== FAILED BENCHMARK CELLS ({len(failed_cells)}) ===\n", file=sys.stderr)
            for key, r in failed_cells:
                print(f"  {key}: exit={r.exit_code}", file=sys.stderr)
            sys.exit(1)

        return

    # Collect results.
    all_results: dict[str, dict[str, list[RunResult]]] = {}

    for project_name, project in projects.items():
        print(f"=== Project: {project_name} ({project.category}) ===")

        # If this project will exercise agentharborfs-fuse, ask the daemon to
        # remount with the requested backstore now (no sudo needed; the
        # daemon already owns the mount and exposes unmount/mount over
        # its socket).  See `--fuse-backstore` and
        # `_ensure_fuse_backstore_for_project` for the override matrix.
        if any(c.fs_snapshots == "agentharborfs-fuse" for c in configs):
            _ensure_fuse_backstore_for_project(
                project, ah_binary, override=args.fuse_backstore,
            )

        # Clone into default cache for warmup and non-FS configs.
        default_repo_dir = clone_project(project, repo_cache)

        # Warm the base repo: install deps + prime build cache.
        warm_project(project, default_repo_dir, args.warmup_level)

        all_results[project_name] = {}

        # Track which test-FS repo dirs we've cloned + warmed.
        warmed_dirs: dict[str, Path] = {"default": default_repo_dir}

        # --- Sandbox benchmark mode ---
        if args.mode not in ("sandbox", "all"):
            configs_to_run: list[BenchConfig] = []
        else:
            configs_to_run = configs

        for config in configs_to_run:
            # Determine the appropriate repo dir for this config.
            repo_dir_for_config = _get_repo_dir_for_config(
                config, project, repo_cache, test_fs_roots, args.system_wide,
            )
            if repo_dir_for_config is None:
                print(f"  Config: {config.name} — SKIPPED (test filesystem not available)")
                continue

            # Clone + warm into the config-specific dir if needed.
            fs_key = _fs_key_for_config(config) or "default"
            if fs_key not in warmed_dirs:
                repo_dir_for_config.parent.mkdir(parents=True, exist_ok=True)
                try:
                    repo_dir = clone_project(project, repo_dir_for_config.parent, default_repo_dir)
                    warm_project(project, repo_dir, args.warmup_level)
                    warmed_dirs[fs_key] = repo_dir
                except subprocess.CalledProcessError:
                    print(f"  Config: {config.name} — SKIPPED (clone failed, likely insufficient space on test filesystem)")
                    continue
            else:
                repo_dir = warmed_dirs.get(fs_key, default_repo_dir)

            print(f"  Config: {config.name} (repo: {repo_dir})")
            config_results: list[RunResult] = []
            all_results[project_name][config.name] = config_results

            def _do_run(idx: int) -> RunResult:
                if config.in_place:
                    return run_in_place(project, repo_dir, work_dir)
                elif config.fs_snapshots is None:
                    return run_vanilla(project, repo_dir, work_dir, idx)
                else:
                    return run_ah_sandbox(project, repo_dir, config, ah_binary)

            # Pre-spawn interpose daemon to avoid cold-start penalty.
            if config.fs_snapshots == "agentharborfs-interpose":
                warm_interpose_daemon(repo_dir, ah_binary)

            # Warmup runs.
            for i in range(args.warmup):
                print(f"    Warmup {i + 1}/{args.warmup} ...", end="", flush=True)
                _do_run(i)
                print(" done")
                _check_daemon_health(config, ah_binary)

            # Measured runs.
            for i in range(args.runs):
                print(f"    Run {i + 1}/{args.runs} ...", end="", flush=True)
                result = _do_run(1000 + i)
                config_results.append(result)
                _check_daemon_health(config, ah_binary)
                if result.error:
                    status = f"ERR: {result.error}"
                elif result.exit_code != 0:
                    status = f"FAIL: exit={result.exit_code}"
                else:
                    status = "OK"
                phases_str = ""
                if result.phases:
                    phases_str = " [" + ", ".join(f"{k}={v:.0f}" for k, v in result.phases.items()) + "]"
                print(f" {result.wall_clock_ms:.0f}ms ({status}){phases_str}")

            agg = aggregate_runs(config_results)
            failed = agg.get("failed", 0)
            fail_str = f" ({failed} failed)" if failed else ""
            print(f"    Median: {agg.get('median_ms', 'N/A')}ms{fail_str}")

        # --- Agent benchmark mode ---
        if args.mode in ("agent", "all") and project.scenario_file and proxy_binary:
            scenario_path = REPO_ROOT / project.scenario_file
            if not scenario_path.exists():
                print(f"  Agent mode: SKIPPED (scenario not found: {scenario_path})")
            else:
                # Ensure repos are cloned into test filesystems for snapshot configs.
                for config in configs:
                    fs_key = _fs_key_for_config(config)
                    if fs_key and fs_key not in warmed_dirs:
                        repo_dir_for_config = _get_repo_dir_for_config(
                            config, project, repo_cache, test_fs_roots, args.system_wide,
                        )
                        if repo_dir_for_config:
                            repo_dir_for_config.parent.mkdir(parents=True, exist_ok=True)
                            try:
                                repo_dir = clone_project(project, repo_dir_for_config.parent, default_repo_dir)
                                warm_project(project, repo_dir, args.warmup_level)
                                warmed_dirs[fs_key] = repo_dir
                            except subprocess.CalledProcessError:
                                print(f"  Agent {config.name}: clone failed (insufficient space?), skipping")

                request_log = logs_dir / f"{project_name}-agent-requests.jsonl"

                # Start mock server.
                mock_server = start_mock_server(
                    proxy_binary, scenario_path, request_log,
                    agent_type="claude-code",
                )
                print(f"  Mock LLM server on port {mock_server.port}")

                try:
                    # Vanilla agent run.
                    agent_key = f"agent-vanilla"
                    print(f"  Config: {agent_key}")
                    agent_results: list[RunResult] = []
                    all_results[project_name][agent_key] = agent_results

                    for i in range(args.runs):
                        print(f"    Run {i + 1}/{args.runs} ...", end="", flush=True)
                        result = run_agent_vanilla(
                            project, default_repo_dir, work_dir,
                            mock_server.port, request_log, args.agent, 2000 + i,
                        )
                        result.config_name = agent_key
                        agent_results.append(result)
                        t_info = ""
                        if result.timings.get("T_total_ms"):
                            t_info = f" T_total={result.timings['T_total_ms']:.0f}ms"
                        if result.timings.get("T_startup_ms"):
                            t_info += f" T_startup={result.timings['T_startup_ms']:.0f}ms"
                        status = "OK" if result.error is None and result.exit_code == 0 else f"exit={result.exit_code}"
                        print(f" {result.wall_clock_ms:.0f}ms ({status}){t_info}")

                    # AH agent runs with each snapshot provider.
                    for config in configs:
                        if config.in_place or config.fs_snapshots is None:
                            continue
                        ah_key = f"agent-{config.name}"
                        repo_dir = warmed_dirs.get(
                            _fs_key_for_config(config) or "default", default_repo_dir
                        )
                        print(f"  Config: {ah_key}")
                        ah_results: list[RunResult] = []
                        all_results[project_name][ah_key] = ah_results

                        for i in range(args.runs):
                            print(f"    Run {i + 1}/{args.runs} ...", end="", flush=True)
                            result = run_agent_ah(
                                project, repo_dir, config, ah_binary,
                                mock_server.port, request_log, args.agent,
                            )
                            result.config_name = ah_key
                            ah_results.append(result)
                            t_info = ""
                            if result.timings.get("T_total_ms"):
                                t_info = f" T_total={result.timings['T_total_ms']:.0f}ms"
                            status = "OK" if result.error is None and result.exit_code == 0 else f"exit={result.exit_code}"
                            print(f" {result.wall_clock_ms:.0f}ms ({status}){t_info}")

                finally:
                    mock_server.stop()

        print()

    # Build output. Caveats come from the same config list that produced the
    # cells, so a cell can never reach a report without its warning.
    standard_caveats = cell_caveats_for(configs)
    benchmark_json = build_benchmark_json(all_results, standard_caveats)
    detailed_json = build_detailed_json(all_results, standard_caveats)

    output_path = Path(args.output)
    output_path.write_text(json.dumps(benchmark_json, indent=2) + "\n", encoding="utf-8")
    print(f"Benchmark JSON: {output_path}")

    detailed_path = Path(args.detailed_output)
    detailed_path.write_text(json.dumps(detailed_json, indent=2) + "\n", encoding="utf-8")
    print(f"Detailed JSON: {detailed_path}")

    if args.html:
        generate_html_report(detailed_json, benchmark_json, Path(args.html))

    # Print summary table.
    print("\n=== Summary ===\n")
    header = f"{'Project':<12} {'Config':<22} {'Total':>8} {'WsProv':>8} {'Deps':>8} {'SbxSet':>8} {'Cmd':>8} {'Clean':>8} {'Disk':>10} {'vsVnl':>8}"
    print(header)
    print("-" * len(header))
    for project_name in sorted(all_results):
        configs_data = all_results[project_name]
        vanilla_agg = aggregate_runs(configs_data.get("vanilla", []))
        vanilla_median = vanilla_agg.get("median_ms")
        agent_vanilla_agg = aggregate_runs(configs_data.get("agent-vanilla", []))
        agent_vanilla_median = agent_vanilla_agg.get("median_ms")

        for config_name in [
            "in-place", "vanilla", "ah-in-place", "ah-git",
            "ah-agentharborfs-fuse", "ah-agentharborfs-interpose", "ah-zfs", "ah-btrfs",
            "agent-vanilla", "agent-ah-in-place", "agent-ah-git",
            "agent-ah-agentharborfs-fuse", "agent-ah-agentharborfs-interpose", "agent-ah-zfs",
        ]:
            if config_name not in configs_data:
                continue
            runs = configs_data[config_name]
            agg = aggregate_runs(runs)
            median = agg.get("median_ms")
            if median is None:
                continue

            phases = aggregate_phases(runs)
            disk = aggregate_disk(runs)

            ratio_str = ""
            if config_name.startswith("agent-"):
                baseline = agent_vanilla_median
                is_baseline = config_name == "agent-vanilla"
            else:
                baseline = vanilla_median
                is_baseline = config_name in ("vanilla", "in-place")
            if baseline and not is_baseline:
                ratio_str = f"{median / baseline:.2f}x"

            disk_str = _format_bytes(disk) if disk else "--"

            print(
                f"{project_name:<12} {config_name:<22} "
                f"{median:>7.0f}ms "
                f"{phases.get('workspace_provision', 0):>7.0f}ms "
                f"{phases.get('dep_setup', 0):>7.0f}ms "
                f"{phases.get('sandbox_setup', 0):>7.0f}ms "
                f"{phases.get('command', 0):>7.0f}ms "
                f"{phases.get('cleanup', 0):>7.0f}ms "
                f"{disk_str:>10} "
                f"{ratio_str:>8}"
            )

    # Report workspace integrity violations.
    dirty_runs = []
    for project_name, configs_data in all_results.items():
        for config_name, runs in configs_data.items():
            for r in runs:
                if r.workspace_dirty:
                    dirty_runs.append((project_name, config_name, r.workspace_dirty))

    if dirty_runs:
        print(f"\n=== WORKSPACE INTEGRITY FAILURES ({len(dirty_runs)}) ===\n")
        for pn, cn, msg in dirty_runs:
            print(f"  {pn} / {cn}: {msg}")
        sys.exit(1)
    else:
        print("\nWorkspace integrity: OK (no original workspaces were modified)")


if __name__ == "__main__":
    main()
