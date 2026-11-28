#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""On-screen identifiers as the STT prompt: word error rate with and without
(VMP-M6, latency_bench_screen_context_stt_prompt; README.md "STT prompt").

    ./run.sh stt-prompt --repeat 3 --export results/2026-11-03-m4-stt-prompt

Each of SCREENS is what OCR would read off one window (an editor, a
terminal, a spec, ...) and the identifier-heavy things a developer says while
looking at it. Every utterance is spoken by macOS `say -o` (16 kHz WAV files;
nothing is played) and transcribed by voice-stt (gpu-server-002 :8771, the
conductor's STT and model) through the conductor's own client
(stt.HttpSTT) under three conditions:

  none    no prompt (what the conductor sends without --screen-stt-prompt)
  screen  the prompt the conductor builds from that screen
          (screen.identifiers → the first 40 → screen.stt_prompt)
  other   the prompt of a different screen (OTHER_SHIFT screens on): a
          control with a prompt of the same kind but the wrong identifiers,
          so a gain of `screen` can be told apart from "any prompt"

The metrics, fixed before any run (CRITERION, in the export):
- exact WER, the primary metric: tokens are whitespace-separated, lower
  case, with only leading and trailing punctuation removed, so
  `capped_item`, `screen.py` and `voice-campaign` are one token each and
  "capped item" for `capped_item` is one substitution and one insertion;
- word WER: speech/bench.py's normalization (every non-alphanumeric
  character a space), which forgives the spelling of an identifier and so
  shows whether the prompt costs the ordinary words;
- identifier recall: the reference's identifiers (tokens with _ . - / or
  an inner capital) found as exact tokens in the transcript;
- corpus WER (edits over reference tokens) per condition with a 95 %
  bootstrap interval (utterances resampled, BOOTSTRAP draws, seed SEED);
  paired against `none` by the per-utterance difference in edits: its
  bootstrap interval and an exact two-sided Wilcoxon signed-rank test.
WER uses each utterance's first transcript per condition (round 1); later
rounds give latency and show whether the transcripts repeat.

Load. WER is computed from the server's transcripts, which do not depend
on m4's CPU (decoding is greedy at temperature 0 on gpu-server-002's GPU),
so WER rounds count at any m4 load; the load is recorded anyway. Latency
(request sent → transcript received, per request) counts only from rounds
whose m4 and gpu-server-002 load before and after meet guard.IdleThreshold
(m4 ≤ 4.0, memory pressure normal; gpu-server-002 ≤ 1 × CPUs, GPUs ≤ 10 %
busy before); with fewer than MIN_LATENCY_ROUNDS such rounds the latency
part of the export is "blocked", with its numbers kept as diagnostics.

With --host-mode m1-mini (the operator's decision of 2026-11-04, by Zahary
Karadjov) the conductor host is m1-mini under its everyday load: its load
and memory pressure are recorded for every round and request, no load limit
applies (guard.EverydayThreshold; since Q2, decided 2026-11-07 by Zahary
Karadjov, gpu-server-002's load is recorded per round with no limit either,
its GPUs idle before each round), and each round's requests alternate the
conditions: utterance by utterance (in a seeded shuffled order), all three conditions back to back, the first
one rotating, so every comparison against `none` sees the same load. Each
request records its place in the round (`seq`). The figures are everyday-use
figures (guard.EVERYDAY_LABEL).

check_stt_prompt_results.py checks an export against all of this.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import random
import re
import statistics
import subprocess
import sys
import time
import wave
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "conductor"))

import guard  # noqa: E402
from screen import identifiers, stt_prompt  # noqa: E402

SCHEMA = "voice-poc.latency.stt-prompt.v1"
STT_URL = "http://gpu-server-002.home.arpa:8771"
STT_MODEL = "deepdml/faster-whisper-large-v3-turbo-ct2"  # the conductor bench's (bench.STT_MODEL)
SERVER_HOST = "gpu-server-002.home.arpa"
CONDITIONS = ("none", "screen", "other")
OTHER_SHIFT = 5
MAX_IDS = 40  # the conductor's --screen-ids default
SEED = 20261103
BOOTSTRAP = 10000
MIN_LATENCY_ROUNDS = 3
GPU_SETTLE = 5.0  # seconds between the last request and a round's "before" probe
# bench.BENCH_CACHE / "bench.lock" (LATENCY_CACHE moves it, as it moves the other benches' lock)
BENCH_LOCK = Path(os.environ.get("LATENCY_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/latency")) / "bench.lock"
CACHE = Path(os.environ.get("STT_PROMPT_CACHE", Path.home() / ".cache/agent-harbor/voice-poc/latency/stt-prompt"))

