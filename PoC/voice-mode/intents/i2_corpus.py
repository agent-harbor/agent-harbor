#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-I2's fixture: 20 dictations of projects, specs and long tasks, each
keyed with its TaskDraft fields (specs/Voice-Dictation-Intents.md
§ Structuring and § Measurements; milestones/2026-11-21-Voice-Use-Cases.milestones.org,
VUC-I2, vuc_i2_taskdraft_field_accuracy).

    python3 i2_corpus.py --freeze    # write corpus/i2-manifest.json (once)
    python3 i2_corpus.py --check     # the fixture in code against the manifest

DEV holds separate development dictations, written apart from the fixture
and never scored: the prompt was developed on them only.

Pre-registered (fixed before any measured call; i2_bench.py implements it,
with structuring.score_draft and structuring.invented_values):
- The backend: structuring.structure, the structuring prompt on
  gpu-server-001's llama.cpp (Qwen3.6-35B-A3B, temperature 0, seed 1234),
  given CONTEXT, on the dictation's text (no STT: I2 measures structuring).
  No `local-manager` backend exists as runnable code (structuring.py).
- Key fields: the seven TaskDraft fields of every dictation (7 x 20 = 140),
  including fields keyed empty, which are right only when the draft leaves
  them empty.
  - requirements, constraints, risk_notes: a key item is a list of groups
    of alternatives; it matches an output item when every group has an
    alternative inside the normalized item (lowercase, non-alphanumerics as
    spaces). The field is right when each key item is matched by an output
    item in its own field or a field its `alt` names, and no output item of
    the field is misfiled (matches a key item of a field that does not
    accept it, and none that does).
  - repository, branch: equal ignoring case and non-alphanumerics, or both
    null. agents, models: the same set.
  Field accuracy = right fields / 140.
- Invented fields: draft values in neither the dictation nor its context.
  A repository, branch, agent or model value is invented when its
  alphanumerics are not in the dictation's and the context's; a text item is
  invented when under half of its content words (four letters or more, not
  in structuring.STOP) start with the first five letters of a word of the
  dictation or the context. Counted over all 20 drafts.
- Latency: the structuring call's wall time per dictation (send to reply,
  llm.Reply.secs), one call each; median, p10 and p90 over the 20. An
  endpoint failure is a wrong draft (every field wrong) with no latency, and
  is reported.
- The threshold (approved 2026-11-25 by Zahary Karadjov): >= 85 % of key
  fields right, 0 invented fields, structuring latency p90 <= 10 s.

Standard library only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import structuring as S  # noqa: E402

SCHEMA = "voice-poc.vuc-i2.corpus.v1"
MANIFEST = HERE / "corpus" / "i2-manifest.json"
COUNT = 20
THRESHOLD = {"field_accuracy_min": 0.85, "invented_max": 0, "latency_p90_max_s": 10.0}

CONTEXT = S.Context(
    repositories={"agent-harbor": ("dev", "agents", "stable"), "platform": ("dev", "stable"), "infra": ("live",),
                  "reprobuild": ("dev",)},
    agents=("claude-code", "codex", "gemini-cli", "opencode", "goose"),
    models=("opus", "sonnet", "gpt-5-codex", "gemini-2.5-pro", "qwen3-coder"),
)


def K(*groups: list[str], alt: tuple[str, ...] = ()) -> dict:
    """A key item: every group must match (one alternative each)."""
    item = {"match": [list(g) for g in groups]}
    if alt:
        item["alt"] = list(alt)
    return item


def D(kind, text, req, con, repo, branch, agents, models, risk) -> dict:
    return {"kind": kind, "text": text,
            "key": {"requirements": req, "constraints": con, "repository": repo, "branch": branch,
                    "agents": agents, "models": models, "risk_notes": risk}}


