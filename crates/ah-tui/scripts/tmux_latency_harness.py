#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Macro TUI latency harness for cross-tool comparisons (tmux + terminal IO + event loop).

This script measures:
  1) Keypress -> first visible update latency (distribution: p50/p95/p99)
  2) Idle-resume latency: first key after long idle (DS-147 class)

It uses tmux to:
  - create an isolated server (unique socket name),
  - launch a TUI tool in a fixed-size pane,
  - inject keys via `tmux send-keys`,
  - detect the first visible change via `tmux capture-pane` polling.

The resulting numbers are intended for cross-tool comparisons (Agent Harbor vs Codex CLI vs
Claude Code). For internal microbenchmarks, use `just bench-tui` and `just profile-tui-alloc`.

Notes:
  - capture-pane polling introduces quantization: you cannot detect a change faster than you
    can poll. We record capture-pane call timings to make this overhead explicit.
  - Tools that update the UI autonomously (spinners, clocks, background streaming) can skew
    the results; prefer actions that cause local, unambiguous visible changes (typing 1 char).
"""

from __future__ import annotations

import argparse
import dataclasses
import json
import os
import pathlib
import shlex
import signal
import statistics
import subprocess
import sys
import time
from typing import Iterable


REPO_ROOT = pathlib.Path(__file__).resolve().parents[3]


def _now_ns() -> int:
    return time.monotonic_ns()


def _ns_to_ms(ns: int) -> float:
    return ns / 1_000_000.0


def _quantile(sorted_vals: list[float], q: float) -> float:
    if not sorted_vals:
        raise ValueError("quantile() requires at least one value")
    if not (0.0 <= q <= 1.0):
        raise ValueError(f"q must be in [0,1], got {q}")
    if len(sorted_vals) == 1:
        return float(sorted_vals[0])
    pos = q * (len(sorted_vals) - 1)
    lo = int(pos)
    hi = min(lo + 1, len(sorted_vals) - 1)
    frac = pos - lo
    return (1.0 - frac) * float(sorted_vals[lo]) + frac * float(sorted_vals[hi])


def _run(
    argv: list[str],
    *,
    check: bool = True,
    capture_output: bool = False,
    cwd: pathlib.Path | None = None,
    env: dict[str, str] | None = None,
    text: bool = True,
    timeout_s: float | None = None,
) -> subprocess.CompletedProcess[str]:
    kwargs: dict[str, object] = {
        "cwd": str(cwd) if cwd else None,
        "env": env,
        "text": text,
    }
    if capture_output:
        kwargs["stdout"] = subprocess.PIPE
        kwargs["stderr"] = subprocess.PIPE
    if timeout_s is not None:
        kwargs["timeout"] = timeout_s
    return subprocess.run(argv, check=check, **kwargs)  # type: ignore[arg-type]


def _fmt_ms(ms: float) -> str:
    if ms >= 1000.0:
        return f"{ms/1000.0:.2f}s"
    if ms >= 10.0:
        return f"{ms:.1f}ms"
    return f"{ms:.2f}ms"


def _read_text(path: pathlib.Path) -> str | None:
    try:
        return path.read_text()
    except FileNotFoundError:
        return None


def _wait_for_file(path: pathlib.Path, timeout_s: float) -> None:
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if path.exists():
            return
        time.sleep(0.01)
    raise TimeoutError(f"Timed out waiting for file: {path}")


def _parse_pane_size(spec: str) -> tuple[int, int]:
    try:
        cols_s, rows_s = spec.lower().split("x", 1)
        cols = int(cols_s)
        rows = int(rows_s)
    except Exception as e:
        raise argparse.ArgumentTypeError(f"invalid pane spec {spec!r}, expected WxH") from e
    if cols <= 0 or rows <= 0:
        raise argparse.ArgumentTypeError(f"pane dimensions must be > 0, got {cols}x{rows}")
    return (cols, rows)


def _parse_keys(spec: str) -> list[str]:
    # Comma-separated tokens; each token is passed as an argument to `tmux send-keys`.
    # Example: "a" or "Tab" or "C-c" or "Escape" or "a,Backspace".
    tokens = [t.strip() for t in spec.split(",") if t.strip()]
    if not tokens:
        raise argparse.ArgumentTypeError("keys spec must not be empty")
    return tokens


@dataclasses.dataclass(frozen=True)
class BootstrapStep:
    id: str
    if_contains: str
    keys: list[str]
    sleep_s: float = 0.3


@dataclasses.dataclass(frozen=True)
class ToolPreset:
    id: str
    tool_name: str
    cmd: list[str]
    version_cmd: list[str] | None
    bootstrap_steps: list[BootstrapStep] = dataclasses.field(default_factory=list)


PRESETS: dict[str, ToolPreset] = {
    "agent-harbor-dashboard": ToolPreset(
        id="agent-harbor-dashboard",
        tool_name="Agent Harbor",
        cmd=[str(REPO_ROOT / "target" / "release" / "ah"), "tui", "dashboard"],
        version_cmd=None,
    ),
    "codex-cli": ToolPreset(
        id="codex-cli",
        tool_name="Codex CLI",
        cmd=["codex"],
        version_cmd=["codex", "--version"],
        bootstrap_steps=[
            BootstrapStep(
                id="trust_prompt_enter",
                if_contains="allow Codex to work in this folder without asking for approval",
                keys=["Enter"],
            )
        ],
    ),
    "claude-code": ToolPreset(
        id="claude-code",
        tool_name="Claude Code",
        cmd=["claude"],
        version_cmd=["claude", "--version"],
        bootstrap_steps=[
            BootstrapStep(
                id="trust_prompt_enter",
                if_contains="Do you trust the files in this folder?",
                keys=["Enter"],
            )
        ],
    ),
}


@dataclasses.dataclass
class LatencyStats:
    samples_ms: list[float]
    p50_ms: float
    p95_ms: float
    p99_ms: float
    min_ms: float
    max_ms: float

    @classmethod
    def from_samples(cls, samples_ms: list[float]) -> "LatencyStats":
        if not samples_ms:
            raise ValueError("LatencyStats requires at least one sample")
        s = sorted(float(x) for x in samples_ms)
        return cls(
            samples_ms=samples_ms,
            p50_ms=_quantile(s, 0.50),
            p95_ms=_quantile(s, 0.95),
            p99_ms=_quantile(s, 0.99),
            min_ms=min(s),
            max_ms=max(s),
        )


@dataclasses.dataclass
class ToolRunResult:
    date: str
    tool: str
    version: str
    pane: str
    action: str
    samples: int
    latency: LatencyStats
    capture_pane_ms: LatencyStats
    notes: str
    idle_minutes: float | None = None
    idle_latency_ms: float | None = None


class TmuxHarness:
    def __init__(self, server_name: str):
        self.server_name = server_name

    def tmux(self, args: list[str], *, check: bool = True, capture: bool = False) -> str:
        cp = _run(
            ["tmux", "-L", self.server_name, *args],
            check=check,
            capture_output=capture,
            text=True,
        )
        return (cp.stdout or "") if capture else ""

    def kill_server(self) -> None:
        self.tmux(["kill-server"], check=False, capture=False)


def _capture_pane(h: TmuxHarness, target: str) -> str:
    # `-p` prints, default range is the visible pane. We intentionally do not
    # include escape sequences (`-e`) because we want visible text diffs.
    return h.tmux(["capture-pane", "-p", "-t", target], capture=True)


def _measure_capture_pane_overhead_ms(
    h: TmuxHarness, target: str, samples: int
) -> list[float]:
    out: list[float] = []
    for _ in range(samples):
        t0 = _now_ns()
        _capture_pane(h, target)
        t1 = _now_ns()
        out.append(_ns_to_ms(t1 - t0))
    return out


def _wait_for_quiescence(
    h: TmuxHarness,
    target: str,
    *,
    stable_for_s: float,
    timeout_s: float,
    poll_ms: int,
) -> None:
    start = time.monotonic()
    last = _capture_pane(h, target)
    last_change = time.monotonic()
    while True:
        if time.monotonic() - start > timeout_s:
            return
        time.sleep(max(poll_ms, 1) / 1000.0)
        cur = _capture_pane(h, target)
        if cur != last:
            last = cur
            last_change = time.monotonic()
            continue
        if time.monotonic() - last_change >= stable_for_s:
            return


def _wait_for_pid(pid: int, timeout_s: float) -> None:
    deadline = time.monotonic() + timeout_s
    proc_path = pathlib.Path("/proc") / str(pid)
    while time.monotonic() < deadline:
        if proc_path.exists():
            return
        time.sleep(0.01)
    raise TimeoutError(f"Timed out waiting for /proc/{pid} to exist")


def _pid_exists(pid: int) -> bool:
    return (pathlib.Path("/proc") / str(pid)).exists()


def _best_effort_kill_pid(pid: int, *, grace_s: float) -> None:
    if pid <= 0:
        return
    if not _pid_exists(pid):
        return

    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        return
    except PermissionError:
        return

    deadline = time.monotonic() + max(grace_s, 0.0)
    while time.monotonic() < deadline:
        if not _pid_exists(pid):
            return
        time.sleep(0.05)

    try:
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        return
    except PermissionError:
        return


def _shell_quote_argv(argv: list[str]) -> str:
    return " ".join(shlex.quote(a) for a in argv)


def _run_bootstrap_steps(
    h: TmuxHarness,
    target: str,
    *,
    steps: list[BootstrapStep],
    timeout_s: float,
) -> list[str]:
    if not steps:
        return []
    deadline = time.monotonic() + timeout_s
    applied: list[str] = []
    while time.monotonic() < deadline:
        pane = _capture_pane(h, target)
        matched = False
        for step in steps:
            if step.if_contains not in pane:
                continue
            h.tmux(["send-keys", "-t", target, *step.keys], check=True)
            applied.append(step.id)
            matched = True
            time.sleep(max(step.sleep_s, 0.0))
            break
        if not matched:
            break
    return applied


def _write_wrapper_script(
    path: pathlib.Path,
    *,
    pid_file: pathlib.Path,
    cmd_argv: list[str],
    extra_env: dict[str, str],
) -> None:
    lines: list[str] = [
        "#!/usr/bin/env bash",
        "set -euo pipefail",
    ]
    for k, v in extra_env.items():
        lines.append(f"export {k}={shlex.quote(v)}")
    lines.append(f"echo $$ > {shlex.quote(str(pid_file))}")
    lines.append(f"exec {_shell_quote_argv(cmd_argv)}")
    path.write_text("\n".join(lines) + "\n")
    path.chmod(0o755)


def _start_tool_in_tmux(
    h: TmuxHarness,
    *,
    session: str,
    cols: int,
    rows: int,
    wrapper_script: pathlib.Path,
) -> str:
    # Create a new session with a single pane at the requested dimensions.
    #
    # Important: pass the wrapper as the window command so tmux does not start an
    # interactive login shell first (which can run slow user RC files and delay
    # the PID file creation).
    h.tmux(
        [
            "new-session",
            "-d",
            "-x",
            str(cols),
            "-y",
            str(rows),
            "-s",
            session,
            str(wrapper_script),
        ],
        check=True,
    )
    return f"{session}:0.0"


def _measure_keypress_to_visible_ms(
    h: TmuxHarness,
    target: str,
    *,
    keys: list[str],
    samples: int,
    poll_ms: int,
    timeout_ms: int,
    inter_sample_sleep_ms: int,
) -> list[float]:
    results: list[float] = []
    for _ in range(samples):
        baseline = _capture_pane(h, target)
        t0 = _now_ns()
        h.tmux(["send-keys", "-t", target, *keys], check=True)

        deadline_ns = t0 + (timeout_ms * 1_000_000)
        while True:
            cur = _capture_pane(h, target)
            if cur != baseline:
                t1 = _now_ns()
                results.append(_ns_to_ms(t1 - t0))
                break
            if _now_ns() >= deadline_ns:
                # Record as timeout to make failures visible in stats.
                results.append(float(timeout_ms))
                break
            time.sleep(max(poll_ms, 1) / 1000.0)

        if inter_sample_sleep_ms > 0:
            time.sleep(inter_sample_sleep_ms / 1000.0)
    return results


def _git_short_head() -> str | None:
    try:
        cp = _run(["git", "rev-parse", "--short", "HEAD"], capture_output=True, cwd=REPO_ROOT)
        return (cp.stdout or "").strip() or None
    except Exception:
        return None


def _today_utc() -> str:
    return time.strftime("%Y-%m-%d", time.gmtime())


def _tool_version(preset: ToolPreset) -> str:
    if preset.id == "agent-harbor-dashboard":
        head = _git_short_head()
        if head:
            return f"git:{head}"
        return "git:unknown"
    if preset.version_cmd is None:
        return "unknown"
    try:
        cp = _run(preset.version_cmd, capture_output=True)
        out = (cp.stdout or "").strip()
        # Keep only the first line to avoid huge version banners.
        return out.splitlines()[0] if out else "unknown"
    except Exception as e:
        return f"unknown ({type(e).__name__})"


def _write_json(path: pathlib.Path, obj: object) -> None:
    path.write_text(json.dumps(obj, indent=2, sort_keys=True) + "\n")


def _write_tsv(path: pathlib.Path, header: str, values: Iterable[float]) -> None:
    lines = [header]
    for v in values:
        lines.append(f"{v:.3f}")
    path.write_text("\n".join(lines) + "\n")


def run_preset(
    preset: ToolPreset,
    *,
    pane_cols: int,
    pane_rows: int,
    action_keys: list[str],
    samples: int,
    poll_ms: int,
    timeout_ms: int,
    startup_wait_s: float,
    quiesce_s: float,
    quiesce_timeout_s: float,
    inter_sample_sleep_ms: int,
    idle_minutes: float | None,
    idle_keys: list[str] | None,
    idle_timeout_ms: int,
    output_dir: pathlib.Path,
    keep_tmux: bool,
) -> ToolRunResult:
    server_name = f"ah-lat-{os.getpid()}-{preset.id}-{int(time.time())}"
    h = TmuxHarness(server_name)
    session = "lat"
    tool_dir = output_dir / preset.id
    tool_dir.mkdir(parents=True, exist_ok=True)

    pid_file = tool_dir / "pid.txt"
    wrapper_script = tool_dir / "run.sh"
    pid: int | None = None

    extra_env: dict[str, str] = {}
    notes_parts: list[str] = []
    if preset.id == "agent-harbor-dashboard":
        state_dir = tool_dir / "state"
        (state_dir / "ah_home").mkdir(parents=True, exist_ok=True)
        (state_dir / "sockets").mkdir(parents=True, exist_ok=True)
        extra_env.update(
            {
                "AH_HOME": str(state_dir / "ah_home"),
                "AH_SOCKET_DIR": str(state_dir / "sockets"),
                # Ensure any tmux usage by the dashboard is isolated to this server.
                "TMUX_TEST_SOCKET": server_name,
                "TMUX_TEST_SESSION": "ah-lat",
            }
        )
        notes_parts.append("isolated AH_HOME/AH_SOCKET_DIR + TMUX_TEST_SOCKET")

    try:
        _write_wrapper_script(
            wrapper_script, pid_file=pid_file, cmd_argv=preset.cmd, extra_env=extra_env
        )

        target = _start_tool_in_tmux(
            h, session=session, cols=pane_cols, rows=pane_rows, wrapper_script=wrapper_script
        )

        # Allow startup draws to complete.
        if startup_wait_s > 0:
            time.sleep(startup_wait_s)

        # Wait until the tool has exec'd and /proc/PID exists.
        _wait_for_file(pid_file, timeout_s=30.0)
        pid_raw = _read_text(pid_file)
        if pid_raw is None:
            raise RuntimeError(f"PID file unreadable: {pid_file}")
        try:
            pid = int(pid_raw.strip())
        except ValueError as e:
            raise RuntimeError(f"Invalid PID in {pid_file}: {pid_raw!r}") from e
        _wait_for_pid(pid, timeout_s=30.0)

        # Some competitor tools show a first-run trust prompt; automatically clear it
        # so our measurements reflect steady-state responsiveness, not onboarding UX.
        applied_bootstrap = _run_bootstrap_steps(
            h,
            target,
            steps=preset.bootstrap_steps,
            timeout_s=10.0,
        )
        for step_id in applied_bootstrap:
            notes_parts.append(f"bootstrap={step_id}")

        # Try to start measurements from a quiet UI (best-effort).
        if quiesce_s > 0:
            _wait_for_quiescence(
                h,
                target,
                stable_for_s=quiesce_s,
                timeout_s=quiesce_timeout_s,
                poll_ms=max(poll_ms, 5),
            )

        # Record capture-pane overhead (helps interpret quantization).
        capture_samples = _measure_capture_pane_overhead_ms(
            h, target, samples=min(30, samples)
        )
        capture_stats = LatencyStats.from_samples(capture_samples)

        # Main keypress->visible distribution.
        latencies = _measure_keypress_to_visible_ms(
            h,
            target,
            keys=action_keys,
            samples=samples,
            poll_ms=poll_ms,
            timeout_ms=timeout_ms,
            inter_sample_sleep_ms=inter_sample_sleep_ms,
        )
        keypress_timeouts = sum(1 for v in latencies if v == float(timeout_ms))
        if keypress_timeouts:
            notes_parts.append(
                f"keypress_timeouts={keypress_timeouts}/{samples} (cap={timeout_ms}ms)"
            )
        latency_stats = LatencyStats.from_samples(latencies)

        # Idle-resume (optional): sleep, then measure the first visible update after a key.
        idle_latency_ms: float | None = None
        if idle_minutes is not None and idle_minutes > 0:
            if idle_keys is None:
                idle_keys = action_keys
            notes_parts.append(f"idle={idle_minutes}min")
            time.sleep(idle_minutes * 60.0)
            idle_latency_ms = _measure_keypress_to_visible_ms(
                h,
                target,
                keys=idle_keys,
                samples=1,
                poll_ms=poll_ms,
                timeout_ms=idle_timeout_ms,
                inter_sample_sleep_ms=0,
            )[0]
            if idle_latency_ms == float(idle_timeout_ms):
                notes_parts.append(f"idle_timeout_hit=1 (cap={idle_timeout_ms}ms)")

        # Persist artifacts.
        _write_json(
            tool_dir / "result.json",
            dataclasses.asdict(
                ToolRunResult(
                    date=_today_utc(),
                    tool=preset.tool_name,
                    version=_tool_version(preset),
                    pane=f"{pane_cols}x{pane_rows}",
                    action=",".join(action_keys),
                    samples=samples,
                    latency=latency_stats,
                    capture_pane_ms=capture_stats,
                    notes="; ".join(notes_parts),
                    idle_minutes=idle_minutes,
                    idle_latency_ms=idle_latency_ms,
                )
            ),
        )
        _write_tsv(tool_dir / "latency_keypress_ms.tsv", "latency_ms", latencies)
        _write_tsv(tool_dir / "capture_pane_ms.tsv", "capture_pane_ms", capture_samples)
        if idle_latency_ms is not None:
            _write_tsv(
                tool_dir / "latency_idle_resume_ms.tsv", "latency_ms", [idle_latency_ms]
            )

        if keep_tmux:
            notes_parts.append(
                f"tmux_keep=1 attach: tmux -L {server_name} attach -t {session}"
            )

        return ToolRunResult(
            date=_today_utc(),
            tool=preset.tool_name,
            version=_tool_version(preset),
            pane=f"{pane_cols}x{pane_rows}",
            action=",".join(action_keys),
            samples=samples,
            latency=latency_stats,
            capture_pane_ms=capture_stats,
            notes="; ".join(notes_parts),
            idle_minutes=idle_minutes,
            idle_latency_ms=idle_latency_ms,
        )
    finally:
        # Avoid leaving stray tmux servers running on failures.
        if not keep_tmux:
            h.kill_server()
            if pid is not None:
                # Some TUIs don't exit on PTY close; explicitly terminate the tool to avoid
                # leaving orphaned competitor processes after tmux server teardown.
                _best_effort_kill_pid(pid, grace_s=2.0)


def _markdown_row_keypress(r: ToolRunResult) -> str:
    notes = r.notes or ""
    return (
        f"| {r.date} | {r.tool} | {r.version} | {r.pane} | {r.action} | {r.samples} | "
        f"{r.latency.p50_ms:.2f} | {r.latency.p95_ms:.2f} | {r.latency.p99_ms:.2f} | {notes} |"
    )


def _markdown_row_idle(r: ToolRunResult) -> str:
    if r.idle_minutes is None or r.idle_latency_ms is None:
        raise ValueError("idle result missing fields")
    notes = r.notes or ""
    # One sample: p50/p95/p99 are equal.
    v = float(r.idle_latency_ms)
    return (
        f"| {r.date} | {r.tool} | {r.version} | {r.pane} | {r.idle_minutes:g} | 1 | "
        f"{v:.2f} | {v:.2f} | {v:.2f} | {notes} |"
    )


def main(argv: list[str]) -> int:
    p = argparse.ArgumentParser()
    p.add_argument(
        "--preset",
        action="append",
        default=[],
        choices=sorted(PRESETS.keys()),
        help="Tool preset to run (repeatable). If omitted, defaults to all presets.",
    )
    p.add_argument("--pane", type=_parse_pane_size, default=(160, 40), help="Pane size WxH")
    p.add_argument(
        "--action-keys",
        type=_parse_keys,
        default=["a"],
        help="Keys for keypress->visible latency (comma-separated tokens for tmux send-keys)",
    )
    p.add_argument("--samples", type=int, default=50, help="Number of keypress samples")
    p.add_argument("--poll-ms", type=int, default=2, help="Polling interval for capture-pane")
    p.add_argument("--timeout-ms", type=int, default=1000, help="Per-sample timeout (keypress)")
    p.add_argument("--startup-wait-s", type=float, default=2.0, help="Wait after launch before measuring")
    p.add_argument(
        "--quiesce-s",
        type=float,
        default=0.5,
        help="Wait for the pane to stay unchanged for this long before measuring (best-effort)",
    )
    p.add_argument(
        "--quiesce-timeout-s",
        type=float,
        default=10.0,
        help="Max time to wait for quiescence before measuring anyway",
    )
    p.add_argument(
        "--inter-sample-sleep-ms",
        type=int,
        default=10,
        help="Sleep between samples to reduce polling interference",
    )
    p.add_argument(
        "--idle-minutes",
        type=float,
        default=None,
        help="If set, also measure the first key after idle for this many minutes",
    )
    p.add_argument(
        "--idle-keys",
        type=_parse_keys,
        default=None,
        help="Keys to send for idle-resume measurement (defaults to --action-keys)",
    )
    p.add_argument(
        "--idle-timeout-ms",
        type=int,
        default=30_000,
        help="Timeout for idle-resume key (ms)",
    )
    p.add_argument(
        "--output-dir",
        type=pathlib.Path,
        default=REPO_ROOT / ".checkpoint" / "logs" / "tmux-latency",
        help="Directory for run artifacts",
    )
    p.add_argument(
        "--keep-tmux",
        action="store_true",
        help="Keep the tmux server alive for debugging (prints attach command)",
    )

    args = p.parse_args(argv)
    (cols, rows) = args.pane
    presets = args.preset or list(PRESETS.keys())

    run_id = f"{_today_utc()}-{int(time.time())}-{os.getpid()}"
    out_dir = args.output_dir / run_id
    out_dir.mkdir(parents=True, exist_ok=True)

    results: list[ToolRunResult] = []
    for preset_id in presets:
        preset = PRESETS[preset_id]
        print(f"[run] {preset.tool_name} ({preset_id}) ...", file=sys.stderr)
        r = run_preset(
            preset,
            pane_cols=cols,
            pane_rows=rows,
            action_keys=args.action_keys,
            samples=args.samples,
            poll_ms=args.poll_ms,
            timeout_ms=args.timeout_ms,
            startup_wait_s=args.startup_wait_s,
            quiesce_s=args.quiesce_s,
            quiesce_timeout_s=args.quiesce_timeout_s,
            inter_sample_sleep_ms=args.inter_sample_sleep_ms,
            idle_minutes=args.idle_minutes,
            idle_keys=args.idle_keys,
            idle_timeout_ms=args.idle_timeout_ms,
            output_dir=out_dir,
            keep_tmux=args.keep_tmux,
        )
        results.append(r)

        print(
            f"  keypress p50={_fmt_ms(r.latency.p50_ms)} "
            f"p95={_fmt_ms(r.latency.p95_ms)} p99={_fmt_ms(r.latency.p99_ms)}",
            file=sys.stderr,
        )
        print(
            f"  capture-pane p50={_fmt_ms(r.capture_pane_ms.p50_ms)} "
            f"p95={_fmt_ms(r.capture_pane_ms.p95_ms)}",
            file=sys.stderr,
        )
        if r.idle_latency_ms is not None:
            print(f"  idle-resume first-key={_fmt_ms(r.idle_latency_ms)}", file=sys.stderr)

    # Emit markdown rows for easy copy/paste into docs.
    print("\n# Keypress -> Visible Update Latency (tmux capture-pane)\n")
    for r in results:
        print(_markdown_row_keypress(r))
    if args.idle_minutes is not None:
        print("\n# Idle-Resume Latency (DS-147 class)\n")
        for r in results:
            if r.idle_latency_ms is None:
                continue
            print(_markdown_row_idle(r))

    _write_json(out_dir / "suite.json", [dataclasses.asdict(r) for r in results])
    print(f"\nArtifacts: {out_dir}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