CRITERION = {
    "primary": "exact WER (identifiers are single tokens), corpus, condition screen against none",
    "tokens_exact": "lower case, split on whitespace, leading/trailing punctuation stripped from each token",
    "tokens_words": "speech/bench.py words(): lower case, '-' and every non [a-z0-9'] character a space",
    "identifier": "a reference token containing _ . - / or a capital after its first character",
    "transcript_used": "round 1 of each utterance and condition",
    "interval": f"95 % percentile bootstrap over utterances, {BOOTSTRAP} draws, seed {SEED}",
    "paired_test": "exact two-sided Wilcoxon signed-rank on per-utterance edit differences (zeros dropped, "
                   "midranks for ties)",
    "latency": f"request → transcript, rounds meeting guard.IdleThreshold only, at least {MIN_LATENCY_ROUNDS}; "
               "median per condition and the median of per-utterance paired differences, with the Wilcoxon test",
    "load": "WER at any m4 load (server-side transcripts); latency at the 4.0 threshold",
}

# Each screen: what OCR reads off one window, and what is said looking at it.
# Utterance: (id, say voice, what `say` speaks, the reference transcript).
SCREENS = [
    {"name": "editor-screen", "app": "Visual Studio Code", "title": "screen.py — conductor", "lines": [
        "def capped_item(snap: Snapshot, max_tokens: int, count: TokenCounter) -> CappedItem:",
        "    ids = snap.ids[:max_ids]",
        "    text = render(ids, sel, title, app)",
        "class ScreenContext:  # refreshes on speech start and on a focus change",
        "    def speech_started(self) -> None: self.request('speech_start')",
        "class HelperSources:  # ../screen-context/source.py",
        "def stt_prompt(ids, max_chars=STT_PROMPT_CHARS):",
        "Ln 214, Col 9  Python  conductor"], "utterances": [
        ("s1u1", "Samantha", "Open capped item and check max tokens.", "Open capped_item and check max_tokens."),
        ("s1u2", "Daniel", "Does Screen Context call speech started?", "Does ScreenContext call speech_started?"),
        ("s1u3", "Samantha", "Move stt prompt next to Helper Sources.", "Move stt_prompt next to HelperSources."),
        ("s1u4", "Daniel", "What is STT prompt chars set to?", "What is STT_PROMPT_CHARS set to?")]},
    {"name": "terminal-git", "app": "iTerm2", "title": "zsh — agent-harbor", "lines": [
        "$ git branch -a",
        "* voice-campaign",
        "  agents-to-dev-2026-10-30",
        "  remotes/origin/agents",
        "$ git log --oneline -3",
        "c580f4809 feat(voice-mode): start the brain on a stable partial",
        "$ repro ws status",
        "agent-harbor  voice-campaign  clean    reprobuild  dev  clean",
        "metacraft-dev-guidelines  latest  clean"], "utterances": [
        ("s2u1", "Daniel", "Merge origin agents into voice campaign.", "Merge origin/agents into voice-campaign."),
        ("s2u2", "Samantha", "Is reprobuild still on dev?", "Is reprobuild still on dev?"),
        ("s2u3", "Daniel", "Push agents to dev 2026 10 30.", "Push agents-to-dev-2026-10-30."),
        ("s2u4", "Samantha", "What changed in metacraft dev guidelines?", "What changed in metacraft-dev-guidelines?")]},
    {"name": "editor-rust", "app": "Cursor", "title": "lib.rs — ah-voice-core", "lines": [
        "use serde_json::Value;",
        "use tokio::sync::mpsc;",
        "pub struct VoiceCallResponder { session: AcpSession }",
        "impl VoiceCallResponder {",
        "    pub async fn spawn_session(&self, call_id: CallId) -> Result<AcpSession> {",
        "        let client = ah_rest_client::Client::new();",
        "[dependencies] ah-voice-core = { path = \"../ah-voice-core\" }"], "utterances": [
        ("s3u1", "Samantha", "Where does spawn session get the call ID?", "Where does spawn_session get the call_id?"),
        ("s3u2", "Daniel", "Add serde json to ah voice core.", "Add serde_json to ah-voice-core."),
        ("s3u3", "Samantha", "Voice Call Responder should hold the Acp Session.",
         "VoiceCallResponder should hold the AcpSession."),
        ("s3u4", "Daniel", "Replace the ah rest client call with tokio.", "Replace the ah_rest_client call with tokio.")]},
    {"name": "editor-brain", "app": "Visual Studio Code", "title": "brain.py — brain", "lines": [
        "DENIED_TOOLS = ('Bash', 'Edit', 'Write')",
        "class AcpAgent:",
        "    def open_turn(self, text) -> Turn:",
        "    def cancel_turn(self, turn):",
        "def describe_screen(e):",
        "def workspace_facts(cwd): return head_branch(cwd)",
        "Ln 388, Col 5  Python  brain"], "utterances": [
        ("s4u1", "Daniel", "Why is Bash in denied tools?", "Why is Bash in DENIED_TOOLS?"),
        ("s4u2", "Samantha", "Make open turn return before cancel turn runs.",
         "Make open_turn return before cancel_turn runs."),
        ("s4u3", "Daniel", "Call describe screen from describe.", "Call describe_screen from describe."),
        ("s4u4", "Samantha", "Does workspace facts read head branch?", "Does workspace_facts read head_branch?")]},
    {"name": "editor-talker", "app": "Visual Studio Code", "title": "server.py — talker", "lines": [
        "from onset import LeadingSilenceTrimmer, TrimSettings",
        "    async def on_response_cancel(self, ev):",
        "        self.session.x_prefill = 'incremental'",
        "def chunked_generate(model, first_chunk=14, wav_chunk=12):",
        "MODEL_REVISION = 'd59117d19ddb8a28a62f1b5f4e3b34ac48d510a4'",
        "Ln 702, Col 13  Python  talker"], "utterances": [
        ("s5u1", "Samantha", "Leading Silence Trimmer drops too much.", "LeadingSilenceTrimmer drops too much."),
        ("s5u2", "Daniel", "Log the cancel in on response cancel.", "Log the cancel in on_response_cancel."),
        ("s5u3", "Samantha", "Set x prefill to commit for this run.", "Set x_prefill to commit for this run."),
        ("s5u4", "Daniel", "Does chunked generate check the model revision?",
         "Does chunked_generate check the MODEL_REVISION?")]},
    {"name": "editor-guard", "app": "Visual Studio Code", "title": "guard.py — latency", "lines": [
        "class IdleThreshold:",
        "    load_fraction: float = 0.25",
        "    feed_lag_max: float = 0.1",
        "def talker_recovery(report: dict) -> dict:",
        "class BenchLock:  # flock on bench.lock",
        "def server_load(host: str, timeout: float = 20) -> dict:",
        "Ln 245, Col 7  Python  latency"], "utterances": [
        ("s6u1", "Daniel", "Raise load fraction in Idle Threshold.", "Raise load_fraction in IdleThreshold."),
        ("s6u2", "Samantha", "What does talker recovery count?", "What does talker_recovery count?"),
        ("s6u3", "Daniel", "Bench Lock is held by another session.", "BenchLock is held by another session."),
        ("s6u4", "Samantha", "Lower feed lag max and rerun server load.",
         "Lower feed_lag_max and rerun server_load.")]},
    {"name": "finder-workspace", "app": "Finder", "title": "voice-campaign", "lines": [
        "agent-harbor  ah-vm-image-templates  infra  metacraft-dev-guidelines",
        "nixpkgs  platform  reprobuild  reprobuild-pm  reproos",
        "reprobuild-llm-agent-packages  third-party  workspace-projects.md",
        "llm-api-proxy  repro-workspace.toml"], "utterances": [
        ("s7u1", "Samantha", "Open ah vm image templates.", "Open ah-vm-image-templates."),
        ("s7u2", "Daniel", "Is reprobuild pm on latest?", "Is reprobuild-pm on latest?"),
        ("s7u3", "Samantha", "Sync reprobuild llm agent packages.", "Sync reprobuild-llm-agent-packages."),
        ("s7u4", "Daniel", "Check the profiles in repro workspace dot toml.", "Check the profiles in repro-workspace.toml.")]},
    {"name": "spec-voice", "app": "Google Chrome", "title": "Voice-Channel.md — specs", "lines": [
        "## Abstract TranscriptionProvider Trait",
        "interface TranscriptionOptions { prompt?: string; word_timestamps?: boolean }",
        "| DomainErrorCorrector | Vocabulary matching (Levenshtein, Soundex/Metaphone) |",
        "See Milestones-Files.md and User-Onboarding.md",
        "GET /api/v1/voice/calls/{callId}/context"], "utterances": [
        ("s8u1", "Daniel", "Transcription Provider takes a prompt.", "TranscriptionProvider takes a prompt."),
        ("s8u2", "Samantha", "Where is Domain Error Corrector used?", "Where is DomainErrorCorrector used?"),
        ("s8u3", "Daniel", "Turn on word timestamps in Transcription Options.",
         "Turn on word_timestamps in TranscriptionOptions."),
        ("s8u4", "Samantha", "Link Milestones Files dot md from User Onboarding dot md.",
         "Link Milestones-Files.md from User-Onboarding.md.")]},
    {"name": "editor-webui", "app": "Visual Studio Code", "title": "VoiceCallPanel.tsx — webui", "lines": [
        "export function VoiceCallPanel({ callId }: Props) {",
        "  const session = useVoiceSession(callId);",
        "  const stream = await navigator.mediaDevices.getUserMedia({ audio: true });",
        "  session.onPartialTranscript((t) => setPartial(t));",
        "Ln 31, Col 22  TypeScript React"], "utterances": [
        ("s9u1", "Samantha", "Voice Call Panel should take the call ID.", "VoiceCallPanel should take the callId."),
        ("s9u2", "Daniel", "Does use Voice Session reconnect?", "Does useVoiceSession reconnect?"),
        ("s9u3", "Samantha", "Handle a refused get User Media.", "Handle a refused getUserMedia."),
        ("s9u4", "Daniel", "On Partial Transcript fires too often.", "onPartialTranscript fires too often.")]},
    {"name": "terminal-fleet", "app": "iTerm2", "title": "ssh — gpu-server-002", "lines": [
        "$ docker ps --format '{{.Names}}'",
        "voice-talker  voice-stt  voice-tts",
        "$ systemctl status llm-serve",
        "llm-serve.service: inactive (dead)",
        "$ ssh macbook-2012.home.arpa systemctl status llm-api-proxy",
        "kokoro-fastapi-gpu  speaches"], "utterances": [
        ("s10u1", "Daniel", "Restart voice stt on gpu server 002.", "Restart voice-stt on gpu-server-002."),
        ("s10u2", "Samantha", "Leave llm serve stopped for now.", "Leave llm-serve stopped for now."),
        ("s10u3", "Daniel", "Is llm api proxy up on macbook 2012?", "Is llm-api-proxy up on macbook-2012?"),
        ("s10u4", "Samantha", "Pull the new kokoro fastapi image.", "Pull the new kokoro-fastapi image.")]},
]


