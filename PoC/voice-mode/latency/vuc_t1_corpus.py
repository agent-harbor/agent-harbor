#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-T1's corpus: identifier-heavy utterances in the three surface contexts
of Voice-Transcription.md § Stage 1 (a call's brief, a review's visible
changes, a dictation's workspace identifiers), 40 per context, each with its
expected identifiers and its context's prompt material.

    python3 vuc_t1_corpus.py --freeze      # say -o every WAV, write the manifest (once)
    python3 vuc_t1_corpus.py --check       # the corpus on disk against the manifest
    python3 vuc_t1_corpus.py --restore     # re-make missing WAVs, then --check

The contexts (milestones/2026-11-21-Voice-Use-Cases.milestones.org, VUC-T1):

  review-page  stt_prompt_bench.SCREENS and utterances(), imported, not
               copied: the prototypes' own 40 utterances over 10 screens,
               same voices, same ids, same audio format, so the on-screen
               condition can reproduce their F8 (exact WER 0.49, identifier
               recall 0.27). The material is each screen's OCR lines.
  call-brief   10 call briefs (what the Manager writes before a call: the
               session, repo, branch, failing test, the options) and 4
               answers the user gives on each call. The material is the
               brief's lines.
  dictation    10 workspaces' vocabularies (repositories, branches, spec
               titles, code names) and 4 dictated task or spec requests on
               each. The material is the vocabulary lines.

Every context's prompt is built the one way the conductor builds the
on-screen prompt (stt_prompt_bench.screen_prompt): screen.identifiers over
the material, the first MAX_IDS, joined by screen.stt_prompt. For the review
page that is exactly the prototypes' prompt.

The WAVs live in WAV_DIR (~/vuc-work.noindex/t1/wavs, VUC_T1_WAVS moves it),
not in stt_prompt_bench.CACHE: the VUC first wave keeps every file it writes
under ~/vuc-work.noindex/<track>/ (its brief's hard rule), and the manifest
says so. The audio itself is made exactly as stt_prompt_bench.wav_for makes
it (corpus_manifest.say_wav).

Standard library only (with the conductor's screen.py).
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "conductor"))

import corpus_manifest as cm  # noqa: E402
import stt_prompt_bench as proto  # noqa: E402
from screen import identifiers, stt_prompt  # noqa: E402

SCHEMA = "voice-poc.vuc-t1.corpus.v1"
MANIFEST = HERE / "corpora" / "vuc-t1-manifest.json"
WAV_DIR = Path(os.environ.get("VUC_T1_WAVS", Path.home() / "vuc-work.noindex/t1/wavs"))
WAV_DIR_NOTE = ("stt_prompt_bench keeps its WAVs in ~/.cache/agent-harbor/voice-poc/latency/stt-prompt/wavs; "
                "the VUC first wave writes only under ~/vuc-work.noindex/<track>/, so these are in "
                "~/vuc-work.noindex/t1/wavs (VUC_T1_WAVS moves them). Same file names and format as the bench's.")
CONTEXTS = ("call-brief", "review-page", "dictation")
PER_CONTEXT = 40  # pre-registered: 40 utterances per context x 3 contexts
MAX_IDS = proto.MAX_IDS

