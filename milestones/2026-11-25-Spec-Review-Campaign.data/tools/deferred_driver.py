#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Launch the batches of ``batches.tsv`` (make_deferred_batches.py) on fleet hosts and collect reports.

One pass: collect every launched session whose ``report.md`` has appeared on its host
(``collect_report.sh``), then launch pending batches in file order (most severe first) while a host
has room (``fleet-campaign capacity``) and no project already has ``--per-project`` sessions running.
State is ``<root>/driver-state.tsv`` (slug, host, project, batch, status); a restart resumes from it.
Never runs ``ah ask`` and never touches a spec: the sessions it starts do that, under their brief.

Library use: ``pending``, ``choose``. ``--once`` runs one pass, otherwise it loops every ``--every`` s.
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import org_records  # noqa: E402

HERE = Path(__file__).resolve().parent
# bare-001 ran out of memory on 2026-11-30: no campaign sessions there. bare-002 is out since 2026-12-05: every `claude`
# launch there answers "Your organization has disabled Claude subscription access" (93 edit sessions failed in a row).
HOSTS = ["nixos-ci-bare-003"]


COLUMNS = ["slug", "host", "project", "batch", "status"]


def read_state(path: Path, columns: list[str] = COLUMNS) -> list[list[str]]:
    """The driver's session table: an org file (`.org`: one heading per session, fields as properties) or an old TSV."""
    if path.suffix == ".org":
        return org_records.table_read(path, columns, columns[0])
    return [ln.split("\t") for ln in path.read_text().splitlines()] if path.is_file() else []


def write_state(path: Path, rows: list[list[str]], columns: list[str] = COLUMNS) -> None:
    if path.suffix == ".org":
        org_records.table_write(path, columns, rows)
    else:
        path.write_text("".join("\t".join(r) + "\n" for r in rows))


def next_number(state: list[list[str]]) -> int:
    """The largest slug number used so far (slugs look like d082 or d082b). Counting rows instead would
    reuse a number after rows are removed, and a reused slug overwrites that session's host directory."""
    nums = [int(m.group(1)) if (m := re.search(r"(\d+)[a-z]?$", r[0])) else 0 for r in state]
    return max(nums, default=0)


def pending(batches: list[list[str]], state: list[list[str]]) -> list[list[str]]:
    started = {(r[2], r[3]) for r in state}
    return [b for b in batches if (b[0], b[1]) not in started]


def choose(batch: list[str], state: list[list[str]], room: list[str], per_project: int) -> str | None:
    """The host for `batch`, or None: the project is at its limit or no host has room."""
    running = [r for r in state if r[4] == "running"]
    if sum(1 for r in running if r[2] == batch[0]) >= per_project or not room:
        return None
    return min(room, key=lambda h: sum(1 for r in running if r[1] == h))


def has_room(host: str) -> bool:
    out = subprocess.run(["fleet-campaign", "capacity", host], capture_output=True, text=True).stdout
    return "room=yes" in out


def report_ready(host: str, slug: str) -> bool:
    return subprocess.run(["ssh", "-o", "BatchMode=yes", host,
                           f"test -f ~/spec-review-filing/{slug}/report.md"]).returncode == 0


def launch_failed(host: str, slug: str) -> bool:
    """True when the session's window shows a failed launch: `fleet-campaign launch` returns once the tmux window
    exists, so an agent that could not start (the hub refused it, the session name was held, `claude` was
    missing from the host's PATH) leaves a dead shell
    that would otherwise count as running for ever."""
    out = subprocess.run(["ssh", "-o", "BatchMode=yes", host,
                          f"tmux capture-pane -p -t 'confirm-{slug}@spec-review' 2>/dev/null | grep -v '^[[:space:]]*$' | tail -12"],
                         capture_output=True, text=True).stdout
    return any(m in out for m in ("launch failed", "is held by live session", "Agent binary not found",
                                  "has disabled Claude subscription access"))


def run(a) -> None:
    root = a.root
    st_path = root / ("driver-state.org" if (root / "driver-state.org").is_file() or not (root / "driver-state.tsv").is_file() else "driver-state.tsv")
    batches = [ln.split("\t")[:2] for ln in (root / "batches.tsv").read_text().splitlines()]
    n = next_number(read_state(st_path))
    while True:
        state = read_state(st_path)
        for r in state:
            if r[4] == "running" and report_ready(r[1], r[0]):
                subprocess.run([str(HERE / "collect_report.sh"), str(root), r[1], r[0]])
                r[4] = "collected"
        # a session whose launch failed never runs: close its window and put its batch back in the queue
        for r in [r for r in state if r[4] == "running" and launch_failed(r[1], r[0])]:
            subprocess.run(["fleet-campaign", "close", r[1], f"confirm-{r[0]}@spec-review", "--force"])
            state.remove(r)
        write_state(st_path, state)
        room = [h for h in HOSTS if has_room(h)]
        launched = 0
        for b in pending(batches, state):
            host = choose(b, state, room, a.per_project)
            if host is None or launched >= a.burst or sum(r[4] == "running" for r in state) >= a.max_running:
                continue
            n += 1
            slug = f"{a.prefix}{n:03d}"
            # reserve the slug before launching: a stop between the launch and the record must not issue it twice
            state.append([slug, host, b[0], b[1], "running"])
            write_state(st_path, state)
            res = subprocess.run([str(HERE / "launch_filing.sh"), str(root), b[0].replace("/", "__"),
                                  b[1], host, slug, "10"])
            if res.returncode == 0:
                launched += 1
            else:
                state.remove(state[-1])
                write_state(st_path, state)
        if a.once or not (pending(batches, state) or any(r[4] == "running" for r in state)):
            return
        time.sleep(a.every)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True)
    ap.add_argument("--prefix", default="d", help="slug prefix: each round's driver uses its own, so slugs never collide")
    ap.add_argument("--per-project", type=int, default=2)
    ap.add_argument("--burst", type=int, default=3, help="launches per pass")
    ap.add_argument("--max-running", type=int, default=9, help="sessions running at once, all hosts")
    ap.add_argument("--every", type=int, default=180)
    ap.add_argument("--once", action="store_true")
    run(ap.parse_args(argv))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