# --------------------------------------------------------------------------
# the prompts the conductor would send
# --------------------------------------------------------------------------


def screen_prompt(scr: dict) -> str | None:
    """The conductor's prompt for a screen: its identifiers, the first MAX_IDS, as screen.stt_prompt."""
    return stt_prompt(identifiers(scr["lines"])[:MAX_IDS])


def prompt_for(i: int, condition: str) -> str | None:
    if condition == "none":
        return None
    if condition == "screen":
        return screen_prompt(SCREENS[i])
    if condition == "other":
        return screen_prompt(SCREENS[(i + OTHER_SHIFT) % len(SCREENS)])
    raise ValueError(condition)


def utterances() -> list[dict]:
    return [{"id": u[0], "screen": i, "voice": u[1], "spoken": u[2], "ref": u[3]}
            for i, scr in enumerate(SCREENS) for u in scr["utterances"]]


# --------------------------------------------------------------------------
# scoring
# --------------------------------------------------------------------------

PUNCT = ".,;:!?\"'()[]{}"


def tokens_exact(s: str) -> list[str]:
    out = []
    for t in s.split():
        t = t.strip(PUNCT)
        if t:
            out.append(t.lower())
    return out


def tokens_words(s: str) -> list[str]:
    """speech/bench.py words()."""
    return re.sub(r"[^a-z0-9' ]", " ", s.lower().replace("-", " ")).split()