# Utterances: (id, say voice, what `say` speaks, the reference transcript), in
# stt_prompt_bench's style: the spoken form says each identifier as a person
# reads it aloud, the reference writes it as it is written in the material.
CALL_BRIEFS = [
    {"name": "ledger-sync", "material": [
        "Call brief: session fix-ledger-sync is waiting for your decision",
        "Repo: agent-harbor  Branch: fix/ledger-sync-retry",
        "Failing test: test_ledger_replay_after_crash in crates/ah-ledger/tests/replay.rs",
        "Option A: raise MAX_REPLAY_BATCH to 512",
        "Option B: keep LedgerWriter single-threaded and retry",
        "Asked by: Manager  Urgency: normal"], "utterances": [
        ("cb1u1", "Samantha", "Go with option B and keep Ledger Writer single threaded.",
         "Go with option B and keep LedgerWriter single-threaded."),
        ("cb1u2", "Daniel", "Rerun test ledger replay after crash first.", "Rerun test_ledger_replay_after_crash first."),
        ("cb1u3", "Samantha", "Don't raise max replay batch yet.", "Don't raise MAX_REPLAY_BATCH yet."),
        ("cb1u4", "Daniel", "Push fix slash ledger sync retry when it passes.",
         "Push fix/ledger-sync-retry when it passes.")]},
    {"name": "webui-e2e", "material": [
        "Call brief: session webui-e2e-flake needs a choice",
        "Repo: agent-harbor  Branch: agents  CI job: webui-playwright",
        "Failing: webui/tests/voice-panel.spec.ts (3 of 10 runs)",
        "Suspect: useVoiceSession reconnects before waitForReadBack resolves",
        "Option A: set PLAYWRIGHT_RETRIES=2  Option B: fix waitForReadBack"], "utterances": [
        ("cb2u1", "Daniel", "Don't add Playwright retries, fix wait For Read Back.",
         "Don't add PLAYWRIGHT_RETRIES, fix waitForReadBack."),
        ("cb2u2", "Samantha", "Is voice panel dot spec dot ts the only failure?", "Is voice-panel.spec.ts the only failure?"),
        ("cb2u3", "Daniel", "Check whether use Voice Session reconnects twice.",
         "Check whether useVoiceSession reconnects twice."),
        ("cb2u4", "Samantha", "Rerun webui playwright on agents.", "Rerun webui-playwright on agents.")]},
    {"name": "disk-guard", "material": [
        "Call brief: session cargo-disk-guard is blocked",
        "Host: m4  Free: 38 GiB, below CARGO_MIN_FREE_GIB=42",
        "Target: ~/ah/voice-campaign/agent-harbor/target (61 GiB)",
        "Option A: cargo clean -p ah-cli  Option B: move CARGO_TARGET_DIR to the external disk",
        "Also blocked: voice-campaign landing"], "utterances": [
        ("cb3u1", "Samantha", "Run cargo clean for ah cli only.", "Run cargo clean for ah-cli only."),
        ("cb3u2", "Daniel", "Set cargo target dir to the external disk.", "Set CARGO_TARGET_DIR to the external disk."),
        ("cb3u3", "Samantha", "Leave cargo min free gib at 42.", "Leave CARGO_MIN_FREE_GIB at 42."),
        ("cb3u4", "Daniel", "Is the disk guard blocking voice campaign too?",
         "Is the disk guard blocking voice-campaign too?")]},
    {"name": "landing-queue", "material": [
        "Call brief: landing-queue needs a decision on PR 2214",
        "Branch: agents-to-dev-2026-11-20 into dev",
        "Required checks: prek-all green, nix-flake-check running, lint-specs red",
        "lint-specs: broken anchor in specs/Voice-Channel.md",
        "Option A: merge dev into the branch and rerun  Option B: wait"], "utterances": [
        ("cb4u1", "Daniel", "Merge dev into agents to dev 2026 11 20.", "Merge dev into agents-to-dev-2026-11-20."),
        ("cb4u2", "Samantha", "Why is lint specs red?", "Why is lint-specs red?"),
        ("cb4u3", "Daniel", "Wait for nix flake check before merging.", "Wait for nix-flake-check before merging."),
        ("cb4u4", "Samantha", "Rerun prek all locally first.", "Rerun prek-all locally first.")]},
    {"name": "talker-oom", "material": [
        "Call brief: voice-talker ran out of GPU memory twice",
        "Host: gpu-server-002  Service: voice-talker  Model: MiniCPM-o",
        "Crash in chunked_generate at MAX_CONTEXT_TOKENS=8192",
        "oom_recovery replayed the context both times",
        "Option A: lower MAX_CONTEXT_TOKENS to 4096  Option B: keep it and rely on oom_recovery"], "utterances": [
        ("cb5u1", "Samantha", "Lower max context tokens to 4096.", "Lower MAX_CONTEXT_TOKENS to 4096."),
        ("cb5u2", "Daniel", "Keep oom recovery on and log the replay.", "Keep oom_recovery on and log the replay."),
        ("cb5u3", "Samantha", "Was chunked generate the one that crashed?", "Was chunked_generate the one that crashed?"),
        ("cb5u4", "Daniel", "Don't restart voice talker until I look.", "Don't restart voice-talker until I look.")]},
    {"name": "spec-review", "material": [
        "Call brief: spec review of specs/Voice-Read-Back.md",
        "Open question 1: end_silence_ms default 2000",
        "Open question 2: confirm_words = ok, yes, correct, send it",
        "Open question 3: low_confidence_asks during calls",
        "Plan: milestones/2026-11-21-Voice-Use-Cases.milestones.org"], "utterances": [
        ("cb6u1", "Daniel", "Keep end silence ms at 2000 for now.", "Keep end_silence_ms at 2000 for now."),
        ("cb6u2", "Samantha", "Add go ahead to confirm words.", "Add go ahead to confirm_words."),
        ("cb6u3", "Daniel", "Turn low confidence asks off for calls.", "Turn low_confidence_asks off for calls."),
        ("cb6u4", "Samantha", "Link Voice Read Back dot md from the plan.", "Link Voice-Read-Back.md from the plan.")]},
    {"name": "runner-fleet", "material": [
        "Call brief: windows-build queued for 40 minutes",
        "Runner: nixos-ci-bare-004  Label: self-hosted windows",
        "RunQuota holds the second Windows slot for another job",
        "Option A: cancel  Option B: move the job to macos-arm64",
        "Runbook: Ephemeral-Runner-Fleet.runbook.md"], "utterances": [
        ("cb7u1", "Samantha", "Cancel the windows build on nixos ci bare 004.",
         "Cancel the windows-build on nixos-ci-bare-004."),
        ("cb7u2", "Daniel", "Is Run Quota holding the slot?", "Is RunQuota holding the slot?"),
        ("cb7u3", "Samantha", "Move the job to macos arm64 if it waits.", "Move the job to macos-arm64 if it waits."),
        ("cb7u4", "Daniel", "Read Ephemeral Runner Fleet dot runbook dot md first.",
         "Read Ephemeral-Runner-Fleet.runbook.md first.")]},
    {"name": "release", "material": [
        "Call brief: release v0.9.3 is ready except one check",
        "Workflow: .github/workflows/release.yml  Job: publish_linux_tarballs",
        "Artifact: ah-linux-arm64.tar.gz lacks the release-channel binary",
        "Option A: tag v0.9.3 now  Option B: require arm64 in release.yml first"], "utterances": [
        ("cb8u1", "Daniel", "Tag v0.9.3 after the tarball check.", "Tag v0.9.3 after the tarball check."),
        ("cb8u2", "Samantha", "Does ah linux arm64 dot tar dot gz have the release channel binary?",
         "Does ah-linux-arm64.tar.gz have the release-channel binary?"),
        ("cb8u3", "Daniel", "Edit release dot yml to require arm64.", "Edit release.yml to require arm64."),
        ("cb8u4", "Samantha", "Who owns publish Linux tarballs?", "Who owns publish_linux_tarballs?")]},
    {"name": "semantic-index", "material": [
        "Call brief: the Semantic Index rebuild takes 9 minutes",
        "Crate: ah-semantic-index  Store: index.sqlite with sqlite-vec",
        "rebuild_vocabulary runs on every commit; FTS5 and BM25 as the fallback",
        "Option A: rebuild only on merge  Option B: keep it per commit"], "utterances": [
        ("cb9u1", "Samantha", "Run rebuild vocabulary only on merge, not on every commit.",
         "Run rebuild_vocabulary only on merge, not on every commit."),
        ("cb9u2", "Daniel", "Keep the BM25 fallback when sqlite vec is missing.",
         "Keep the BM25 fallback when sqlite-vec is missing."),
        ("cb9u3", "Samantha", "Does ah semantic index enable FTS5?", "Does ah-semantic-index enable FTS5?"),
        ("cb9u4", "Daniel", "Put the vocabulary table in index dot sqlite.", "Put the vocabulary table in index.sqlite.")]},
    {"name": "acp-bridge", "material": [
        "Call brief: the ACP bridge drops tool updates",
        "Crate: ah-acp-bridge  File: src/acp_bridge.rs",
        "AcpSession ignores session/update notifications with tool_call_update",
        "Option A: forward them  Option B: keep the AcpBridgeConfig default and log them"], "utterances": [
        ("cb10u1", "Daniel", "Forward session slash update to the Acp Session.", "Forward session/update to the AcpSession."),
        ("cb10u2", "Samantha", "Does ah acp bridge drop tool call update?", "Does ah-acp-bridge drop tool_call_update?"),
        ("cb10u3", "Daniel", "Keep the Acp Bridge Config default.", "Keep the AcpBridgeConfig default."),
        ("cb10u4", "Samantha", "Open acp bridge dot rs at the handshake.", "Open acp_bridge.rs at the handshake.")]},
]

