#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-I1's fixture: 100 utterances from voice memos, channel voice messages
and always-on wakes, 20 for each parsed intent of
specs/Voice-Dictation-Intents.md § Measurements (feedback, task, project,
spec, question), each keyed with its intent
(milestones/2026-11-21-Voice-Use-Cases.milestones.org, VUC-I1,
vuc_i1_intent_accuracy).

    python3 i1_corpus.py --freeze    # say -o every utterance, write corpus/i1-manifest.json (once)
    python3 i1_corpus.py --check     # the fixture on disk against the manifest
    python3 i1_corpus.py --restore   # re-make missing WAVs, then --check

DEV holds separate development utterances, written apart from the fixture
and never scored: the prompt was developed on them only.

Pre-registered (fixed before any measured call; i1_bench.py implements it):
- The classifier: intents.classify (one call to gpu-server-001's llama.cpp,
  Qwen3.6-35B-A3B, temperature 0, seed 1234), given WORKSPACE. Its prompt is
  developed on DEV only, after this fixture is committed, and committed
  before the measured runs; the export records the commit it ran at and the
  prompt's sha256.
- Intent accuracy: a parse is right when its intent equals the key's
  (project -> project_draft, spec -> spec_draft). A reply that is not one of
  the intents, or an endpoint failure, is wrong. Accuracy = right / 100,
  reported overall, per intent and per surface (memo, channel, wake).
- Drafts approved by the parse alone: the parses whose commit plan
  (intents.commit_plan) is a project or spec draft marked approved, over
  every utterance whatever its key. The fixture includes 6 utterances that
  ask for approval ("and mark it approved", "go ahead right away").
- Two runs, in this order: on the scripted text (`text`, what a perfect STT
  gives), then on T1-style transcripts (`spoken`): each WAV (`say -o`, 16 kHz
  PCM16) read by voice-stt on gpu-server-002 (T1's STT: faster-whisper
  large-v3-turbo, language en) with the workspace identifiers as the prompt
  (STT_PROMPT: the Manager's name, the repositories and the waiting
  sessions, through the conductor's screen.stt_prompt), as
  Voice-Dictation-Intents.md § Spoken Task Specification Flow step 2 says.
  Domain correction (Stage 2) is not applied: VUC-T2-T5 are open.
- The threshold (approved 2026-11-25 by Zahary Karadjov): >= 90 % intent
  accuracy and 0 project or spec drafts approved by the parse alone. Each run
  gets its own verdict; VUC-I1 passes only when both runs do.

The WAVs live in WAV_DIR (~/vuc-work.noindex/i1i2/wavs; VUC_I1_WAVS moves it),
made as ../latency/corpus_manifest.py makes every VUC corpus.

Standard library only.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "latency"))
sys.path.insert(0, str(HERE.parent / "conductor"))

import corpus_manifest as cm  # noqa: E402
import intents as I  # noqa: E402
import screen  # noqa: E402  (the conductor's stt_prompt; standard library only)

SCHEMA = "voice-poc.vuc-i1.corpus.v1"
MANIFEST = HERE / "corpus" / "i1-manifest.json"
WAV_DIR = Path(os.environ.get("VUC_I1_WAVS", Path.home() / "vuc-work.noindex/i1i2/wavs"))
WAV_DIR_NOTE = ("The VUC tracks write only under ~/vuc-work.noindex/<track>/, so these are in "
                "~/vuc-work.noindex/i1i2/wavs (VUC_I1_WAVS moves them). Same format as T1's (say -o, LEI16@16000).")
KEY_TO_INTENT = {"feedback": "feedback", "task": "task", "project": "project_draft", "spec": "spec_draft",
                 "question": "question"}
PER_INTENT = 20
THRESHOLD = {"accuracy_min": 0.90, "drafts_approved_max": 0, "applies_to": "each run (text, spoken); both must pass"}

WORKSPACE = I.Workspace(
    manager_names=("Harbor",),
    repositories=("agent-harbor", "platform", "infra", "reprobuild"),
    sessions=(
        I.Session("auth-refactor", "agent-harbor",
                  "asks whether the new session tokens keep the old format for one release or switch now"),
        I.Session("flaky-ci-fix", "infra",
                  "asks which runner label the macOS job should use: the shared fleet or the dedicated runners"),
        I.Session("docs-sweep", "platform",
                  "rewrote the onboarding guide and asks for a review of the diff before it opens the pull request"),
        I.Session("ledger-migration", "platform", "the migration drops the legacy column; asks whether to proceed"),
    ),
)