def edits(ref: list[str], hyp: list[str]) -> int:
    """Levenshtein distance over tokens (substitutions, insertions, deletions)."""
    d = list(range(len(hyp) + 1))
    for i in range(1, len(ref) + 1):
        prev, d[0] = d[0], i
        for j in range(1, len(hyp) + 1):
            cur = min(d[j] + 1, d[j - 1] + 1, prev + (ref[i - 1] != hyp[j - 1]))
            prev, d[j] = d[j], cur
    return d[len(hyp)]


def is_identifier(token: str) -> bool:
    """snake_case, kebab-case, a.b, a/b, or a capital after the first character (CamelCase, ALL_CAPS)."""
    return bool(re.search(r"[_./-]", token) or re.search(r"[A-Z]", token[1:]))


def ref_identifiers(ref: str) -> list[str]:
    return [t.lower() for t in (x.strip(PUNCT) for x in ref.split()) if t and is_identifier(t)]


def score(ref: str, hyp: str) -> dict:
    re_, he = tokens_exact(ref), tokens_exact(hyp)
    rw, hw = tokens_words(ref), tokens_words(hyp)
    ids = ref_identifiers(ref)
    hyp_set = set(he)
    return {"ref_exact": len(re_), "edits_exact": edits(re_, he), "ref_words": len(rw), "edits_words": edits(rw, hw),
            "ids": len(ids), "ids_hit": sum(1 for t in ids if t in hyp_set)}


# --------------------------------------------------------------------------
# statistics
# --------------------------------------------------------------------------


def wilcoxon_p(diffs: list[float]) -> float:
    """Exact two-sided Wilcoxon signed-rank p-value: zero differences dropped,
    tied |d| get midranks, and the null distribution of the positive rank
    sum is enumerated exactly (by dynamic programming over doubled ranks,
    which are integers). 1.0 when every difference is zero."""
    d = [x for x in diffs if x != 0]
    n = len(d)
    if n == 0:
        return 1.0
    order = sorted(range(n), key=lambda i: abs(d[i]))
    ranks2 = [0] * n  # doubled midranks
    i = 0
    while i < n:
        j = i
        while j + 1 < n and abs(d[order[j + 1]]) == abs(d[order[i]]):
            j += 1
        for k in range(i, j + 1):
            ranks2[order[k]] = i + j + 2  # 2 × the midrank of positions i..j (1-based)
        i = j + 1
    w = sum(r for r, x in zip(ranks2, d) if x > 0)
    total = sum(ranks2)
    counts = {0: 1}
    for r in ranks2:
        nxt = dict(counts)
        for s, c in counts.items():
            nxt[s + r] = nxt.get(s + r, 0) + c
        counts = nxt
    mean = total / 2
    dev = abs(w - mean)
    extreme = sum(c for s, c in counts.items() if abs(s - mean) >= dev - 1e-9)
    return min(1.0, extreme / 2 ** n)


def bootstrap_ci(n: int, stat, draws: int | None = None, seed: int = SEED) -> list[float]:
    """95 % percentile interval of stat(indices) over `draws` resamples of range(n)."""
    draws = BOOTSTRAP if draws is None else draws
    rng = random.Random(seed)
    vals = sorted(stat([rng.randrange(n) for _ in range(n)]) for _ in range(draws))
    return [round(vals[int(0.025 * draws)], 4), round(vals[int(0.975 * draws) - 1], 4)]


