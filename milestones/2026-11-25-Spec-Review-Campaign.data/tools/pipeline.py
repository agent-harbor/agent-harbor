#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The spec-review pipeline, closed into a loop.

    operator answer -> edit session -> spec edit -> finding resolved -> bundle ready -> next review

One cycle, in order (each step is idempotent, so a restart resumes):

1. **Ledger.** ``build_ledger.refresh`` re-seeds ``ledgers/finding-states.tsv`` from every round, then every
   ``resolutions.json`` a finished session wrote is applied, oldest file first (``finding_states``).
2. **Jobs.** Finished reconcile and edit sessions are collected (``collect_report.sh``). New work is
   launched while hosts have room and fewer than ``--max-jobs`` run: *reconcile* batches for findings that
   were checked but whose outcome is not recorded, and *edit* batches for operator-answered questions that
   no edit session has taken (``make_job_batches``; the brief says what each session does).
3. **Rounds.** A round whose review driver has stopped is extracted, cut into confirmation batches
   (``make_filing_packages --cap``) and handed to a ``deferred_driver``. A round whose confirmation driver
   has stopped is ``done``.
4. **Next review.** When no round is being reviewed, the bundles that are *ready* (nothing owed, see
   ``finding_states``) and whose spec text changed since they were packed (``changed_since_review``) form the
   next round once there are ``--min-clusters`` of them (or no other work is in flight): the round is built
   clean from the latest text (``make_round4``) and reviewed with the original neutral prompts.

State, as org files with properties: ``<root>/rounds.org`` (name, root, stage: reviewing | confirming | done,
pids) and ``<root>/jobs.org`` (slug, kind, host, dir, status). The pipeline never runs ``ah ask`` itself: the review
driver does, under the approval file; it never approves a spec.

Library use: ``select_next``, ``load_rounds``, ``save_rounds``, ``alive``.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import build_ledger  # noqa: E402
import org_records  # noqa: E402
import deferred_driver as dd  # noqa: E402
import finding_states as fs  # noqa: E402
import make_job_batches as mj  # noqa: E402

DATA = HERE.parent
JOB_COLUMNS = ["slug", "kind", "host", "dir", "status"]
BRIEFS = DATA / "experiment" / "filing-briefs"


def alive(pid: int | None) -> bool:
    if not pid:
        return False
    try:
        # A finished child of this process stays a zombie until it is reaped, and `kill(pid, 0)` succeeds on a
        # zombie: reap it first, so a round whose driver has exited moves on instead of waiting for ever.
        done, _ = os.waitpid(pid, os.WNOHANG)
        if done == pid:
            return False
    except ChildProcessError:
        pass  # not our child (the pipeline was restarted since): the signal check below decides
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    return True


def load_rounds(path: Path) -> list[dict]:
    """The rounds: an org file, one heading per round (name, root, stage, pids as properties)."""
    out = []
    for r in org_records.read_file(path):
        r.pop("heading", None)
        for k in ("review_pid", "confirm_pid"):
            if k in r:
                r[k] = int(r[k]) if r[k].isdigit() else None
        out.append(r)
    return out


def save_rounds(path: Path, rounds: list[dict]) -> None:
    org_records.write_file(path, [{"heading": r["name"], **{k: ("" if v is None else v) for k, v in r.items()}}
                                  for r in rounds])


def qualify_refs(resolutions: list[dict], slug: str) -> list[dict]:
    """An `awaiting-decision` ref that is not a global question id (``Q-123``) is local to its session
    (``new:1``, ``Q1``): prefix it with the session slug so two sessions' ids never collide."""
    out = []
    for r in resolutions:
        r = dict(r)
        ref = str(r.get("ref", ""))
        if r.get("state") == "awaiting-decision" and ref and not re.fullmatch(r"Q-\d+", ref) and "/" not in ref:
            r["ref"] = f"{slug}/{ref}"
        out.append(r)
    return out