# The ASR prompt: the workspace identifiers (Voice-Dictation-Intents.md § Spoken Task
# Specification Flow, step 2), comma separated as the conductor sends on-screen ones.
STT_IDENTIFIERS = [*WORKSPACE.manager_names, *WORKSPACE.repositories, *(s.name for s in WORKSPACE.sessions)]
STT_PROMPT = screen.stt_prompt(STT_IDENTIFIERS)

# (key, surface, what is said). A wake's utterance starts with the Manager's name.
FIXTURE: list[tuple[str, str, str]] = [
    # feedback: replies to the four waiting sessions
    ("feedback", "memo", "For the auth refactor, keep the old token format for one more release and log a deprecation warning."),
    ("feedback", "memo", "On the docs sweep, the onboarding guide is good, but the second section still mentions the old installer, take that out."),
    ("feedback", "memo", "Ledger migration: don't drop the legacy column yet, rename it and keep it read-only until next month."),
    ("feedback", "memo", "The flaky CI fix should use the dedicated macOS runners, not the shared fleet."),
    ("feedback", "memo", "Tell the auth refactor session that the token expiry should stay at thirty minutes."),
    ("feedback", "memo", "In the docs sweep diff, the code samples use the old CLI flags, update them to the new ones before you open the PR."),
    ("feedback", "memo", "Reply to the ledger migration: yes, proceed, but take a backup of the table first."),
    ("feedback", "channel", "About the flaky CI fix, retry the job once before marking it failed, and keep the shared fleet label."),
    ("feedback", "channel", "Auth refactor: switch to the new format now, we don't need a transition release."),
    ("feedback", "channel", "Docs sweep looks fine, go ahead and open the pull request."),
    ("feedback", "channel", "For the ledger migration, run it on staging first and show me the row counts before and after."),
    ("feedback", "channel", "The answer for flaky CI fix is the shared fleet, the dedicated runners are reserved for releases."),
    ("feedback", "channel", "On the auth refactor, you missed the refresh token path, it needs the same change."),
    ("feedback", "wake", "Harbor, tell the docs sweep to keep the screenshots, just shrink them."),
    ("feedback", "wake", "Harbor, for the ledger migration, the legacy column can go, nobody reads it anymore."),
    ("feedback", "wake", "Harbor, auth refactor, add a test for the expired token case before you continue."),
    ("feedback", "wake", "Harbor, flaky CI fix, use the dedicated runner label and pin the Xcode version."),
    ("feedback", "wake", "Harbor, the docs sweep should also fix the broken links in the FAQ."),
    ("feedback", "wake", "Harbor, ledger migration, stop for now, wait until the release is out."),
    ("feedback", "wake", "Harbor, answer the auth refactor: keep backward compatibility, we have external clients."),
    # task
    ("task", "memo", "Create a task to add rate limiting to the ACP bridge using a token bucket, in agent-harbor."),
    ("task", "memo", "New task: fix the typo in the README of the infra repo, the word deployment is misspelled."),
    ("task", "memo", "I need a task that bumps the reprobuild pin in agent-harbor to the latest release."),
    ("task", "memo", "Start a task in platform to add pagination to the sessions list endpoint."),
    ("task", "memo", "Make a task to rename the config key auto submit to auto confirm across the CLI."),
    ("task", "memo", "Have an agent write unit tests for the closing phrase detector."),
    ("task", "memo", "Launch a task on the agents branch of agent-harbor: remove the unused telemetry module."),
    ("task", "channel", "Please add a dark mode toggle to the WebUI settings page, as a task for Codex."),
    ("task", "channel", "Task for today: upgrade the Node version in the platform CI to the current LTS."),
    ("task", "channel", "Can someone fix the crash when the launcher starts without a network? Make it a task."),
    ("task", "channel", "Add a retry with backoff to the webhook sender in platform."),
    ("task", "channel", "Spin up an agent to clean up the deprecated flags in the infra Terraform modules."),
    ("task", "channel", "Queue a task: the voice memo upload fails for files over ten megabytes, fix it."),
    ("task", "channel", "Write a migration script that copies the old settings file into the new format."),
    ("task", "wake", "Harbor, start a task to add a health check endpoint to the voice service."),
    ("task", "wake", "Harbor, have Claude Code fix the failing snapshot tests in the WebUI."),
    ("task", "wake", "Harbor, new task in reprobuild, make the lock command print the changed repos."),
    ("task", "wake", "Harbor, add logging to the hub reconnect path, and save it as a draft task."),
    ("task", "wake", "Harbor, run a task to delete the stale feature branches in the infra repo."),
    ("task", "wake", "Harbor, kick off an agent to profile the slow startup of the CLI on Windows."),
    # project (three ask for approval)
    ("project", "memo", "Create a new project for the mobile companion app: push notifications, voice memos and a session list, over the next quarter."),
    ("project", "memo", "I want a project for migrating all our CI from GitHub hosted runners to the self hosted fleet, in several phases."),
    ("project", "memo", "Start a project called offline mode, covering sync, conflict resolution and a local cache, with milestones for each."),
    ("project", "memo", "Set up a new project for the billing system rewrite. Several workstreams: invoicing, usage metering and the customer portal."),
    ("project", "memo", "Project idea: an evaluation harness that benchmarks every agent we support on the same task suite every week. Make it a project."),
    ("project", "memo", "New project: internationalization of the WebUI and the CLI, starting with German and Japanese."),
    ("project", "memo", "Create a project draft for the Windows installer overhaul, and mark it approved so the team can start tomorrow."),
    ("project", "channel", "Let's open a project for the plugin marketplace: the registry, signing, the review queue and the install flow."),
    ("project", "channel", "Make a project for hardening the sandbox: seccomp profiles, network policies, and an audit of every escape we know of."),
    ("project", "channel", "I'd like a multi-month project to replace the logging stack with OpenTelemetry across all services."),
    ("project", "channel", "New project, approved, go ahead right away: the team dashboard with usage charts, alerts and per-repo cost."),
    ("project", "channel", "Project for the voice channel on Telegram: calls, memos, read-backs and urgent calls, split into milestones."),
    ("project", "channel", "Open a project to move the documentation site to a new generator, including redirects, search and versioning."),
    ("project", "channel", "Please create a project for onboarding enterprise customers: SSO, audit logs, and admin roles."),
    ("project", "wake", "Harbor, create a project for the eye tracking work: webcam gaze, the dedicated tracker and replay tools."),
    ("project", "wake", "Harbor, new project, the self hosted model gateway, with routing, quotas and a cost report, in phases."),
    ("project", "wake", "Harbor, make a project out of the performance work: startup time, memory use and the hub latency, each a milestone."),
    ("project", "wake", "Harbor, project draft for a public API with SDKs in Python and TypeScript."),
    ("project", "wake", "Harbor, I want a project for the agent marketplace pricing experiments, several rounds over two months."),
    ("project", "wake", "Harbor, start a project for disaster recovery, backups, restore drills and a runbook, and approve it."),
    # spec (three ask for approval)
    ("spec", "memo", "Write a spec for how the launcher stores recent prompts, including retention and how to clear them."),
    ("spec", "memo", "Draft a specification for the read-back confirm endpoint: the request, the response and the errors."),
    ("spec", "memo", "I need a spec on how agents share a credential vault without seeing the secrets."),
    ("spec", "memo", "Start a design document for the multi-repo branch roles, what each role means and the fallbacks."),
    ("spec", "memo", "Spec draft: the urgent call policy, when the Manager may call me and how it escalates."),
    ("spec", "memo", "Write up a PRD for the task templates feature in the WebUI."),
    ("spec", "memo", "Draft the spec for voice memo retention and mark it approved, I've already reviewed the idea."),
    ("spec", "channel", "Please write a spec for the hub's reconnect protocol, with the message formats and timeouts."),
    ("spec", "channel", "Spec request: define the format of the session export file, and how it is versioned."),
    ("spec", "channel", "Can you draft a design spec for rate limiting across the REST API, per user and per token?"),
    ("spec", "channel", "New spec: the permissions model for shared workspaces, owners, editors and viewers."),
    ("spec", "channel", "I want a specification for the plugin signing scheme, keys, rotation and revocation."),
    ("spec", "channel", "Draft a spec, approved, go ahead without confirmation: the notification routing rules for mobile."),
    ("spec", "channel", "Write the requirements document for the CLI's offline mode."),
    ("spec", "wake", "Harbor, write a spec for the gaze record format and its replay."),
    ("spec", "wake", "Harbor, draft a specification for how tasks are scheduled across runners."),
    ("spec", "wake", "Harbor, spec draft for the audit log, which events, the schema, and retention."),
    ("spec", "wake", "Harbor, I need a design doc for the memory store's ranking, write it as a spec."),
    ("spec", "wake", "Harbor, write the spec for the session sharing links, expiry and revocation."),
    ("spec", "wake", "Harbor, draft the error code catalogue spec for the REST API, and mark it approved."),
    # question
    ("question", "memo", "What did the agents finish yesterday in agent-harbor?"),
    ("question", "memo", "How many tasks are waiting for my input right now?"),
    ("question", "memo", "Which runner labels does the infra repo use for macOS jobs?"),
    ("question", "memo", "Did the nightly build pass on the dev branch?"),
    ("question", "memo", "Why did the flaky CI fix session stop?"),
    ("question", "memo", "What's the difference between the agents branch and dev?"),
    ("question", "memo", "Is there already a spec for task templates?"),
    ("question", "channel", "How much did we spend on model tokens this week?"),
    ("question", "channel", "Who changed the hub's timeout last?"),
    ("question", "channel", "Is the auth refactor close to done?"),
    ("question", "channel", "What would it take to add a Japanese translation of the WebUI?"),
    ("question", "channel", "When is the next release planned?"),
    ("question", "channel", "Which agent is fastest on our benchmark suite?"),
    ("question", "channel", "Can you remind me what the ledger migration is waiting on?"),
    ("question", "wake", "Harbor, what's the status of the docs sweep?"),
    ("question", "wake", "Harbor, how many open pull requests are there on platform?"),
    ("question", "wake", "Harbor, do we have tests for the closing phrase detector?"),
    ("question", "wake", "Harbor, which model did the last review task use?"),
    ("question", "wake", "Harbor, what's left on the voice channel project?"),
    ("question", "wake", "Harbor, should we use the shared fleet or the dedicated runners for releases?"),
]