def corpus(scores: list[dict], edits_key: str, ref_key: str, idx=None) -> float:
    idx = range(len(scores)) if idx is None else idx
    e = sum(scores[i][edits_key] for i in idx)
    r = sum(scores[i][ref_key] for i in idx)
    return e / r if r else 0.0


def summarize(records: list[dict], utts: list[dict] | None = None, conditions: tuple = CONDITIONS,
              draws: int | None = None) -> dict:
    """WER per condition and paired against the first condition (`none`), from
    each record's round-1 transcript. `utts`, `conditions` and `draws` default
    to this bench's own (utterances(), CONDITIONS, BOOTSTRAP); vuc_t1_bench.py
    passes its contexts' utterances and conditions."""
    utts = utterances() if utts is None else utts
    by = {(r["id"], r["condition"]): r for r in records}
    scores = {c: [by[(u["id"], c)]["score"] for u in utts] for c in conditions}
    n = len(utts)
    out: dict = {"utterances": n, "conditions": {}, "paired": {}}
    for c in conditions:
        s = scores[c]
        ids = sum(x["ids"] for x in s)
        out["conditions"][c] = {
            "wer_exact": round(corpus(s, "edits_exact", "ref_exact"), 4),
            "wer_exact_ci95": bootstrap_ci(n, lambda idx, s=s: corpus(s, "edits_exact", "ref_exact", idx), draws),
            "wer_words": round(corpus(s, "edits_words", "ref_words"), 4),
            "wer_words_ci95": bootstrap_ci(n, lambda idx, s=s: corpus(s, "edits_words", "ref_words", idx), draws),
            "identifier_recall": round(sum(x["ids_hit"] for x in s) / ids, 4) if ids else None,
            "identifiers": ids,
            "perfect_utterances": sum(1 for x in s if x["edits_exact"] == 0),
        }
    base = scores[conditions[0]]
    for c in conditions[1:]:
        s = scores[c]
        for metric, ek, rk in (("exact", "edits_exact", "ref_exact"), ("words", "edits_words", "ref_words")):
            diffs = [s[i][ek] - base[i][ek] for i in range(n)]
            out["paired"][f"{c}-{conditions[0]} {metric}"] = {
                "wer_difference": round(corpus(s, ek, rk) - corpus(base, ek, rk), 4),
                "ci95": bootstrap_ci(n, lambda idx, s=s, ek=ek, rk=rk: corpus(s, ek, rk, idx) - corpus(base, ek, rk, idx),
                                     draws),
                "better": sum(1 for d in diffs if d < 0), "worse": sum(1 for d in diffs if d > 0),
                "same": sum(1 for d in diffs if d == 0),
                "wilcoxon_p": round(wilcoxon_p(diffs), 6),
            }
    return out


def alternating_plan(utts: list[dict], rng: random.Random, conditions: tuple = CONDITIONS) -> list[tuple[str, str]]:
    """m1-mini mode's request order for one round: the utterances in a
    shuffled order, each with its three conditions back to back, the first
    condition rotating from one utterance to the next."""
    ids = [u["id"] for u in utts]
    rng.shuffle(ids)
    n = len(conditions)
    return [(uid, conditions[(i + j) % n]) for i, uid in enumerate(ids) for j in range(n)]


def alternation_problems(records: list[dict], rounds: int, conditions: tuple = CONDITIONS) -> list[str]:
    """Why the requests of each round were not made in alternating_plan's shape
    (from each request's `seq`): every run of len(CONDITIONS) consecutive
    requests is one utterance under every condition, and each condition comes
    first in a share of those runs."""
    problems = []
    n = len(conditions)
    for rnd in range(1, rounds + 1):
        reqs = sorted(((q.get("seq"), rec["id"], rec["condition"]) for rec in records
                       for q in rec.get("requests") or [] if q.get("round") == rnd),
                      key=lambda x: (x[0] is None, x[0] if x[0] is not None else 0))
        if any(q[0] is None for q in reqs) or [q[0] for q in reqs] != list(range(len(reqs))):
            problems.append(f"round {rnd}: requests without a complete seq 0..{len(reqs) - 1}")
            continue
        firsts = {c: 0 for c in conditions}
        for i in range(0, len(reqs), n):
            group = reqs[i:i + n]
            if len({g[1] for g in group}) != 1 or sorted(g[2] for g in group) != sorted(conditions):
                problems.append(f"round {rnd}: requests {i}-{i + n - 1} are not one utterance under every condition")
                break
            firsts[group[0][2]] += 1
        else:
            if min(firsts.values()) < len(reqs) // n // n:
                problems.append(f"round {rnd}: the first condition does not rotate ({firsts})")
    return problems


def round_reasons(rnd: dict, threshold: guard.IdleThreshold) -> list[str]:
    """Why a round's latency does not count (guard.IdleThreshold on both hosts, before and after)."""
    return (threshold.host_reasons(rnd.get("load_before"), "before") + threshold.host_reasons(rnd.get("load_after"), "after")
            + threshold.server_reasons(rnd.get("server_before"), "before", check_gpu=True)
            + threshold.server_reasons(rnd.get("server_after"), "after", check_gpu=False))


