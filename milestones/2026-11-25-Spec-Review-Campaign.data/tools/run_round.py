#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Run one round of first-round reviews: one packed-file `ah ask --deep-think` per cluster.

Operator rule S7 (decisions.md): only ``--deep-think`` (alias ``--pro``) reviews are reliable, so
``assert_modality`` refuses any argv that lacks it or carries ``--instant``, ``--think``,
``--xthink`` or ``--deep-research``. Every attempt is one line of ``submission-log.tsv``; an
interrupted run resumes by skipping clusters whose saved answer is long enough.

One worker per browser profile (one ChatGPT account each) takes clusters from a shared queue, so
accounts run in parallel and a provider limit stops only that account's worker. A profile that
fails twice in a row is paused and reported; its cluster goes back to the queue.

The submission approval guard of ``run_cell.py`` applies here too: ``SUBMISSIONS-APPROVED`` must
exist (see ``RUN-CELL.md``); its ``budget`` is a cumulative cap over the log.

Library use: ``build_argv``, ``assert_modality``, ``classify`` and ``Round`` are importable; the
module has no global state and raises instead of exiting.
"""
from __future__ import annotations

import argparse
import os
import subprocess
import sys
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path

MIN_ANSWER_CHARS = 400  # the monitor's rule: a shorter answer counts as no answer
WEAKER_FLAGS = ("--instant", "--think", "--xthink", "--deep-research")
LOG_HEADER = "ts\tcluster\tprofile\tattempt\tmodality\texit\tchars\tverdict\tseconds\tcommand\n"
# Phrases that mean "this account cannot answer now"; matched case-insensitively against the
# answer and the -v log. The real wording is unknown until a limit is hit (friction log), so an
# unmatched failure is recorded as failed:unknown and still pauses the worker after two in a row.
LIMIT_WORDS = ("usage limit", "reached the limit", "limit reached", "too many requests")
LOGIN_WORDS = ("log in", "sign in", "not logged in", "login required")


class RoundError(Exception):
    """Refusal to run (missing approval, weaker modality, bad input)."""


def build_argv(ah: str, profile: str, prompt: Path, bundles: Path | list[Path], *, timeout: int,
               incognito: bool, service: str = "chatgpt") -> list[str]:
    """The exact `ah ask` command for one review. The pack files go first (one `-f` each, in
    the order given; a cluster that spans repositories has one pack per checkout) and the prompt
    last, so the adapter's split of instruction from payload (text after the last `---`) sees
    the prompt."""
    files = [bundles] if isinstance(bundles, Path) else list(bundles)
    argv = [ah, "ask", "--service", service, "--deep-think", "--browser-profile", profile,
            f"--incognito={'true' if incognito else 'false'}", "--timeout", str(timeout),
            "--non-interactive", "-v", "--prompt-file", str(prompt)]
    for f in files:
        argv += ["-f", str(f)]
    assert_modality(argv)
    return argv


def assert_modality(argv: list[str]) -> None:
    if "--deep-think" not in argv and "--pro" not in argv:
        raise RoundError("refused: only --deep-think/--pro reviews are allowed (S7)")
    bad = [a for a in argv if a in WEAKER_FLAGS]
    if bad:
        raise RoundError(f"refused: weaker modality flag {bad[0]} (S7)")


def classify(exit_code: int, answer: str, log: str) -> str:
    """ok, or failed:<why>. Only `ok` counts as an answer."""
    low = (answer + "\n" + log).lower()
    if exit_code == 0 and len(answer.strip()) >= MIN_ANSWER_CHARS:
        return "ok"
    if any(w in low for w in LIMIT_WORDS):
        return "failed:limit"
    if any(w in low for w in LOGIN_WORDS):
        return "failed:login"
    if exit_code == 0:
        return "failed:short"
    return "failed:unknown"


def approval_budget(approved: Path) -> int:
    """The `budget:` of SUBMISSIONS-APPROVED; refuses when the file or a valid budget is missing."""
    if not approved.is_file():
        raise RoundError(f"refused: {approved} does not exist (operator approval required)")
    fields = {}
    for line in approved.read_text(encoding="utf-8").splitlines():
        k, sep, v = line.partition(":")
        if sep and not line.lstrip().startswith("#"):
            fields[k.strip().lower()] = v.strip()
    if not fields.get("approved-by") or not fields.get("date"):
        raise RoundError("refused: SUBMISSIONS-APPROVED needs approved-by and date")
    try:
        budget = int(fields.get("budget", ""))
    except ValueError:
        raise RoundError("refused: SUBMISSIONS-APPROVED budget is not an integer") from None
    if budget < 1:
        raise RoundError("refused: SUBMISSIONS-APPROVED budget must be at least 1")
    return budget


@dataclass
class Round:
    root: Path                      # holds bundles/, prompts/, answers/, submission-log.tsv
    ah: str
    profiles: list[str]
    clusters: list[str]
    approved: Path
    timeout: int = 3600
    incognito: bool = True
    max_attempts: int = 3          # the first try and up to two retries
    grace: int = 300                # wall-clock seconds beyond --timeout before ah is killed
    workers_per_profile: int = 1    # concurrent reviews per browser profile (operator: fine)
    _lock: threading.Lock = field(default_factory=threading.Lock, repr=False)

    def answer_path(self, cluster: str) -> Path:
        return self.root / "answers" / f"{cluster}.md"

    def done(self, cluster: str) -> bool:
        p = self.answer_path(cluster)
        return p.is_file() and len(p.read_text(encoding="utf-8").strip()) >= MIN_ANSWER_CHARS

    def spent(self) -> int:
        log = self.root / "submission-log.tsv"
        if not log.is_file():
            return 0
        return max(0, len(log.read_text(encoding="utf-8").splitlines()) - 1)

    def log_line(self, fields: list[str]) -> None:
        log = self.root / "submission-log.tsv"
        with self._lock:
            if not log.is_file():
                log.write_text(LOG_HEADER, encoding="utf-8")
            with log.open("a", encoding="utf-8") as fh:
                fh.write("\t".join(f.replace("\t", " ").replace("\n", " ") for f in fields) + "\n")

    def claim_path(self, cluster: str) -> Path:
        return self.root / "answers" / ".claims" / cluster

    def claim(self, cluster: str) -> bool:
        """Take the cluster for this run. A claim file is created exclusively, so several drivers
        (or workers) on one root never start the same review. A claim older than one review's
        wall clock belongs to a dead driver and is taken over."""
        path = self.claim_path(cluster)
        path.parent.mkdir(parents=True, exist_ok=True)
        ttl = self.timeout + self.grace + 60
        for _ in range(2):
            try:
                with path.open("x", encoding="utf-8") as fh:
                    fh.write(f"{os.getpid()} {time.strftime('%Y-%m-%dT%H:%M:%S')}\n")
                return True
            except FileExistsError:
                try:
                    if time.time() - path.stat().st_mtime <= ttl:
                        return False
                    path.unlink()  # stale: its driver is gone
                except FileNotFoundError:
                    pass  # released between the two calls: try again
        return False

    def release(self, cluster: str) -> None:
        self.claim_path(cluster).unlink(missing_ok=True)

    def pack_files(self, cluster: str) -> list[Path]:
        """Every pack file of the cluster, sorted: one per checkout the cluster draws from."""
        d = self.root / "bundles" / cluster / "packed"
        return sorted(d.glob("*.md")) if d.is_dir() else []

    def run_one(self, cluster: str, profile: str, attempt: int) -> str:
        c = self.root
        (c / "answers" / "raw").mkdir(parents=True, exist_ok=True)
        packs = self.pack_files(cluster)
        if not packs:  # nothing to review: say so, spend no submission, do not start ah
            self.log_line([time.strftime("%Y-%m-%dT%H:%M:%S"), cluster, profile, str(attempt),
                           "deep-think", "-", "0", "failed:no-pack", "0", "(not run)"])
            return "failed:no-pack"
        argv = build_argv(self.ah, profile, c / "prompts" / cluster / "P.txt", packs,
                          timeout=self.timeout, incognito=self.incognito)
        t0 = time.time()
        # `ah ask --timeout` does not bound a review that is blocked outside the page, such as a
        # macOS Keychain prompt (observed 2026-11-28: three reviews ran past their limit), so
        # the driver enforces its own wall-clock limit and kills the process.
        try:
            # AH_ASK_CWD: `ah` loads the Electron app of the checkout it runs from; a directory whose
            # `electron-app/` has no build makes it fall back to the installed, older app.
            proc = subprocess.run(argv, capture_output=True, text=True, check=False,
                                  timeout=self.timeout + self.grace, cwd=os.environ.get("AH_ASK_CWD") or None)
            out, err, code, timed_out = proc.stdout, proc.stderr, proc.returncode, False
        except subprocess.TimeoutExpired as exc:
            def text(b):
                return b.decode("utf-8", "replace") if isinstance(b, bytes) else (b or "")
            out, err, code, timed_out = text(exc.stdout), text(exc.stderr), -9, True
        (c / "answers" / "raw" / f"{cluster}.attempt{attempt}.ahlog").write_text(
            err, encoding="utf-8")
        verdict = "failed:timeout" if timed_out else classify(code, out, err)
        proc = subprocess.CompletedProcess(argv, code, out, err)
        if verdict == "ok":
            self.answer_path(cluster).write_text(proc.stdout, encoding="utf-8")
        else:  # keep what came back for the friction log, never as the answer
            (c / "answers" / "raw" / f"{cluster}.attempt{attempt}.out").write_text(
                proc.stdout, encoding="utf-8")
        self.log_line([time.strftime("%Y-%m-%dT%H:%M:%S"), cluster, profile, str(attempt),
                       "deep-think", str(proc.returncode), str(len(proc.stdout.strip())), verdict,
                       f"{time.time() - t0:.0f}", " ".join(argv)])
        return verdict

    def run(self, log=print) -> dict[str, str]:
        """Run every unfinished cluster with ``workers_per_profile`` workers per profile.

        A failed attempt is retried (up to ``max_attempts``) on a DIFFERENT profile, so one bad
        account cannot spend a cluster's retries. A profile is paused, for all of its workers,
        after two failures in a row or at once after a timeout (it is stuck, not slow). A worker
        waits while any attempt is running, because that attempt may requeue work for it, and
        leaves when nothing it may take remains or its profile is paused. Clusters another driver
        has claimed are skipped."""
        budget = approval_budget(self.approved)
        cond = threading.Condition()
        items = [(cl, 1, frozenset()) for cl in self.clusters if not self.done(cl)]
        running = 0
        result: dict[str, str] = {}
        streaks: dict[str, int] = {p: 0 for p in self.profiles}
        paused: set[str] = set()

        def take(profile: str):
            for i, (cl, attempt, banned) in enumerate(items):
                if profile not in banned:
                    return items.pop(i)
            return None

        def worker(profile: str) -> None:
            nonlocal running
            while True:
                with cond:
                    if profile in paused:
                        return
                    job = take(profile)
                    while job is None and running > 0:
                        cond.wait(timeout=1.0)  # a running attempt may still requeue work
                        if profile in paused:
                            return
                        job = take(profile)
                    if job is None:
                        return
                    cl, attempt, banned = job
                    if self.done(cl) or not self.claim(cl):
                        continue  # finished or being run by another driver
                    if self.spent() >= budget:
                        log(f"budget {budget} reached; stopping {profile}")
                        self.release(cl)
                        return
                    running += 1
                try:
                    verdict = self.run_one(cl, profile, attempt)
                except RoundError:
                    raise
                except Exception as exc:  # a crashed attempt is a failed attempt, not a dead round
                    verdict = f"failed:exception:{type(exc).__name__}"
                with cond:
                    running -= 1
                    result[cl] = verdict
                    if verdict != "ok":
                        self.release(cl)
                    if verdict in ("ok", "failed:no-pack"):  # a missing pack says nothing of the profile
                        streaks[profile] = 0
                    else:
                        streaks[profile] = 2 if verdict == "failed:timeout" else streaks[profile] + 1
                        if streaks[profile] >= 2 and profile not in paused:
                            paused.add(profile)
                            log(f"profile {profile} paused after {streaks[profile]} failures")
                    if (verdict not in ("ok", "failed:no-pack")  # no-pack: no retry can fix it
                            and attempt < self.max_attempts):
                        items.append((cl, attempt + 1, banned | {profile}))
                    cond.notify_all()
                log(f"{cl} [{profile}] attempt {attempt}: {verdict}")

        threads = [threading.Thread(target=worker, args=(p,), daemon=True)
                   for p in self.profiles for _ in range(max(1, self.workers_per_profile))]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        return result


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", type=Path, required=True)
    ap.add_argument("--ah", default="ah")
    ap.add_argument("--profile", action="append", required=True, help="repeat: one worker each")
    ap.add_argument("--approved", type=Path, required=True)
    ap.add_argument("--cluster", action="append", help="default: every cluster in bundles/")
    ap.add_argument("--timeout", type=int, default=3600)
    ap.add_argument("--workers-per-profile", type=int, default=1,
                    help="concurrent reviews per browser profile (default 1)")
    ap.add_argument("--no-incognito", action="store_true")
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args(argv)
    clusters = a.cluster or sorted(p.name for p in (a.root / "bundles").iterdir() if p.is_dir())
    r = Round(a.root, a.ah, a.profile, clusters, a.approved, a.timeout, not a.no_incognito,
              workers_per_profile=a.workers_per_profile)
    try:
        if a.dry_run:
            approval_budget(a.approved)
            todo = [c for c in clusters if not r.done(c)]
            for c in todo[:3]:
                print(" ".join(build_argv(a.ah, a.profile[0], a.root / "prompts" / c / "P.txt",
                                          r.pack_files(c) or [Path("<no pack>")],
                                          timeout=a.timeout, incognito=not a.no_incognito)))
            print(f"{len(todo)} of {len(clusters)} clusters to run, {len(a.profile)} workers")
            return 0
        res = r.run()
    except RoundError as exc:
        print(exc, file=sys.stderr)
        return 2
    bad = {c: v for c, v in res.items() if v != "ok"}
    print(f"{sum(v == 'ok' for v in res.values())} ok, {len(bad)} not ok: {bad}")
    return 0 if not bad else 1


if __name__ == "__main__":
    raise SystemExit(main())