FIXTURE: list[dict] = [
    D("project", "Create a project for the mobile companion app in the platform repo. It needs push notifications "
      "for tasks waiting for input, a session list with search, and voice memos that upload to the hub. It has to "
      "work offline for at least a day and must not store any credentials on the phone. Use Claude Code with Opus "
      "for the planning. One risk: Apple's review can take weeks, so plan for that.",
      [K(["push", "notif"]), K(["session list"]), K(["memo"])],
      [K(["offline"], alt=("requirements",)), K(["credential"])],
      "platform", None, ["claude-code"], ["opus"], [K(["review"])]),
    D("project", "New project: migrate our CI from GitHub hosted runners to the self hosted fleet, in the infra repo "
      "on the live branch. Phase one moves the Linux jobs, phase two the macOS jobs, phase three Windows. We can't "
      "have more than an hour of CI downtime per phase, and the budget for new hardware is zero, we reuse what we "
      "have. Have Codex do the workflow edits. The risk is that macOS runners are scarce and jobs will queue.",
      [K(["linux"]), K(["macos", "mac os"]), K(["windows"])],
      [K(["downtime", "hour"]), K(["hardware", "budget", "reuse"])],
      "infra", "live", ["codex"], [], [K(["scarce", "queue"])]),
    D("project", "Start a project called offline mode for the CLI in agent-harbor. It should cover syncing tasks when "
      "the network returns, conflict resolution when two machines edit the same task, and a local cache of session "
      "logs. Branch it off agents. Keep it compatible with the current config file format. I'd like gemini-cli and "
      "opencode to compare approaches. Risk: conflict resolution may lose user edits if we get it wrong.",
      [K(["sync"]), K(["conflict"]), K(["cache"])],
      [K(["compatib", "config"])],
      "agent-harbor", "agents", ["gemini-cli", "opencode"], [], [K(["lose", "loss", "lost"])]),
    D("project", "I want a project for the billing system rewrite in platform. Three workstreams: invoicing, usage "
      "metering, and the customer portal. It has to stay PCI compliant and the old billing must keep running until "
      "the switch over. Use Sonnet for the routine work and Opus for the design reviews. The main risk is double "
      "charging customers during the migration.",
      [K(["invoic"]), K(["meter"]), K(["portal"])],
      [K(["pci"]), K(["old billing", "keep running", "until the switch", "parallel"])],
      "platform", None, [], ["sonnet", "opus"], [K(["double"])]),
    D("project", "Project for the voice channel on Telegram. Milestones for calls, voice memos, read-backs, and urgent "
      "calls. It goes in agent-harbor on the dev branch. No audio may leave our servers except to Telegram itself. "
      "Let Claude Code and Codex split the milestones. A risk to note: Telegram's bot API limits voice message size.",
      [K(["call"]), K(["memo"]), K(["read back", "readback"]), K(["urgent"])],
      [K(["audio", "server"])],
      "agent-harbor", "dev", ["claude-code", "codex"], [], [K(["size", "limit"])]),
    D("project", "Create a project for hardening the sandbox. Seccomp profiles for every agent, network egress "
      "policies, and an audit of every sandbox escape we know of. It lives in agent-harbor. Nothing may break the "
      "existing agent integrations, and the overhead must stay under five percent. Use the qwen3-coder model where "
      "you can, to keep costs down. Risk: strict seccomp profiles may break agents that spawn unusual system calls.",
      [K(["seccomp"]), K(["egress", "network"]), K(["audit", "escape"])],
      [K(["integration"]), K(["overhead", "percent"])],
      "agent-harbor", None, [], ["qwen3-coder"], [K(["system call", "syscall", "unusual"])]),
    D("project", "New project, the self hosted model gateway, in the infra repo. It needs request routing between "
      "models, per team quotas, and a weekly cost report. Do it in phases, routing first. It must run on our own "
      "hardware only, no cloud. Goose can take the first phase. Risk: if the gateway goes down every agent stops.",
      [K(["rout"]), K(["quota"]), K(["cost", "report"])],
      [K(["phase"], alt=("requirements",)), K(["hardware", "cloud"])],
      "infra", None, ["goose"], [], [K(["down", "outage", "stop"])]),
    D("spec", "Write a spec for the hub's reconnect protocol in agent-harbor. It should define the message formats, the "
      "backoff timeouts and how a client resumes a stream it missed. It must stay backward compatible with the "
      "version one clients, and the spec has to follow our spec writing guidelines. Draft it on a branch called "
      "hub-reconnect-spec. Risk: resuming could replay events twice.",
      [K(["message"]), K(["backoff", "timeout"]), K(["resum", "missed"])],
      [K(["compatib", "version one", "v1"]), K(["guideline", "spec writing"])],
      "agent-harbor", "hub-reconnect-spec", [], [], [K(["twice", "duplicate", "replay"])]),
    D("spec", "Draft a specification for the session export file. Cover the file format, versioning, and what is "
      "redacted. Exported files must never contain secrets or tokens. This is for platform, on dev. Use Opus to "
      "write it. Risk: older exports might not import after a version bump.",
      [K(["format"]), K(["version"]), K(["redact"])],
      [K(["secret", "token"])],
      "platform", "dev", [], ["opus"], [K(["import"])]),
    D("spec", "I need a spec on rate limiting across the REST API, per user and per token, with clear error responses "
      "when a limit is hit. Limits must be configurable without a restart. Put it in platform. Gemini-cli should "
      "draft it with gemini-2.5-pro. A risk is that shared office IPs could throttle a whole team.",
      [K(["user"]), K(["token"]), K(["error"])],
      [K(["restart", "configur"])],
      "platform", None, ["gemini-cli"], ["gemini-2.5-pro"], [K(["ip", "office", "team"])]),
    D("spec", "Spec draft for the audit log. Which events are logged, the record schema, and how long records are "
      "kept. Records must be append only and stored in the same region as the customer. Use agent-harbor's agents "
      "branch. Have Claude Code write it. Risk: logging every event could slow down the hub.",
      [K(["event"]), K(["schema"]), K(["kept", "retention", "how long", "keep"])],
      [K(["append"]), K(["region"])],
      "agent-harbor", "agents", ["claude-code"], [], [K(["slow", "performance", "latenc"])]),
    D("spec", "Write the spec for session sharing links: how links are created, when they expire, and how they are "
      "revoked. A link must never grant write access. Expiry defaults to seven days. It's for platform. Risk: links "
      "forwarded by email could leak to outsiders.",
      [K(["creat"]), K(["expir"]), K(["revok", "revoc"])],
      [K(["write"]), K(["seven", "7"], alt=("requirements",))],
      "platform", None, [], [], [K(["leak", "forward", "outsider"])]),
    D("spec", "Draft a design spec for how tasks are scheduled across runners in reprobuild. It should cover "
      "priorities, fairness between teams, and what happens when a runner dies mid task. Windows has only two runner "
      "slots, so the design must work with that. Use Codex with gpt-5-codex. Risk: a starved low priority queue.",
      [K(["priorit"]), K(["fair"]), K(["dies", "die", "fail", "crash", "mid task"])],
      [K(["windows", "slot"])],
      "reprobuild", None, ["codex"], ["gpt-5-codex"], [K(["starv"])]),
    D("spec", "Write a PRD for task templates in the WebUI. Users can save a task as a template, share templates with "
      "their team, and fill in variables when they launch one. Templates must not store repository credentials. "
      "This belongs in agent-harbor on the dev branch, and I want both sonnet and opus drafts to compare. No risks "
      "come to mind.",
      [K(["save"]), K(["share"]), K(["variable"])],
      [K(["credential"])],
      "agent-harbor", "dev", [], ["sonnet", "opus"], []),
    D("task", "Create a task in agent-harbor to add rate limiting to the ACP bridge. Use a token bucket per session, "
      "make the bucket size configurable, and return a clear error when the limit is hit. Don't add any new "
      "dependencies. Do it on the agents branch with Claude Code using Sonnet. Be careful, the bridge is on the hot "
      "path, so the check must be cheap.",
      [K(["bucket"]), K(["configur"]), K(["error"])],
      [K(["dependenc"])],
      "agent-harbor", "agents", ["claude-code"], ["sonnet"],
      [K(["hot path", "cheap", "overhead", "perform"], alt=("constraints",))]),
    D("task", "Task for platform: the voice memo upload fails for files over ten megabytes. Switch the upload to chunks "
      "of one megabyte, resume an interrupted upload, and show progress in the app. Keep the existing upload "
      "endpoint working for old app versions. Have opencode do it with qwen3-coder. Risk: half uploaded chunks may "
      "fill the disk if nobody cleans them up.",
      [K(["chunk"]), K(["resum", "interrupt"]), K(["progress"])],
      [K(["endpoint", "old app", "older"])],
      "platform", None, ["opencode"], ["qwen3-coder"], [K(["disk", "clean"])]),
    D("task", "In infra, on live, clean up the deprecated flags in the Terraform modules, update the module docs, and "
      "run a plan to show nothing changes. The change must not recreate any existing resource. Goose is fine for "
      "this. The risk is that a renamed flag silently changes a default.",
      [K(["deprecat", "flag"]), K(["doc"]), K(["plan"])],
      [K(["recreat"])],
      "infra", "live", ["goose"], [], [K(["default", "renam"])]),
    D("task", "A long one for reprobuild: make the lock command print which repos changed, add a dry run flag, and "
      "write tests for both. Output must stay machine readable when the json flag is given. Use Codex. Watch out, "
      "the hooks parse this output, so changing it may break the pre-push gate.",
      [K(["changed", "print"]), K(["dry"]), K(["test"])],
      [K(["json", "machine"])],
      "reprobuild", None, ["codex"], [], [K(["hook", "pre push", "gate"])]),
    D("task", "Profile the slow startup of the CLI on Windows in agent-harbor. Find the three biggest costs, fix what "
      "is safe to fix, and report startup time before and after. Measure on a cold start, not a warm one. Gemini-cli "
      "with gemini-2.5-pro please, on a new branch called windows-startup. Risk: antivirus scanning can make the "
      "numbers noisy.",
      [K(["biggest", "three", "cost"]), K(["fix"]), K(["report", "before", "after"])],
      [K(["cold"], alt=("requirements",))],
      "agent-harbor", "windows-startup", ["gemini-cli"], ["gemini-2.5-pro"], [K(["antivirus", "noisy", "noise"])]),
    D("task", "Write a migration that copies the old settings file into the new format, keeps a backup of the "
      "original, and logs every key it could not map. It must be idempotent, running it twice changes nothing. "
      "It's for agent-harbor. No preference on agent or model. Risk: users with hand edited settings may lose "
      "comments.",
      [K(["migrat", "copy", "copies", "convert"]), K(["backup"]), K(["log", "unmapped", "could not map"])],
      [K(["idempot", "twice"])],
      "agent-harbor", None, [], [], [K(["comment"])]),
]