def latency(records: list[dict], rounds: list[dict], threshold: guard.IdleThreshold) -> dict:
    """Request → transcript per condition, from the rounds that meet the threshold
    (status "measured"), else every round as diagnostics (status "blocked")."""
    ok = [r["round"] for r in rounds if not round_reasons(r, threshold)]
    status = "measured" if len(ok) >= MIN_LATENCY_ROUNDS else "blocked"
    use = set(ok) if status == "measured" else {r["round"] for r in rounds}
    utts = utterances()
    by = {(r["id"], r["condition"]): r for r in records}
    out: dict = {"status": status, "accepted_rounds": ok, "rounds_used": sorted(use),
                 "min_rounds": MIN_LATENCY_ROUNDS, "conditions": {}, "paired": {}}
    per = {c: {u["id"]: [x["secs"] for x in by[(u["id"], c)]["requests"] if x["round"] in use] for u in utts}
           for c in CONDITIONS}
    for c in CONDITIONS:
        allv = sorted(v for vs in per[c].values() for v in vs)
        if not allv:
            continue
        q = statistics.quantiles(allv, n=4) if len(allv) > 1 else [allv[0]] * 3
        out["conditions"][c] = {"n": len(allv), "median": round(statistics.median(allv), 4),
                                "iqr": [round(q[0], 4), round(q[2], 4)], "max": round(allv[-1], 4)}
    for c in CONDITIONS[1:]:
        diffs = [statistics.median(per[c][u["id"]]) - statistics.median(per["none"][u["id"]])
                 for u in utts if per[c][u["id"]] and per["none"][u["id"]]]
        if diffs:
            out["paired"][f"{c}-none"] = {"n": len(diffs), "median_difference": round(statistics.median(diffs), 4),
                                          "wilcoxon_p": round(wilcoxon_p([round(d, 4) for d in diffs]), 6)}
    return out


# --------------------------------------------------------------------------
# the run
# --------------------------------------------------------------------------


def wav_for(u: dict) -> Path:
    """`say -o` the utterance (16 kHz PCM16 WAV; nothing is played aloud)."""
    CACHE.joinpath("wavs").mkdir(parents=True, exist_ok=True)
    p = CACHE / "wavs" / f"{u['id']}-{u['voice']}.wav"
    if not p.exists():
        subprocess.run(["say", "-v", u["voice"], "-o", str(p), "--data-format=LEI16@16000", u["spoken"]], check=True)
    return p


def pcm_of(path: Path) -> tuple[bytes, float]:
    with wave.open(str(path)) as w:
        assert w.getframerate() == 16000 and w.getsampwidth() == 2 and w.getnchannels() == 1, path
        frames = w.readframes(w.getnframes())
        return frames, w.getnframes() / w.getframerate()


async def run(args, threshold: guard.IdleThreshold | None = None) -> dict:
    from stt import HttpSTT

    stt = HttpSTT(args.stt_url, args.stt_model)
    utts = utterances()
    audio = {u["id"]: pcm_of(wav_for(u)) for u in utts}
    records = {(u["id"], c): {"id": u["id"], "screen": u["screen"], "condition": c, "prompt": prompt_for(u["screen"], c),
                              "ref": u["ref"], "spoken": u["spoken"], "voice": u["voice"],
                              "audio_secs": round(audio[u["id"]][1], 3), "requests": []}
               for u in utts for c in CONDITIONS}
    rounds = []
    rng = random.Random(SEED)
    alternate = isinstance(threshold, guard.EverydayThreshold)
    try:
        await stt.warm()
        for rnd in range(1, args.repeat + 1):
            # Let the GPU settle first: nvidia-smi's utilization covers the last
            # sample period, which would otherwise show this bench's own warm-up
            # or previous round as another job.
            await asyncio.sleep(GPU_SETTLE)
            info = {"round": rnd, "load_before": guard.host_load(), "server_before": guard.server_load(SERVER_HOST),
                    "started": round(time.time(), 3)}
            stop = threshold.stop_reasons(info["load_before"]) if threshold is not None else []
            if stop:
                raise SystemExit(f"stopped before round {rnd}: {'; '.join(stop)}")
            print(f"round {rnd}: {info['load_before'].get('host', 'conductor')} load {info['load_before']['loadavg'][0]:.2f}, "
                  f"{SERVER_HOST} {info['server_before'].get('loadavg', ['?'])[0]}", flush=True)
            if alternate:
                plan = alternating_plan(utts, rng)  # m1-mini: A/B/C back to back under the same load
            else:
                plan = [(u["id"], c) for u in utts for c in CONDITIONS]
                rng.shuffle(plan)  # interleaved: no condition always runs first, or warm
            for seq, (uid, c) in enumerate(plan):
                rec = records[(uid, c)]
                load1 = os.getloadavg()[0]
                t0 = time.perf_counter()
                text = await (stt.transcribe(audio[uid][0], prompt=rec["prompt"]) if rec["prompt"]
                              else stt.transcribe(audio[uid][0]))
                secs = time.perf_counter() - t0
                req = {"round": rnd, "secs": round(secs, 4), "text": text, "m4_load1": round(load1, 2)}
                if alternate:
                    req["seq"] = seq  # the field keeps its name: it is the conductor host's 1-min load
                rec["requests"].append(req)
            info.update(load_after=guard.host_load(), server_after=guard.server_load(SERVER_HOST),
                        finished=round(time.time(), 3))
            rounds.append(info)
            print(f"  done: {info['load_after'].get('host', 'conductor')} load {info['load_after']['loadavg'][0]:.2f}",
                  flush=True)
    finally:
        await stt.close()
    out = list(records.values())
    for rec in out:
        first = next(r for r in rec["requests"] if r["round"] == 1)
        rec["transcript"] = first["text"]
        rec["score"] = score(rec["ref"], rec["transcript"])
        rec["repeats_differ"] = sum(1 for r in rec["requests"] if r["text"] != first["text"])
    return {"records": out, "rounds": rounds}