DICTATION = [
    {"name": "agent-harbor", "material": [
        "repos: agent-harbor platform infra ah-vm-image-templates nixpkgs",
        "branches: agents dev stable voice-readback-cli agent-harbor",
        "specs: Voice-Transcription.md Voice-Read-Back.md Voice-Channel.md Voice-Dictation-Intents.md"], "utterances": [
        ("d1u1", "Samantha", "Start a task in ah vm image templates to bump the base image.",
         "Start a task in ah-vm-image-templates to bump the base image."),
        ("d1u2", "Daniel", "Branch voice readback cli from agents.", "Branch voice-readback-cli from agents."),
        ("d1u3", "Samantha", "Spec change for Voice Dictation Intents dot md: add a memo destination.",
         "Spec change for Voice-Dictation-Intents.md: add a memo destination."),
        ("d1u4", "Daniel", "Open a task in nixpkgs on the agent harbor branch.",
         "Open a task in nixpkgs on the agent-harbor branch.")]},
    {"name": "reprobuild", "material": [
        "repos: reprobuild reprobuild-pm reprobuild-packages reproos",
        "branches: dev latest",
        "specs: Workspace-Manifests.md Unified-Locking-And-Hooks.md Retired-Names.md CLI/exec.md"], "utterances": [
        ("d2u1", "Daniel", "In reprobuild pm, add an issue about Workspace Manifests dot md.",
         "In reprobuild-pm, add an issue about Workspace-Manifests.md."),
        ("d2u2", "Samantha", "New task: make repro exec honor the lock in reprobuild packages.",
         "New task: make repro exec honor the lock in reprobuild-packages."),
        ("d2u3", "Daniel", "Spec Unified Locking And Hooks dot md needs a section on records.",
         "Spec Unified-Locking-And-Hooks.md needs a section on records."),
        ("d2u4", "Samantha", "Mention Retired Names dot md in the CLI slash exec dot md page.",
         "Mention Retired-Names.md in the CLI/exec.md page.")]},
    {"name": "infra", "material": [
        "repos: infra metacraft-github-actions",
        "branches: live",
        "hosts: high-mem-server nixos-ci-bare-001 nixos-ci-bare-004",
        "specs: Runner-Labels.md  keys: runs-on self-hosted"], "utterances": [
        ("d3u1", "Samantha", "In infra on live, add high mem server to the fleet.",
         "In infra on live, add high-mem-server to the fleet."),
        ("d3u2", "Daniel", "Change runs on to self hosted in metacraft github actions.",
         "Change runs-on to self-hosted in metacraft-github-actions."),
        ("d3u3", "Samantha", "Write a runbook for nixos ci bare 001.", "Write a runbook for nixos-ci-bare-001."),
        ("d3u4", "Daniel", "Update the label model in Runner Labels dot md.", "Update the label model in Runner-Labels.md.")]},
    {"name": "voice-poc", "material": [
        "repos: agent-harbor  dirs: PoC/voice-mode conductor talker latency",
        "files: stt_prompt_bench.py guard.py turn_bench.py",
        "branches: voice-campaign  specs: Voice-Backend-System.md"], "utterances": [
        ("d4u1", "Daniel", "In PoC slash voice mode, add a test for turn bench dot py.",
         "In PoC/voice-mode, add a test for turn_bench.py."),
        ("d4u2", "Samantha", "Make guard dot py record swap growth.", "Make guard.py record swap growth."),
        ("d4u3", "Daniel", "Extend stt prompt bench dot py with a dictation corpus.",
         "Extend stt_prompt_bench.py with a dictation corpus."),
        ("d4u4", "Samantha", "File the latency numbers in Voice Backend System dot md.",
         "File the latency numbers in Voice-Backend-System.md.")]},
    {"name": "webui", "material": [
        "repos: agent-harbor  dirs: webui/app",
        "components: VoiceCallPanel ReadBackCard useReadBack  API: REST API",
        "branches: webui-readback agents  specs: WebUI-PRD.md"], "utterances": [
        ("d5u1", "Samantha", "Add a Read Back Card under the composer.", "Add a ReadBackCard under the composer."),
        ("d5u2", "Daniel", "New hook use Read Back that talks to the REST API.",
         "New hook useReadBack that talks to the REST API."),
        ("d5u3", "Samantha", "Branch webui readback from agents.", "Branch webui-readback from agents."),
        ("d5u4", "Daniel", "Update WebUI PRD dot md with the keyboard path.", "Update WebUI-PRD.md with the keyboard path.")]},
    {"name": "editors", "material": [
        "repos: agent-harbor  dirs: editors/vscode",
        "files: extension.ts package.json  commands: agentHarbor.startDictation",
        "types: WebviewPanel  specs: Editor-Integration-PRD.md"], "utterances": [
        ("d6u1", "Daniel", "Register agent Harbor dot start Dictation in package dot json.",
         "Register agentHarbor.startDictation in package.json."),
        ("d6u2", "Samantha", "Show the read back in a Webview Panel.", "Show the read back in a WebviewPanel."),
        ("d6u3", "Daniel", "Add a status bar item in extension dot ts.", "Add a status bar item in extension.ts."),
        ("d6u4", "Samantha", "Amend Editor Integration PRD dot md for voice input.",
         "Amend Editor-Integration-PRD.md for voice input.")]},
    {"name": "cli", "material": [
        "repos: agent-harbor  crates: ah-cli ah-rest-client",
        "config: auto_submit readback_id task_draft",
        "specs: CLI-Task.md REST-API.md"], "utterances": [
        ("d7u1", "Samantha", "Add auto submit to the ah cli config.", "Add auto_submit to the ah-cli config."),
        ("d7u2", "Daniel", "Make ah rest client send the readback id.", "Make ah-rest-client send the readback_id."),
        ("d7u3", "Samantha", "Document the voice flag in CLI Task dot md.", "Document the voice flag in CLI-Task.md."),
        ("d7u4", "Daniel", "Add a task draft endpoint to REST API dot md.", "Add a task_draft endpoint to REST-API.md.")]},
    {"name": "dotfiles", "material": [
        "repos: dotfiles  files: flake.nix home.nix nix.conf",
        "commands: home-switch  inputs: devops-modules whisper-cpp",
        "hosts: m1-mini m4  settings: GC"], "utterances": [
        ("d8u1", "Daniel", "In dotfiles, add whisper cpp to home dot nix.", "In dotfiles, add whisper-cpp to home.nix."),
        ("d8u2", "Samantha", "Bump devops modules in flake dot nix.", "Bump devops-modules in flake.nix."),
        ("d8u3", "Daniel", "Run home switch on m1 mini after that.", "Run home-switch on m1-mini after that."),
        ("d8u4", "Samantha", "Keep the GC settings in nix dot conf as they are.",
         "Keep the GC settings in nix.conf as they are.")]},
    {"name": "platform", "material": [
        "repos: platform  services: auth-gateway billing-worker",
        "branches: platform-voice dev",
        "specs: Subscription-Billing.md BYOS-Executor.md"], "utterances": [
        ("d9u1", "Samantha", "In platform, add a voice minutes counter to billing worker.",
         "In platform, add a voice minutes counter to billing-worker."),
        ("d9u2", "Daniel", "The auth gateway should reject an expired session.",
         "The auth-gateway should reject an expired session."),
        ("d9u3", "Samantha", "Draft a spec section in Subscription Billing dot md.",
         "Draft a spec section in Subscription-Billing.md."),
        ("d9u4", "Daniel", "Link B Y O S Executor dot md from the plan.", "Link BYOS-Executor.md from the plan.")]},
    {"name": "eye-tracking", "material": [
        "specs: Eye-Tracking.md  crates: ah-gaze",
        "types: GazeRecord GazeSample GazePoint  fields: quality fixation_ms",
        "branches: eye-tracking-e1 agents"], "utterances": [
        ("d10u1", "Daniel", "Add fixation ms to Gaze Record.", "Add fixation_ms to GazeRecord."),
        ("d10u2", "Samantha", "New crate ah gaze for the replay traces.", "New crate ah-gaze for the replay traces."),
        ("d10u3", "Daniel", "Rename Gaze Sample to Gaze Point in Eye Tracking dot md.",
         "Rename GazeSample to GazePoint in Eye-Tracking.md."),
        ("d10u4", "Samantha", "Start eye tracking e1 from agents.", "Start eye-tracking-e1 from agents.")]},
]