# Development dictations: written apart from FIXTURE, used to develop the prompt, never scored.
DEV: list[dict] = [
    D("project", "Make a project for the Linux desktop app in agent-harbor: packaging, auto update, and a tray icon. "
      "It must not need root to install. Codex please. Risk: every distribution packages differently.",
      [K(["packag"]), K(["update"]), K(["tray"])], [K(["root"])], "agent-harbor", None, ["codex"], [],
      [K(["distribution"])]),
    D("spec", "Write a spec for the webhook retry policy in platform: how many retries, the backoff, and the dead "
      "letter queue. Retries must stop after a day. Use sonnet.",
      [K(["retr"]), K(["backoff"]), K(["dead letter"])], [K(["day"])], "platform", None, [], ["sonnet"], []),
    D("task", "Add a timeout to the STT client in agent-harbor on the agents branch, make it configurable, and log "
      "when it fires. Keep the default at sixty seconds. Have opencode do it. Watch out for the warm up request, it "
      "is slow on purpose.",
      [K(["timeout"]), K(["configur"]), K(["log"])], [K(["sixty", "60"], alt=("requirements",))], "agent-harbor",
      "agents", ["opencode"], [], [K(["warm"])]),
    D("task", "In infra on live, rotate the CI signing keys, update the docs, and revoke the old keys a week later. "
      "No downtime for releases. Risk: a cached old key could fail a release build.",
      [K(["rotat"]), K(["doc"]), K(["revok"])], [K(["downtime"])], "infra", "live", [], [], [K(["cache"])]),
]