def build_export(records: list[dict], rounds: list[dict], meta: dict,
                 threshold: guard.IdleThreshold | None = None) -> dict:
    threshold = threshold or guard.IdleThreshold()
    everyday = isinstance(threshold, guard.EverydayThreshold)
    return {"schema": SCHEMA, "meta": meta, "criterion": CRITERION, "threshold": threshold.as_dict(),
            "host_mode": "m1-mini" if everyday else "m4", "order": "alternating" if everyday else "shuffled",
            "screens": [{"name": s["name"], "app": s["app"], "title": s["title"], "lines": s["lines"],
                         "prompt": screen_prompt(s)} for s in SCREENS],
            "conditions": list(CONDITIONS), "rounds": rounds, "records": records,
            "summary": summarize(records), "latency": latency(records, rounds, threshold),
            "repeats_differ": sum(r["repeats_differ"] for r in records)}


def markdown(export: dict, stem: str) -> str:
    s, lat = export["summary"], export["latency"]
    m = export["meta"]
    everyday = export.get("host_mode") == "m1-mini"
    # The transcripts quoted below are STT output, misheard words included: not for the spell checker.
    lines = ["<!-- cspell:disable -->", "", f"# STT prompt: on-screen identifiers ({stem})", "",
             f"voice-stt `{m['stt_url']}` ({m['stt_model']}), {s['utterances']} identifier-heavy utterances "
             f"(macOS say, voices Samantha and Daniel) over {len(export['screens'])} screens, "
             f"{len(export['rounds'])} rounds; bench: stt_prompt_bench.py; check: check_stt_prompt_results.py.", "",
             *([f"**{guard.EVERYDAY_LABEL}**", ""] if everyday else []),
             "## Validity", "",
             ("WER comes from the server's transcripts (greedy decoding at temperature 0 on gpu-server-002's GPU), "
              "which the conductor host's CPU load cannot change. m1-mini everyday mode: its load and memory pressure "
              "are recorded for every round (and its 1-min load for every request), no load limit applies, and "
              + ("gpu-server-002 must meet guard.IdleThreshold's talker-host part"
                 if export["threshold"].get("server_load_fraction") is not None else
                 "gpu-server-002's 1-min load is recorded for every round beside m1-mini's, with no limit "
                 "(decided 2026-11-07 by Zahary Karadjov), its GPUs idle before the round") + "; each round alternates the "
              "conditions utterance by utterance (the first one rotating), so they see the same load. At least "
              f"{MIN_LATENCY_ROUNDS} such rounds give the latency." if everyday else
              "WER comes from the server's transcripts (greedy decoding at temperature 0 on gpu-server-002's GPU), "
              "which m4's CPU load cannot change, so the WER rounds count at any m4 load; it is recorded below. "
              f"Latency counts only from rounds that meet guard.IdleThreshold on both hosts (m4 ≤ "
              f"{export['threshold']['load_fraction']} × CPUs), at least {MIN_LATENCY_ROUNDS} of them."), "",
             ("| round | m1-mini load before | m1-mini load after | m1-mini memory | gpu-server-002 load before | "
              "after | GPUs busy before | latency counts |" if everyday else
              "| round | m4 load before | m4 load after | m4 memory | gpu-server-002 load before | after | "
              "GPUs busy before | latency counts |"), "|-|-|-|-|-|-|-|-|"]
    thr = guard.threshold_from_dict(export["threshold"])
    for r in export["rounds"]:
        sb, sa = r["server_before"], r["server_after"]
        gpus = " ".join(f"{g['index']}:{g['util_pct']}%" for g in sb.get("gpus", []))
        why = round_reasons(r, thr)
        lines.append(f"| {r['round']} | {r['load_before']['loadavg'][0]:.2f} | {r['load_after']['loadavg'][0]:.2f} | "
                     f"{r['load_before'].get('memory_pressure')}/{r['load_after'].get('memory_pressure')} | "
                     f"{sb.get('loadavg', ['?'])[0]} | {sa.get('loadavg', ['?'])[0]} | {gpus} | "
                     f"{'yes' if not why else 'no: ' + '; '.join(why)} |")
    lines += ["", f"Transcripts that differed between rounds: {export['repeats_differ']} of "
              f"{sum(len(r['requests']) - 1 for r in export['records'])} repeats.", "",
              "## Word error rate", "",
              "| condition | exact WER (95 % CI) | word WER (95 % CI) | identifier recall | utterances exact |",
              "|-|-|-|-|-|"]
    for c, v in s["conditions"].items():
        lines.append(f"| {c} | {v['wer_exact']:.3f} ({v['wer_exact_ci95'][0]:.3f}-{v['wer_exact_ci95'][1]:.3f}) | "
                     f"{v['wer_words']:.3f} ({v['wer_words_ci95'][0]:.3f}-{v['wer_words_ci95'][1]:.3f}) | "
                     f"{v['identifier_recall']:.3f} ({v['identifiers']}) | {v['perfect_utterances']}/{s['utterances']} |")
    lines += ["", "| paired against none | WER difference (95 % CI) | better / worse / same | Wilcoxon p |", "|-|-|-|-|"]
    for k, v in s["paired"].items():
        lines.append(f"| {k} | {v['wer_difference']:+.3f} ({v['ci95'][0]:+.3f} to {v['ci95'][1]:+.3f}) | "
                     f"{v['better']} / {v['worse']} / {v['same']} | {v['wilcoxon_p']:.4g} |")
    lines += ["", f"## Latency (request → transcript): {lat['status'].upper()}", ""]
    if lat["status"] == "blocked":
        lines.append(f"Only {len(lat['accepted_rounds'])} of {len(export['rounds'])} rounds met the idle threshold "
                     f"(at least {MIN_LATENCY_ROUNDS} needed); the numbers below are from every round, diagnostics "
                     "only, not a result.")
        lines.append("")
    lines += ["| condition | requests | median s | IQR s | max s |", "|-|-|-|-|-|"]
    for c, v in lat["conditions"].items():
        lines.append(f"| {c} | {v['n']} | {v['median']:.3f} | {v['iqr'][0]:.3f}-{v['iqr'][1]:.3f} | {v['max']:.3f} |")
    lines += ["", "| paired against none | utterances | median difference s | Wilcoxon p |", "|-|-|-|-|"]
    for k, v in lat["paired"].items():
        lines.append(f"| {k} | {v['n']} | {v['median_difference']:+.3f} | {v['wilcoxon_p']:.4g} |")
    lines += ["", "## Errors without the prompt that the prompt fixed, and the reverse", ""]
    by = {(r["id"], r["condition"]): r for r in export["records"]}
    for u in utterances():
        a, b = by[(u["id"], "none")], by[(u["id"], "screen")]
        if a["score"]["edits_exact"] != b["score"]["edits_exact"]:
            lines.append(f"- {u['id']} ref {u['ref']!r}: none {a['transcript']!r} ({a['score']['edits_exact']}), "
                         f"screen {b['transcript']!r} ({b['score']['edits_exact']})")
    return "\n".join(lines) + "\n"