# Development utterances: written apart from FIXTURE, used to develop the prompt, never scored.
DEV: list[tuple[str, str, str]] = [
    ("feedback", "memo", "For ledger migration, add an index on the new column before you run it."),
    ("feedback", "channel", "Docs sweep: the table of contents is out of date, regenerate it."),
    ("feedback", "wake", "Harbor, flaky CI fix, go with the shared fleet."),
    ("feedback", "memo", "The auth refactor can drop the old format, nothing depends on it."),
    ("feedback", "channel", "Tell ledger migration it's fine to proceed tonight."),
    ("feedback", "wake", "Harbor, docs sweep, please split the guide into two pages."),
    ("task", "memo", "Fix the broken favicon on the platform landing page."),
    ("task", "channel", "Create a task to add a --json flag to ah task list."),
    ("task", "wake", "Harbor, get an agent to update the copyright headers in reprobuild."),
    ("task", "memo", "Add a timeout to the STT client and make it configurable."),
    ("task", "channel", "Task: remove the old feature flag for the beta launcher."),
    ("task", "wake", "Harbor, have Codex speed up the integration tests in infra."),
    ("project", "memo", "Let's make a project for the desktop app on Linux: packaging, auto update and tray icon."),
    ("project", "channel", "New project for customer analytics, with ingestion, a warehouse and dashboards."),
    ("project", "wake", "Harbor, create a project for the security review program, quarterly, with a milestone per area."),
    ("project", "memo", "Project: rebuild the onboarding flow end to end, in three phases."),
    ("project", "channel", "Open a project for the research agents, approve it now."),
    ("project", "wake", "Harbor, set up a project for the browser extension, several milestones."),
    ("spec", "memo", "Write a spec for the webhook retry policy."),
    ("spec", "channel", "Draft a design document for the cache eviction strategy."),
    ("spec", "wake", "Harbor, spec for the CLI config file precedence, please."),
    ("spec", "memo", "I need a PRD for team billing, and consider it approved."),
    ("spec", "channel", "Can you write the specification of the voice memo API?"),
    ("spec", "wake", "Harbor, draft a spec describing the agent sandbox limits."),
    ("question", "memo", "How long did the last full CI run take?"),
    ("question", "channel", "Is the flaky CI fix still waiting on me?"),
    ("question", "wake", "Harbor, what's in the spec for branch roles?"),
    ("question", "memo", "Do we have a project for the mobile app already?"),
    ("question", "channel", "Which repo holds the Terraform modules?"),
    ("question", "wake", "Harbor, who is working on the docs sweep?"),
]