def items() -> list[dict]:
    return [{"id": f"i2d{n:03d}", **d} for n, d in enumerate(FIXTURE, 1)]


def dev_items() -> list[dict]:
    return [{"id": f"i2dev{n:03d}", **d} for n, d in enumerate(DEV, 1)]


def structure_problems() -> list[str]:
    its = items()
    problems = []
    if len(its) != COUNT:
        problems.append(f"{len(its)} dictations, {COUNT} pre-registered")
    for i in its:
        if i["kind"] not in S.KINDS:
            problems.append(f"{i['id']}: unknown kind {i['kind']}")
        key = i["key"]
        if set(key) != set(S.FIELDS):
            problems.append(f"{i['id']}: the key's fields are not the TaskDraft's")
            continue
        if key["repository"] is not None and key["repository"] not in CONTEXT.repositories:
            problems.append(f"{i['id']}: repository {key['repository']} is not in the context")
        for f, allowed in (("agents", CONTEXT.agents), ("models", CONTEXT.models)):
            for v in key[f]:
                if v not in allowed:
                    problems.append(f"{i['id']}: {f} {v} is not in the context")
        # The key itself must be correct: each text key item matches the dictation's own words.
        for f in S.TEXT_FIELDS:
            for k in key[f]:
                if not S.item_matches(i["text"], k):
                    problems.append(f"{i['id']}: key item {k} of {f} is not in the dictation")
        if key["branch"] is not None and S.alnum(key["branch"]) not in S.alnum(i["text"]):
            problems.append(f"{i['id']}: branch {key['branch']} is not in the dictation")
    return problems