def review_groups() -> list[dict]:
    """The prototypes' screens as review-page groups (imported, never copied)."""
    return [{"name": s["name"], "material": s["lines"], "utterances": s["utterances"]} for s in proto.SCREENS]


def groups(context: str) -> list[dict]:
    if context == "call-brief":
        return CALL_BRIEFS
    if context == "review-page":
        return review_groups()
    if context == "dictation":
        return DICTATION
    raise ValueError(f"unknown context {context!r}")


def material_prompt(material: list[str]) -> str | None:
    """The conductor's prompt from a context's material (stt_prompt_bench.screen_prompt's recipe)."""
    return stt_prompt(identifiers(material)[:MAX_IDS])


def expected_identifiers(ref: str) -> list[str]:
    """The reference's identifiers as written (stt_prompt_bench.is_identifier's
    definition); recall compares them lower-cased, as stt_prompt_bench.score does."""
    return [t for t in (x.strip(proto.PUNCT) for x in ref.split()) if t and proto.is_identifier(t)]


def context_table() -> dict:
    """Per context, per group: its name, material and own prompt (in the manifest)."""
    return {c: [{"name": g["name"], "material": g["material"], "prompt": material_prompt(g["material"])}
                for g in groups(c)] for c in CONTEXTS}


def items() -> list[dict]:
    """Every utterance of the corpus, context by context, in a fixed order."""
    return [{"id": u[0], "context": c, "group": gi, "group_name": g["name"], "voice": u[1], "spoken": u[2],
             "ref": u[3], "expected_identifiers": expected_identifiers(u[3])}
            for c in CONTEXTS for gi, g in enumerate(groups(c)) for u in g["utterances"]]