def applied_recorded(text: str, entry: str) -> bool:
    """Is this `Applied:` entry already in the question file? Compared on letters and digits only: the repository's
    markdown formatter re-wraps long lines and escapes characters (`*` becomes `\\*`), so any comparison that keeps
    punctuation or whitespace would append the same entry every cycle."""
    squash = lambda t: re.sub(r"[^A-Za-z0-9]+", "", t)  # noqa: E731
    return squash(entry) in squash(text)


def should_restart(restarts: int, stopped_for: float, limit: int = 3, wait: float = 600) -> bool:
    """Relaunch a stopped review driver that left clusters without answers: at most `limit` times, and only after
    it has been stopped for `wait` seconds (a failure that comes from the service's page, not the bundle, is
    often gone a few minutes later). The driver skips clusters that already have answers."""
    return restarts < limit and stopped_for >= wait


def select_next(ready: dict[str, dict], changed: set[str], min_clusters: int, idle: bool) -> list[str]:
    """Names of the bundles for the next review: ready and changed. Fewer than `min_clusters` wait,
    unless `idle` (nothing else is in flight, so waiting would stall the loop)."""
    names = sorted(c for c, v in ready.items() if v["ready"] and c in changed)
    return names if names and (len(names) >= min_clusters or idle) else []


def _run(*cmd: str, **kw) -> subprocess.CompletedProcess:
    return subprocess.run(list(cmd), capture_output=True, text=True, **kw)