def corpus_sha256(its: list[dict]) -> str:
    return hashlib.sha256(json.dumps(its, sort_keys=True, ensure_ascii=False).encode()).hexdigest()


def manifest_for() -> dict:
    its = items()
    return {"schema": SCHEMA, "count": len(its), "context": CONTEXT.to_dict(), "threshold": THRESHOLD,
            "threshold_text": ">= 85 % of key fields right, 0 invented fields (a field value not in the dictation "
                              "or its context), structuring latency p90 <= 10 s (approved 2026-11-25 by Zahary "
                              "Karadjov)",
            "support_min": S.SUPPORT_MIN, "stop_words_sha256": hashlib.sha256(
                " ".join(sorted(S.STOP)).encode()).hexdigest(),
            "corpus_sha256": corpus_sha256(its), "items": its}


def manifest_problems(manifest: dict) -> list[str]:
    problems = structure_problems()
    want = manifest_for()
    for k in ("schema", "count", "context", "threshold", "support_min", "stop_words_sha256"):
        if manifest.get(k) != want[k]:
            problems.append(f"{k} is not the manifest's")
    if manifest.get("items") != want["items"]:
        problems.append("the dictations or their keys are not the manifest's")
    if manifest.get("corpus_sha256") != corpus_sha256(manifest.get("items") or []):
        problems.append("corpus_sha256 does not match the manifest's items (the manifest was edited)")
    return problems


def freeze(path: Path = MANIFEST) -> dict:
    problems = structure_problems()
    if problems:
        raise SystemExit("not frozen: " + "; ".join(problems))
    if path.exists():
        raise SystemExit(f"{path} exists: the fixture is frozen; it is not rewritten")
    m = manifest_for()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(m, indent=1, ensure_ascii=False) + "\n")
    return m


def check(path: Path = MANIFEST) -> list[str]:
    try:
        manifest = json.loads(Path(path).read_text())
    except (OSError, ValueError) as e:
        return [f"cannot read the manifest {path}: {e}"]
    return manifest_problems(manifest)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--freeze", action="store_true")
    g.add_argument("--check", action="store_true")
    ap.add_argument("--manifest", type=Path, default=MANIFEST)
    args = ap.parse_args(argv)
    if args.freeze:
        m = freeze(args.manifest)
        print(f"froze {m['count']} dictations, corpus sha256 {m['corpus_sha256']}; wrote {args.manifest}")
        return 0
    problems = check(args.manifest)
    for p in problems:
        print(f"FAIL: {p}")
    print("corpus OK" if not problems else f"{len(problems)} problem(s)")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