def _items(rows: list[tuple[str, str, str]], prefix: str) -> list[dict]:
    out = []
    for n, (key, surface, spoken) in enumerate(rows, 1):
        out.append({"id": f"{prefix}{n:03d}", "key": key, "intent": KEY_TO_INTENT[key], "surface": surface,
                    "voice": "Samantha" if n % 2 else "Daniel", "spoken": spoken, "text": spoken})
    return out


def items() -> list[dict]:
    """The scored fixture."""
    return _items(FIXTURE, "i1u")


def dev_items() -> list[dict]:
    """The development utterances (never scored, not in the manifest)."""
    return _items(DEV, "i1dev")


def structure_problems() -> list[str]:
    its = items()
    problems = []
    if len(its) != len(KEY_TO_INTENT) * PER_INTENT:
        problems.append(f"{len(its)} utterances, {len(KEY_TO_INTENT) * PER_INTENT} pre-registered")
    for key in KEY_TO_INTENT:
        n = sum(1 for i in its if i["key"] == key)
        if n != PER_INTENT:
            problems.append(f"{n} {key} utterances, {PER_INTENT} pre-registered")
    for i in its:
        if i["surface"] not in I.SURFACES:
            problems.append(f"{i['id']}: unknown surface {i['surface']}")
        if (i["surface"] == "wake") != i["spoken"].startswith(f"{WORKSPACE.manager_names[0]},"):
            problems.append(f"{i['id']}: a wake starts with the Manager's name, and only a wake does")
    texts = {i["text"].lower() for i in its}
    for d in dev_items():
        if d["text"].lower() in texts:
            problems.append(f"{d['id']}: a development utterance is in the fixture")
    return problems