class Pipeline:
    def __init__(self, a):
        self.root: Path = a.root
        self.root.mkdir(parents=True, exist_ok=True)
        self.a = a
        self.questions: Path = a.questions
        self.ledger: Path = DATA / "ledgers" / "finding-states"
        self.rounds_path = self.root / "rounds.org"
        self.jobs_path = self.root / "jobs.org"
        self.hostfiles = self.root / "reports" / "hostfiles"

    # --- state -------------------------------------------------------------------------------
    def rounds(self) -> list[dict]:
        return load_rounds(self.rounds_path)

    def order(self) -> list[str]:
        return [r["name"] for r in self.rounds()]

    def jobs(self) -> list[list[str]]:
        return dd.read_state(self.jobs_path, JOB_COLUMNS)

    # --- 1. ledger ---------------------------------------------------------------------------
    def refresh_ledger(self) -> None:
        rs = self.rounds()
        deferred = self.a.deferred
        checks = [Path(r["root"]) / "reports" / "hostfiles" for r in rs] + [deferred / "reports" / "hostfiles",
                                                                             self.hostfiles]
        build_ledger.refresh(self.ledger, [Path(r["root"]) for r in rs], [r["name"] for r in rs], deferred, checks)
        rows = fs.load(self.ledger)
        # the broker may also write `questions/resolutions-*.json` (same format) to settle findings itself, e.g.
        # findings whose quoted text no longer exists at the head of the owning branch
        files = sorted([p for c in checks for p in c.glob("*/resolutions.json")]
                       + list(self.questions.glob("resolutions-*.json")), key=lambda p: p.stat().st_mtime)
        lost = 0
        for p in files:
            try:
                lost += len(fs.ingest(rows, qualify_refs(json.loads(p.read_text(encoding="utf-8")), p.parent.name),
                                      self.order()))
            except (ValueError, KeyError, TypeError):
                lost += 1
        fs.save(self.ledger, rows)
        self.unmatched = lost

    def record_applied(self) -> None:
        """Append each edit session's `applied.tsv` line to the real question file (once), and treat the
        question as taken: a decision that is in the specs is not given to another edit session."""
        taken_p = self.questions / "edit-launches.tsv"
        for tsv in sorted(self.hostfiles.glob("*/applied.tsv")):
            for line in tsv.read_text(encoding="utf-8").splitlines():
                qid, _, rest = line.partition("\t")
                qf = self.questions / f"{qid}.md"
                entry = "Applied: " + rest.replace("\t", " ")
                if qf.is_file() and not applied_recorded(qf.read_text(encoding="utf-8"), entry):
                    with qf.open("a", encoding="utf-8") as fh:
                        fh.write(f"\n{entry}\n")

    # --- 2. jobs -----------------------------------------------------------------------------
    def collect_jobs(self) -> None:
        state = self.jobs()
        for r in state:
            if r[4] == "running" and dd.report_ready(r[2], r[0]):
                _run(str(HERE / "collect_report.sh"), str(self.root), r[2], r[0])
                r[4] = "collected"
        for r in [r for r in state if r[4] == "running" and dd.launch_failed(r[2], r[0])]:
            _run("fleet-campaign", "close", r[2], f"confirm-{r[0]}@spec-review", "--force")
            r[4] = "failed"
            self.release(r)
        dd.write_state(self.jobs_path, state, JOB_COLUMNS)

    def release(self, job: list[str]) -> None:
        """A job that never ran gives back its work: its questions leave the taken list (reconcile findings are
        released by the skip rule, which ignores failed jobs), so the next cycle builds the batch again."""
        decisions = Path(job[3]) / "decisions"
        taken_p = self.questions / "edit-launches.tsv"
        if job[1] == "edit" and decisions.is_dir() and taken_p.is_file():
            ids = {f.stem for f in decisions.glob("Q-*.md")}
            keep = [ln for ln in taken_p.read_text().splitlines() if ln.split("\t")[0] not in ids]
            taken_p.write_text("".join(ln + "\n" for ln in keep))

    def launch(self, kind: str, batch_dir: Path) -> bool:
        state = self.jobs()
        running = [r for r in state if r[4] == "running"]
        if len(running) >= self.a.max_jobs:
            return False
        room = [h for h in dd.HOSTS if dd.has_room(h)]
        host = min(room, key=lambda h: sum(r[2] == h for r in running), default=None)
        if host is None:
            return False
        slug = f"{kind[:2]}{dd.next_number(state) + 1:03d}"
        brief = BRIEFS / ("reconcile.md" if kind == "reconcile" else "apply-decisions.md")
        env = dict(os.environ, BRIEF=str(brief))
        # Reserve the slug before launching: a restart between the launch and the record must not issue it
        # again (a reused slug replaces the running session's host directory).
        state.append([slug, kind, host, str(batch_dir), "running"])
        dd.write_state(self.jobs_path, state, JOB_COLUMNS)
        res = subprocess.run([str(HERE / "launch_filing.sh"), str(self.root), batch_dir.parent.name,
                              batch_dir.name, host, slug, "10"], env=env)
        if res.returncode != 0:
            dd.write_state(self.jobs_path, [r for r in state if r[0] != slug], JOB_COLUMNS)
            return False
        return True

    def launch_work(self) -> None:
        out = self.root / "filing"  # launch_filing.sh reads <root>/filing/<kind>/<batch>
        pending = [r for r in self.jobs() if r[4] == "running"]
        if len(pending) >= self.a.max_jobs:
            return
        rows = fs.load(self.ledger)
        hostfiles = [Path(r["root"]) / "reports" / "hostfiles" for r in self.rounds()] + [
            self.a.deferred / "reports" / "hostfiles", self.hostfiles]
        # findings already given to a reconcile session (running or finished) are not batched again: one that
        # recorded nothing leaves them `checked`, which keeps their bundle blocked and visible rather than looping
        skip: set[tuple[str, str]] = set()
        for r in self.jobs():
            cf = Path(r[3]) / "candidates.json"
            if r[1] == "reconcile" and r[4] != "failed" and cf.is_file():
                skip.update((f["cluster"], f["title"]) for f in json.loads(cf.read_text())["file_first"])
        # edit sessions first: an answered question is the operator's time already spent
        applied = {f.stem for f in self.questions.glob("Q-*.md") if "\nApplied: " in f.read_text(encoding="utf-8")}
        qs = mj.answered(mj.read_index(self.questions / "index.tsv"), (self.questions / "answers-for-sessions.md").read_text(),
                         applied)
        taken_p = self.questions / "edit-launches.tsv"
        taken = {ln.split("\t")[0] for ln in taken_p.read_text().splitlines()} if taken_p.is_file() else set()
        for project, group in mj.edit_groups(qs, taken, self.a.questions_per_batch):
            d = mj.write_edit(out, project, group, self.questions, rows, self.order())
            if self.launch("edit", d):
                with taken_p.open("a") as fh:
                    fh.writelines(f"{q['id']}\t{time.strftime('%Y-%m-%dT%H:%M:%S')}\n" for q in group)
            else:
                shutil.rmtree(d)  # not launched: rebuild it next cycle from fresh state
                return
        for group in mj.reconcile_groups(rows, self.order(), hostfiles, self.a.reports, skip):
            d = mj.write_reconcile(out, group, self.questions)
            if not self.launch("reconcile", d):
                shutil.rmtree(d)
            return  # one reconcile batch per cycle

    # --- 3. rounds ---------------------------------------------------------------------------
    def advance_rounds(self) -> None:
        rs = self.rounds()
        for r in rs:
            root = Path(r["root"])
            if r["stage"] == "reviewing" and not alive(r.get("review_pid")):
                n = len(list((root / "answers").glob("*.md")))
                total = len(set((root / "names.txt").read_text().split()))
                if n < total:
                    stopped_for = time.time() - (root / "driver.log").stat().st_mtime
                    restarts = int(r.get("restarts") or 0)
                    if should_restart(restarts, stopped_for) and (root / "run.sh").is_file():
                        proc = subprocess.Popen(["bash", str(root / "run.sh")],
                                                stdout=open(root / "driver.log", "a"), stderr=subprocess.STDOUT,
                                                start_new_session=True)
                        r.update(review_pid=proc.pid, restarts=restarts + 1)
                        r["note"] = f"review driver restarted ({restarts + 1} of 3) with {n} of {total} answers"
                    elif restarts >= 3:
                        # Out of restarts: say so, and stop starting rounds that would fail the same way. A person
                        # fixes the cause (the review service, an account) and sets this round's STAGE back to
                        # `reviewing` and RESTARTS to 0 in rounds.org; the next cycle resumes it.
                        r["stage"] = "stalled"
                        r["note"] = (f"review stalled with {n} of {total} answers after 3 restarts; "
                                     "set STAGE reviewing and RESTARTS 0 here once the cause is fixed")
                    else:
                        r["note"] = f"review driver stopped with {n} of {total} answers"
                    continue
                _run("python3", "-I", str(HERE / "extract_findings.py"), "--root", str(root))
                _run("python3", "-I", str(HERE / "make_filing_packages.py"), "--root", str(root), "--table",
                     str(root / "table.json"), "--min-clusters", "1", "--cap", "30", "--final")
                batches = sorted(p for p in (root / "filing").glob("*/batch-*"))
                (root / "batches.tsv").write_text("".join(f"{p.parent.name.replace('__', '/')}\t{p.name}\n" for p in batches))
                proc = subprocess.Popen(["python3", str(HERE / "deferred_driver.py"), "--root", str(root),
                                         "--max-running", str(self.a.confirm_running), "--prefix", f"{r['name']}d"],
                                        stdout=open(root / "driver-confirm.log", "a"), stderr=subprocess.STDOUT,
                                        start_new_session=True)
                r.update(stage="confirming", confirm_pid=proc.pid, note="")
            elif r["stage"] == "confirming" and not alive(r.get("confirm_pid")):
                r["stage"] = "done"
        save_rounds(self.rounds_path, rs)

    # --- 4. next review ----------------------------------------------------------------------
    def next_review(self) -> str:
        rs = self.rounds()
        if any(r["stage"] == "stalled" for r in rs):
            return "review stalled: waiting for a person to fix the review service (see rounds.org)"
        if any(r["stage"] == "reviewing" for r in rs):
            return "a review is running"
        changed: set[str] = set()
        rows = fs.load(self.ledger)
        newest = fs.latest_round(rows, self.order())
        current = set(newest.values())  # only a cluster's newest round says whether its text changed since
        for r in rs:
            root = Path(r["root"])
            if r["name"] in current and (root / "bundles").is_dir():
                cj = root / "changed.json"
                if not cj.is_file() or time.time() - cj.stat().st_mtime > self.a.changed_every:
                    _run("python3", "-I", str(HERE / "changed_since_review.py"), "--root", str(root))
                if (root / "changed.json").is_file():
                    for c in json.loads((root / "changed.json").read_text()):
                        if newest.get(c) == r["name"]:
                            changed.add(c)
        ready = fs.readiness(rows, self.order(), self.a.bound)
        busy = any(r[4] == "running" for r in self.jobs()) or any(r["stage"] != "done" for r in rs)
        names = select_next(ready, changed, self.a.min_clusters, idle=not busy)
        if not names:
            return f"no next review: {sum(v['ready'] for v in ready.values())} ready, {len(changed)} changed"
        name = f"r{len(rs) + 1}"
        root = Path(self.a.run_prefix + name)
        root.mkdir(parents=True, exist_ok=True)
        (root / "only.txt").write_text("\n".join(names) + "\n")
        res = _run("python3", "-I", str(HERE / "make_round4.py"), *sum((["--round", r["root"]] for r in rs), []),
                   "--out", str(root), "--only", str(root / "only.txt"))
        if res.returncode != 0:
            return "round build failed: " + res.stderr[-200:]
        script = root / "run.sh"
        script.write_text(self.a.run_template.read_text().replace("{{ROOT}}", str(root)))
        script.chmod(0o755)
        proc = subprocess.Popen(["bash", str(script)], stdout=open(root / "driver.log", "w"), stderr=subprocess.STDOUT,
                                start_new_session=True)
        rs.append({"name": name, "root": str(root), "stage": "reviewing", "review_pid": proc.pid})
        save_rounds(self.rounds_path, rs)
        return f"round {name} started with {len(names)} bundles"

    # --- cycle -------------------------------------------------------------------------------
    def cycle(self) -> str:
        self.refresh_ledger()
        self.collect_jobs()
        self.record_applied()
        self.launch_work()
        self.advance_rounds()
        verdict = self.next_review()
        rows = fs.load(self.ledger)
        st = fs.readiness(rows, self.order(), self.a.bound)
        counts: dict[str, int] = {}
        for v in st.values():
            for s, n in v["counts"].items():
                counts[s] = counts.get(s, 0) + n
        jobs = [r for r in self.jobs() if r[4] == "running"]
        return (f"{time.strftime('%H:%M')} bundles ready {sum(v['ready'] for v in st.values())}/{len(st)}; "
                f"findings {counts}; jobs running {len(jobs)}; unmatched resolutions {getattr(self, 'unmatched', 0)}; {verdict}")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True, help="the pipeline's own directory")
    ap.add_argument("--questions", type=Path, default=DATA / "questions")
    ap.add_argument("--deferred", type=Path, default=Path.home() / "spec-review-run-deferred")
    ap.add_argument("--run-prefix", default=str(Path.home() / "spec-review-run-"))
    ap.add_argument("--run-template", type=Path, default=DATA / "tools" / "run_round_template.sh")
    ap.add_argument("--bound", type=int, default=10)
    ap.add_argument("--min-clusters", type=int, default=8)
    ap.add_argument("--max-jobs", type=int, default=3)
    ap.add_argument("--confirm-running", type=int, default=3)
    ap.add_argument("--reports", type=int, default=4, help="reports per reconcile batch")
    ap.add_argument("--questions-per-batch", type=int, default=6)
    ap.add_argument("--changed-every", type=int, default=1800, help="seconds between mirror refreshes")
    ap.add_argument("--every", type=int, default=300)
    ap.add_argument("--once", action="store_true")
    a = ap.parse_args(argv)
    p = Pipeline(a)
    while True:
        print(p.cycle(), flush=True)
        if a.once:
            return 0
        time.sleep(a.every)


if __name__ == "__main__":
    raise SystemExit(main())
