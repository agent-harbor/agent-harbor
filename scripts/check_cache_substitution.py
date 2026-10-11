#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Judge a `repro build` report: did a build of what the cache holds execute nothing?

This is the verdict half of the cache-substitution CI check
(`milestones/Reprobuild-Dev-Environment.milestones.org`, M8, verification
`ci_cache_substitution_executes_nothing`). The CI job builds a from-source
package on a runner whose store and action cache are empty, with
`REPRO_PORTABLE_CACHE=1`, and hands the report written by
`repro build --measure=trace --write-report=<file>` to this script.

It reads the report repro already writes rather than a format of its own:

* `actions[]` -- one result per build-graph action: `id`, `status`
  (`asCacheHit`, `asUpToDate`, `asSucceeded`, ...), `launched`,
  `cacheDecision`;
* `trace[]` -- `{actionId, event, detail}`; the portable plane's events say
  why an action was or was not served (`portable-resolved`, `portable-miss`
  with `weak=<hex>`, `portable-record-refused`, `portable-restore-failed`,
  `portable-unresolved`, `portable-lookup-failed`), whether an executed
  action's result could be shared at all (`portable-fingerprint-unavailable`,
  `portable-memo-host-bound`, `cache-skip-ineligible` with its
  `determinism-probe-*` outcome), and what the run published
  (`portable-memo-published`, `portable-memo-publish-failed`);
* `providerCompileActions[]` -- the recipe's provider compile. It is reported
  but not judged: it is the build's planning step, not a build-graph action,
  and its cache entry is keyed on absolute paths, so a fresh runner always
  compiles it.