def structure_problems() -> list[str]:
    """The pre-registered shape: 40 utterances per context, unique ids, every
    utterance with at least one expected identifier except where the
    prototypes' own corpus has none, and the review page equal to
    stt_prompt_bench.utterances()."""
    problems = []
    its = items()
    for c in CONTEXTS:
        n = sum(1 for i in its if i["context"] == c)
        if n != PER_CONTEXT:
            problems.append(f"{c}: {n} utterances, pre-registered {PER_CONTEXT}")
    ids = [i["id"] for i in its]
    if len(set(ids)) != len(ids):
        problems.append("duplicate utterance ids")
    rp = [(i["id"], i["voice"], i["spoken"], i["ref"]) for i in its if i["context"] == "review-page"]
    if rp != [(u["id"], u["voice"], u["spoken"], u["ref"]) for u in proto.utterances()]:
        problems.append("the review page is not stt_prompt_bench.utterances()")
    for i in its:
        if i["context"] != "review-page" and not i["expected_identifiers"]:
            problems.append(f"{i['id']}: no expected identifier")
    return problems


def manifest_problems(manifest: dict) -> list[str]:
    """The code's corpus against the committed manifest (texts, prompts, structure)."""
    problems = structure_problems() + cm.text_problems(manifest, items(), SCHEMA)
    if manifest.get("contexts") != context_table():
        problems.append("the contexts' material or prompts are not the manifest's")
    return problems


def freeze(wav_dir: Path = WAV_DIR, path: Path = MANIFEST) -> dict:
    problems = structure_problems()
    if problems:
        raise SystemExit("not frozen: " + "; ".join(problems))
    manifest = cm.build_manifest(SCHEMA, items(), wav_dir, WAV_DIR_NOTE, {
        "contexts_order": list(CONTEXTS), "per_context": PER_CONTEXT, "contexts": context_table(),
        "prompt_recipe": f"screen.stt_prompt(screen.identifiers(material)[:{MAX_IDS}])",
        "review_page_source": "stt_prompt_bench.SCREENS / utterances() (the prototypes' F8 corpus)"})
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
    g.add_argument("--freeze", action="store_true", help="say -o every WAV and write the manifest (refuses to overwrite)")
    g.add_argument("--check", action="store_true", help="check the WAVs and the code against the manifest")
    g.add_argument("--restore", action="store_true", help="re-make missing WAVs with say -o, then check")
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