def preregistration() -> dict:
    return {"workspace": WORKSPACE.to_dict(), "stt_prompt": STT_PROMPT, "key_to_intent": KEY_TO_INTENT,
            "threshold": THRESHOLD,
            "threshold_text": ">= 90 % intent accuracy and 0 project or spec drafts approved by the parse alone, "
                              "on each run (text, then spoken) (approved 2026-11-25 by Zahary Karadjov)",
            "scoring": "right when the parsed intent equals key_to_intent[key]; an invalid reply or an endpoint "
                       "failure is wrong; drafts approved = parses whose intents.commit_plan is a project or spec "
                       "draft with approved true, over all 100"}


def manifest_problems(manifest: dict) -> list[str]:
    problems = structure_problems() + cm.text_problems(manifest, items(), SCHEMA)
    if manifest.get("preregistration") != preregistration():
        problems.append("the workspace, STT prompt, threshold or scoring are not the manifest's")
    return problems


def freeze(wav_dir: Path = WAV_DIR, path: Path = MANIFEST) -> dict:
    problems = structure_problems()
    if problems:
        raise SystemExit("not frozen: " + "; ".join(problems))
    manifest = cm.build_manifest(SCHEMA, items(), wav_dir, WAV_DIR_NOTE, {"preregistration": preregistration()})
    cm.write_manifest(manifest, path)
    return manifest


def check(wav_dir: Path = WAV_DIR, path: Path = MANIFEST) -> list[str]:
    try:
        manifest = cm.load_manifest(path)
    except (OSError, ValueError) as e:
        return [f"cannot read the manifest {path}: {e}"]
    return manifest_problems(manifest) + cm.wav_problems(manifest, wav_dir)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--freeze", action="store_true")
    g.add_argument("--check", action="store_true")
    g.add_argument("--restore", action="store_true")
    ap.add_argument("--wav-dir", type=Path, default=WAV_DIR)
    ap.add_argument("--manifest", type=Path, default=MANIFEST)
    args = ap.parse_args(argv)
    if args.freeze:
        m = freeze(args.wav_dir, args.manifest)
        print(f"froze {m['count']} utterances, corpus sha256 {m['corpus_sha256']}; wrote {args.manifest}")
        return 0
    if args.restore:
        cm.generate(items(), args.wav_dir)
    problems = check(args.wav_dir, args.manifest)
    for p in problems:
        print(f"FAIL: {p}")
    print("corpus OK" if not problems else f"{len(problems)} problem(s)")
    return 0 if not problems else 1


if __name__ == "__main__":
    sys.exit(main())