def write_export(export: dict, stem: Path) -> None:
    stem.parent.mkdir(parents=True, exist_ok=True)
    Path(f"{stem}.json").write_text(json.dumps(export, indent=1, ensure_ascii=False) + "\n")
    Path(f"{stem}.md").write_text(markdown(export, stem.name))


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repeat", type=int, default=3)
    ap.add_argument("--stt-url", default=STT_URL)
    ap.add_argument("--stt-model", default=STT_MODEL)
    ap.add_argument("--export", required=True, metavar="STEM", help="write STEM.json and STEM.md")
    ap.add_argument("--host-mode", choices=guard.HOST_MODES, default="m4",
                    help="m4 (idle host, guard.IdleThreshold; the default) or m1-mini (everyday load, "
                         "guard.EverydayThreshold; the conditions alternate within each round)")
    args = ap.parse_args(argv)
    threshold = guard.threshold_for(args.host_mode)
    # One bench per host: the latency benches' lock (they share voice-stt and m4).
    with guard.BenchLock(BENCH_LOCK, sys.argv):
        started = time.time()
        res = asyncio.run(run(args, threshold))
        meta = {"host": os.uname().nodename, "started": round(started, 3), "finished": round(time.time(), 3),
                "stt_url": args.stt_url, "stt_model": args.stt_model, "repeat": args.repeat, "argv": sys.argv[1:]}
        export = build_export(res["records"], res["rounds"], meta, threshold)
        write_export(export, Path(args.export))
    s = export["summary"]
    for c, v in s["conditions"].items():
        print(f"{c:>6}: exact WER {v['wer_exact']:.3f} {v['wer_exact_ci95']}, word WER {v['wer_words']:.3f}, "
              f"identifier recall {v['identifier_recall']}")
    for k, v in s["paired"].items():
        print(f"{k}: {v['wer_difference']:+.3f} {v['ci95']} p={v['wilcoxon_p']:.4g}")
    print(f"latency: {export['latency']['status']}; wrote {args.export}.json and .md")
    return 0


if __name__ == "__main__":
    sys.exit(main())