PASS iff every build action was served (not launched, status `asCacheHit` or
`asUpToDate`). On a failure the output names every executed action with the
portable trace's reason, so a reader can tell "not published yet" from "two
hosts disagree on a key", and says whether THIS run published what it built --
which is what makes a re-run the expected next step (M8, "Decided 2026-10-10:
CI publishes what it built").

An action refused for unblessed entropy is the one failure this run's own
publication cannot heal: the determinism probe admits it only on a second
build in the same store. `--outputs` reports how many such candidates there
are (`probe-candidates=N`) so the CI job can run that second build after the
verdict is recorded.

Exit status: 0 PASS, 1 FAIL, 2 the report cannot be judged.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from dataclasses import dataclass, field
from pathlib import Path

MILESTONE = "milestones/Reprobuild-Dev-Environment.milestones.org"
TRIAGE_SECTION = 'M8, "Expected failures, and why they self-heal"'

SERVED_STATUSES = frozenset({"asCacheHit", "asUpToDate"})
EXECUTED_STATUS = "asSucceeded"

# Pre-pass (lookup) events. The LAST one recorded for an action is the
# lookup's outcome -- except that a failed query is followed by
# `portable-miss` (the engine treats it as no hit), so it is kept apart.
LOOKUP_FAILED_EVENT = "portable-lookup-failed"
# Likewise a failed restore is followed by `portable-unresolved`, and only the
# former says why ("no outputs published for this record", a digest mismatch).
RESTORE_FAILED_EVENT = "portable-restore-failed"
LOOKUP_EVENTS = (
    "portable-miss",
    "portable-record-refused",
    "portable-resolved",
    "portable-unresolved",
)
# Events recorded after an action executed: whether its result can be shared,
# and whether this run published it.
UNSHAREABLE_EVENTS = ("portable-fingerprint-unavailable", "portable-memo-host-bound")
# The engine refused to cache the result on this run, so it recorded and
# published nothing for it (`traceCacheIneligibility`).
INELIGIBLE_EVENTS = ("cache-skip-ineligible", "cache-skip-monitor-loss")
# An action refused only for unblessed entropy is admitted by a later run with
# byte-identical inputs and outputs IN THE SAME STORE (the determinism probe).
PROBE_PREFIX = "determinism-probe-"
PUBLISHED_EVENT = "portable-memo-published"
PUBLISH_FAILED_EVENT = "portable-memo-publish-failed"

# Why an executed action was not served, from most to least actionable.
UNSHAREABLE = "unshareable"
INELIGIBLE = "ineligible"
REFUSED = "refused"
RESTORE_FAILED = "restore-failed"
LOOKUP_FAILED = "lookup-failed"
MISS = "miss"
CASCADE = "cascade"
NOT_LOOKED_UP = "not-looked-up"
NO_TRACE = "no-trace"

EXPLANATIONS = {
    UNSHAREABLE: (
        "this action's result cannot be shared between hosts at all, so no "
        "publication will ever serve it. Not a self-healing failure: fix the "
        "recipe or the engine."
    ),
    INELIGIBLE: (
        "the engine would not cache this action's result on this run, so it "
        "recorded and published nothing for it. For unblessed entropy the "
        "determinism probe admits the action on a LATER build with the same "
        "inputs in the SAME store, if its outputs repeat byte for byte; a "
        "clean store's first build never can. So publishing from this build "
        "does not heal it: a second build in the same store does (the CI job "
        "runs one after recording this verdict, when it can publish), or a "
        "publisher with a persistent store, or blessing the entropy source. A "
        "probe mismatch means the action is nondeterministic and never heals."
    ),
    REFUSED: (
        "a record exists under this action's key but names other outputs than "
        "this host's action declares: the publisher and this host disagree "
        "about what the action is. A defect, not a missing publication."
    ),
    RESTORE_FAILED: (
        "a record was found but its outputs could not be put in place (an "
        "outputs entry missing, or bytes that did not match the record). A "
        "release-scope cache publishes outputs only for an action that is a "
        "package's public output, so an intermediate action's record can be "
        "served only while nothing after it has to execute: look first at the "
        "downstream action that missed."
    ),
    LOOKUP_FAILED: (
        "the shared cache could not be queried (unreachable endpoint, or an "
        "untrusted or malformed entry): an infrastructure problem, not a key."
    ),
    MISS: (
        "no record under this key. Either nothing has been published at this "
        "key yet (expected after a recipe, pin, toolchain or engine change), "
        "or this host derives a different key than the publisher did. Compare "
        "the weak fingerprint with the publisher's trace for the same action; "
        "if a re-run of the same commit misses at the same weak fingerprint "
        "after this run published it, the hosts disagree on the strong key."
    ),
    CASCADE: (
        "resolved, then dropped because an action it depends on executed "
        "instead. Look at the upstream action's reason."
    ),
    NOT_LOOKED_UP: (
        "never looked up: the pre-pass only looks up an action whose inputs "
        "are all resolved, so an upstream action missed (or this action is "
        "not cacheable). Look at the upstream actions' reasons."
    ),
    NO_TRACE: (
        "the report carries no trace, so the reason is unknown: run the build "
        "with --measure=trace."
    ),
}


class ReportError(Exception):
    """The report is missing, unreadable, or not a repro build report."""


@dataclass
class TraceEvent:
    event: str
    detail: str


@dataclass
class ActionVerdict:
    id: str
    status: str
    launched: bool
    cache_decision: str
    lookup: TraceEvent | None = None
    lookup_failed: TraceEvent | None = None
    restore_failed: TraceEvent | None = None
    unshareable: TraceEvent | None = None
    ineligible: TraceEvent | None = None
    probe: TraceEvent | None = None
    published: TraceEvent | None = None
    publish_failed: TraceEvent | None = None
    category: str = ""

    @property
    def served(self) -> bool:
        return (not self.launched) and self.status in SERVED_STATUSES

    @property
    def executed(self) -> bool:
        """Ran here, and ran to success."""
        return self.status == EXECUTED_STATUS or (self.launched and self.status in SERVED_STATUSES)

    @property
    def incomplete(self) -> bool:
        """Neither served nor run to success: failed, blocked, still pending."""
        return not self.served and not self.executed


@dataclass
class Verdict:
    actions: list[ActionVerdict]
    provider_compiles_launched: int
    portable_events_seen: bool
    trace_present: bool
    published: list[tuple[str, str]] = field(default_factory=list)
    publish_failures: list[tuple[str, str]] = field(default_factory=list)

    @property
    def executed(self) -> list[ActionVerdict]:
        return [a for a in self.actions if a.executed]

    @property
    def incomplete(self) -> list[ActionVerdict]:
        """Actions that neither were served nor ran to success."""
        return [a for a in self.actions if a.incomplete]

    @property
    def passed(self) -> bool:
        return bool(self.actions) and not self.executed and not self.incomplete

    @property
    def probe_candidates(self) -> list[ActionVerdict]:
        """Executed actions a second build in the same store could admit."""
        return [
            a
            for a in self.executed
            if a.category == INELIGIBLE
            and a.probe is not None
            and a.probe.event == "determinism-probe-candidate"
        ]


def load_report(path: Path) -> dict:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as err:
        raise ReportError(f"cannot read build report {path}: {err}") from err
    try:
        report = json.loads(text)
    except json.JSONDecodeError as err:
        raise ReportError(f"{path} is not JSON: {err}") from err
    if not isinstance(report, dict) or not isinstance(report.get("actions"), list):
        raise ReportError(
            f"{path} is not a repro build report (no top-level `actions` array); "
            "write it with `repro build --write-report=<file>`"
        )
    return report


def categorize(action: ActionVerdict, trace_present: bool) -> str:
    if action.unshareable is not None:
        return UNSHAREABLE
    if action.ineligible is not None:
        return INELIGIBLE
    if not trace_present:
        return NO_TRACE
    lookup = action.lookup
    if action.lookup_failed is not None and (lookup is None or lookup.event == "portable-miss"):
        return LOOKUP_FAILED
    if lookup is None:
        return NOT_LOOKED_UP
    if lookup.event == "portable-record-refused":
        return REFUSED
    if action.restore_failed is not None:
        return RESTORE_FAILED
    if lookup.event == "portable-unresolved":
        # "its outputs cannot be put in place" follows a restore failure on
        # this action; anything else is an upstream action taking it down.
        if "cannot be put in place" in lookup.detail:
            return RESTORE_FAILED
        return CASCADE
    if lookup.event == "portable-miss":
        return MISS
    # `portable-resolved` and still executed: dropped without an explanatory
    # event. Treat it like a cascade; the upstream reasons are listed too.
    return CASCADE


def judge(report: dict) -> Verdict:
    actions: list[ActionVerdict] = []
    by_id: dict[str, ActionVerdict] = {}
    for raw in report["actions"]:
        if not isinstance(raw, dict):
            raise ReportError("an `actions` entry is not an object")
        verdict = ActionVerdict(
            id=str(raw.get("id", "")),
            status=str(raw.get("status", "")),
            launched=bool(raw.get("launched", False)),
            cache_decision=str(raw.get("cacheDecision", "")),
        )
        actions.append(verdict)
        by_id[verdict.id] = verdict

    trace = report.get("trace") or []
    if not isinstance(trace, list):
        raise ReportError("`trace` is not an array")
    portable_seen = False
    published: list[tuple[str, str]] = []
    publish_failures: list[tuple[str, str]] = []
    for raw in trace:
        if not isinstance(raw, dict):
            continue
        event = str(raw.get("event", ""))
        detail = str(raw.get("detail", ""))
        action_id = str(raw.get("actionId", ""))
        if event.startswith("portable-"):
            portable_seen = True
        if event == PUBLISHED_EVENT:
            published.append((action_id, detail))
        elif event == PUBLISH_FAILED_EVENT:
            publish_failures.append((action_id, detail))
        action = by_id.get(action_id)
        if action is None:
            continue
        if event in LOOKUP_EVENTS:
            action.lookup = TraceEvent(event, detail)
        elif event == LOOKUP_FAILED_EVENT:
            action.lookup_failed = TraceEvent(event, detail)
        elif event == RESTORE_FAILED_EVENT:
            action.restore_failed = TraceEvent(event, detail)
        elif event in UNSHAREABLE_EVENTS and action.unshareable is None:
            action.unshareable = TraceEvent(event, detail)
        elif event in INELIGIBLE_EVENTS and action.ineligible is None:
            action.ineligible = TraceEvent(event, detail)
        elif event.startswith(PROBE_PREFIX):
            action.probe = TraceEvent(event, detail)
        elif event == PUBLISHED_EVENT:
            action.published = TraceEvent(event, detail)
        elif event == PUBLISH_FAILED_EVENT:
            action.publish_failed = TraceEvent(event, detail)

    provider_compiles = report.get("providerCompileActions") or []
    provider_launched = sum(
        1 for item in provider_compiles if isinstance(item, dict) and item.get("launched")
    )

    result = Verdict(
        actions=actions,
        provider_compiles_launched=provider_launched,
        portable_events_seen=portable_seen,
        trace_present=bool(trace),
        published=published,
        publish_failures=publish_failures,
    )
    for action in result.executed:
        action.category = categorize(action, result.trace_present)
    return result


NOT_HEALED_BY_PUBLICATION = (UNSHAREABLE, INELIGIBLE)


def _publication_sentence(verdict: Verdict, publisher: str) -> str:
    count = len(verdict.published)
    if count:
        blocked = [a for a in verdict.executed if a.category in NOT_HEALED_BY_PUBLICATION]
        unpublished = [
            a
            for a in verdict.executed
            if a.published is None and a.category not in NOT_HEALED_BY_PUBLICATION
        ]
        if unpublished:
            return (
                f"This run PUBLISHED {count} record(s), but {len(unpublished)} executed "
                "action(s) whose results could be shared were not published (marked "
                "below), so a re-run can heal only part of this failure."
            )
        if blocked:
            return (
                f"This run PUBLISHED {count} record(s) for what it had to build, but "
                "a re-run will still execute the action(s) below that no publication "
                "from this job can serve."
            )
        return (
            f"This run PUBLISHED {count} record(s) for what it had to build, so "
            "re-running this job is the expected next step: the next run should "
            "find them and pass."
        )
    if verdict.publish_failures:
        return (
            f"This run tried to publish what it built and {len(verdict.publish_failures)} "
            "publication(s) failed (reasons below), so a re-run will fail the same "
            "way until a publisher builds this revision."
        )
    if publisher == "absent":
        why = "publishing is not configured for this job (no publishing key)"
    elif publisher == "configured":
        why = (
            "a publishing key was configured, but the engine published nothing "
            "(a repro without the portable memo plane, or every record was "
            "already marked published in this store)"
        )
    else:
        why = "no publication appears in the trace"
    return (
        f"This run published NOTHING: {why}. A re-run will fail the same way "
        "until a publisher builds this revision."
    )


def render(verdict: Verdict, publisher: str = "unknown") -> str:
    lines: list[str] = []
    total = len(verdict.actions)
    served = sum(1 for a in verdict.actions if a.served)
    hits = sum(1 for a in verdict.actions if a.served and a.status == "asCacheHit")
    if verdict.provider_compiles_launched:
        provider_note = (
            f"(The recipe's provider compile ran {verdict.provider_compiles_launched} "
            "time(s); it plans the build and is not one of the actions judged here.)"
        )
    else:
        provider_note = ""

    if not verdict.actions:
        lines.append(
            "cache-substitution check: FAIL -- the report lists no build actions, "
            "so it cannot show that anything was served. Did the target resolve?"
        )
        return "\n".join(lines)

    if verdict.passed:
        lines.append(
            f"cache-substitution check: PASS -- all {total} build action(s) were "
            f"served ({hits} from the cache, {served - hits} already up to date); "
            "nothing executed."
        )
        if provider_note:
            lines.append(provider_note)
        return "\n".join(lines)

    executed = verdict.executed
    incomplete = verdict.incomplete
    if incomplete:
        lines.append(
            f"cache-substitution check: FAIL -- the build did not complete: "
            f"{len(incomplete)} of {total} action(s) failed or were blocked, so "
            "this is a build failure before it is a cache verdict:"
        )
        for action in incomplete:
            lines.append(f"  - {action.id}  [status={action.status}]")
        if not executed:
            return "\n".join(lines)
        lines.append("")
    lines.append(
        f"cache-substitution check: FAIL -- {len(executed)} of {total} build "
        f"action(s) executed locally ({served} served)."
    )
    lines.append(_publication_sentence(verdict, publisher))
    unshareable = [a for a in executed if a.category == UNSHAREABLE]
    if unshareable:
        lines.append(
            f"{len(unshareable)} of them can NEVER be served from a cache (see "
            "below): that is a defect, and re-running will not heal it."
        )
    ineligible = [a for a in executed if a.category == INELIGIBLE]
    if ineligible:
        lines.append(
            f"{len(ineligible)} of them were not cacheable on this run, so nothing "
            "was published for them and re-running this job will not heal them "
            "(see below)."
        )
    if verdict.trace_present and not verdict.portable_events_seen:
        lines.append(
            "The trace has no portable-cache events at all: the portable plane "
            "was not active in this build. Check REPRO_PORTABLE_CACHE=1 and that "
            "this repro supports it."
        )
    if provider_note:
        lines.append(provider_note)

    lines.append("")
    lines.append("Executed actions:")
    for action in executed:
        lines.append(
            f"  - {action.id}  [status={action.status} launched={str(action.launched).lower()} "
            f"cache={action.cache_decision}]"
        )
        if action.lookup_failed is not None:
            lines.append(
                f"      lookup: {action.lookup_failed.event} {action.lookup_failed.detail}".rstrip()
            )
        if action.restore_failed is not None:
            lines.append(
                f"      restore: {action.restore_failed.event} {action.restore_failed.detail}".rstrip()
            )
        if action.lookup is not None:
            lines.append(f"      lookup: {action.lookup.event} {action.lookup.detail}".rstrip())
        if action.unshareable is not None:
            lines.append(
                f"      shareable: no -- {action.unshareable.event} {action.unshareable.detail}".rstrip()
            )
        if action.ineligible is not None:
            lines.append(
                f"      cacheable: no -- {action.ineligible.event} {action.ineligible.detail}".rstrip()
            )
        if action.probe is not None:
            lines.append(f"      probe: {action.probe.event} {action.probe.detail}".rstrip())
        lines.append(f"      why: {action.category}: {EXPLANATIONS[action.category]}")
        if action.published is not None:
            lines.append(f"      published by this run: {action.published.detail}".rstrip())
        elif action.publish_failed is not None:
            lines.append(f"      publish FAILED: {action.publish_failed.detail}".rstrip())
        else:
            lines.append("      published by this run: no")

    lines.append("")
    lines.append(f"Triage ({MILESTONE}, {TRIAGE_SECTION}):")
    lines.append(
        "  When a key changes (a recipe edit, a toolchain or pin bump, an engine "
        "identity fix) the cache holds nothing under the new key until a build "
        "publishes it, so the first run after the change fails this check. That "
        "is expected and heals once a publishing build has run at the new key."
    )
    lines.append(
        "  It is a DEFECT only when it repeats on a run whose inputs already have "
        "a published build: the same commit re-run, or a later commit that changed "
        "nothing the failing action keys on."
    )
    return "\n".join(lines)


def render_summary(verdict: Verdict, text: str) -> str:
    """Markdown for $GITHUB_STEP_SUMMARY."""
    head = "PASS" if verdict.passed else "FAIL"
    return f"### Cache substitution: {head}\n\n```text\n{text}\n```\n"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Pass iff a repro build report shows that no build action executed."
    )
    parser.add_argument("report", type=Path, help="report written by `repro build --write-report=<file>`")
    parser.add_argument(
        "--publisher",
        choices=("configured", "absent", "unknown"),
        default="unknown",
        help="whether the build ran with a publishing key (words the failure message)",
    )
    parser.add_argument(
        "--summary",
        default="",
        help="also append a Markdown verdict to this file (e.g. $GITHUB_STEP_SUMMARY); empty: none",
    )
    parser.add_argument(
        "--outputs",
        default="",
        help=(
            "also append `key=value` lines (verdict, executed, published, "
            "probe-candidates) to this file (e.g. $GITHUB_OUTPUT); empty: none"
        ),
    )
    args = parser.parse_args(argv)

    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    try:
        verdict = judge(load_report(args.report))
    except ReportError as err:
        print(f"cache-substitution check: cannot judge -- {err}", file=sys.stderr)
        if args.outputs:
            with open(args.outputs, "a", encoding="utf-8", newline="\n") as handle:
                handle.write("verdict=unjudgeable\n")
        return 2

    text = render(verdict, args.publisher)
    print(text)
    if args.summary:
        with open(args.summary, "a", encoding="utf-8", newline="\n") as handle:
            handle.write(render_summary(verdict, text))
    if args.outputs:
        with open(args.outputs, "a", encoding="utf-8", newline="\n") as handle:
            handle.write(f"verdict={'pass' if verdict.passed else 'fail'}\n")
            handle.write(f"executed={len(verdict.executed)}\n")
            handle.write(f"published={len(verdict.published)}\n")
            handle.write(f"probe-candidates={len(verdict.probe_candidates)}\n")
    if not verdict.passed and os.environ.get("GITHUB_ACTIONS") == "true":
        first = text.splitlines()[0]
        print(
            f"::error title=Cache substitution::{first} See {MILESTONE}, "
            f"{TRIAGE_SECTION}, before treating this as a regression."
        )
    return 0 if verdict.passed else 1


if __name__ == "__main__":
    sys.exit(main())
