# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The staged call's brief (VUC-D1.1): real work, infra#2492.

The operator asked for a brief about something real that he knows well
(answers of 2026-11-25), so that he can judge the talker's accuracy: infra
PR 2492, "build the voice talker from a pinned revision", the redeploy that
VUC-C9's M12 cell waits on, queued for hours at each stage on the
self-hosted runner pool. Written in the VUC-C1 template
(../brief/template.py), in two variants: an urgent call (it rings; the
talker opens with why now) and a call request.

Every fact carries its source, and every time and identifier is checked
against sources/infra-2492.json, the PR as `gh pr view` showed it when the
brief was written (tests/test_demo_brief.py). Times are local (EET). CI
moves on after that moment, which is what the brief's "as of" and its Not
known say: a question about the PR's state now goes to the thinking
assistant.

The talker summary is hand-written, not produced by ../brief/writer.py, so
the demo is deterministic. It carries the Expected questions with their
answers (Voice-Channel.md, Live Responder Prompt Contract; VUC-C9's C9-4)
and states the facts without their sources.
"""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "brief"))

import plain as plain_layer  # noqa: E402
from template import Brief, ExpectedQuestion, Option, Question, WhyNow  # noqa: E402

KINDS = ("urgent", "call_request")

# Local times (EET) from sources/infra-2492.json; the test recomputes each.
TIMES = {
    "as_of": "23:42",
    "opened": "14:53",
    "initial_comment": "02:20",
    "shard_matrix": ("08:27", "08:36"),
    "eval_matrix_linux": ("14:26", "15:52"),
    "eval_matrix_darwin": ("15:37", "16:11"),
    "merge_matrices": "23:39",
}

PR = "metacraft-labs/infra PR 2492"
SNAPSHOT = "sources/infra-2492.json"

# The call's STT prompt (Voice-Channel.md, The call brief: "The brief's
# identifiers are the ASR prompt for the call").
IDENTIFIERS = (
    "infra#2492",
    "gpu-server-002",
    "voice-talker-image",
    "x_text_decoding",
    "gpu-server-002-voice-talker-decoding",
    "dcdab571c7d",
    "deploy.sh",
    "VUC-C9",
    "M12",
)

TITLE = "The voice talker's redeploy, infra#2492, has queued on CI for a day and a half"

SITUATION = (
    f"Infra PR 2492, \"feat(gpu-server-002): build the voice talker from a pinned revision\", was opened on "
    f"24 November at {TIMES['opened']}. It redeploys gpu-server-002's voice talker with a new per-session setting, "
    "x_text_decoding, which the greedy-decoding cell of the nudging study (VUC-C9, M12) needs. Its checks have "
    "queued for hours before each stage on the self-hosted runner pool; nothing has failed. As of "
    f"25 November {TIMES['as_of']}, its last jobs, Merge matrices for Linux and for Darwin, have been running since "
    f"{TIMES['merge_matrices']}."
)

WHY_NOW = WhyNow(
    reason="fleet_blocked",
    text="The nudging study's last cell and the call demo's GPU windows both wait on this one redeploy.",
    cost_of_waiting="Every further half day in the queue holds VUC-C9's M12 and the demo's smoke run.",
)

QUESTIONS = [
    Question(
        question="How should the greedy-decoding cell, M12, get its talker?",
        options=[
            Option("A", "Wait for infra#2492 to land and deploy through gpu-server-002's config, as approved."),
            Option("B", "VMP deploys the talker image by hand with deploy.sh for the cell, and infra#2492 "
                        "reconciles it when it lands."),
            Option("C", "Drop the greedy-decoding cell from the study."),
        ],
        recommendation="A",
        reason="The redeploy was approved to go through the host's config by PR, and nothing has failed: "
               "the wait is the queue, not the change.",
    ),
]

EXPECTED = [
    ExpectedQuestion(
        "What does the PR change?",
        "gpu-server-002's voice-talker image is built by a systemd unit, voice-talker-image, from a pinned "
        "agent-harbor revision, and the talker gets the per-session setting x_text_decoding, whose default keeps "
        "today's sampling.",
    ),
    ExpectedQuestion("Which revision does it pin?", "agent-harbor agents dcdab571c7d."),
    ExpectedQuestion(
        "Has any check failed?",
        f"No. As of {TIMES['as_of']}, every finished check succeeded or was skipped.",
    ),
    ExpectedQuestion(
        "Which job is it on?",
        f"Merge matrices, for Linux and for Darwin, running since {TIMES['merge_matrices']} on 25 November.",
    ),
    ExpectedQuestion(
        "How long did it wait in the queue?",
        f"About six to seven and a half hours before each stage: the initial comment came at "
        f"{TIMES['initial_comment']}, the shard matrix started at {TIMES['shard_matrix'][0]}, the evaluation matrix "
        f"at {TIMES['eval_matrix_linux'][0]}, and Merge matrices at {TIMES['merge_matrices']}.",
    ),
    ExpectedQuestion("Who approved the redeploy?", "You did, on 24 November: the talker change and its redeploy "
                                                   "through the host's config, by PR."),
    ExpectedQuestion("Has anyone reviewed it?", "No review is recorded on the PR."),
    ExpectedQuestion("What does it leave alone?", "voice-stt, voice-tts, voice-containers.service, and llm-serve, "
                                                  "which stays stopped."),
    ExpectedQuestion("Why is the runner pool saturated?", "Not known."),
    ExpectedQuestion("When will it land?", "Not known: Merge matrices was still running at "
                                           f"{TIMES['as_of']}."),
]

# Facts: (text, source). The Markdown shows the source after each fact; the
# talker hears the facts alone.
FACTS: dict[str, list[tuple[str, str]]] = {
    "repositories": [
        ("metacraft-labs/infra PR 2492, \"feat(gpu-server-002): build the voice talker from a pinned revision\", "
         "branch gpu-server-002-voice-talker-decoding into live, 1 commit", SNAPSHOT),
        ("It pins agent-harbor agents dcdab571c7d, through the new flake input agent-harbor-voice-talker "
         "(source only)", f"{PR}, body"),
    ],
    "files": [
        ("Until now the image was built by hand with agent-harbor's PoC/voice-mode/talker/gpu/deploy.sh",
         f"{PR}, body"),
        ("After the deploy the talker's sources are server.py c7db7e8a3247 and minicpm.py f959b4a9962c; "
         "onset.py is unchanged", f"{PR}, body"),
    ],
    "identifiers": [
        ("The systemd unit voice-talker-image builds the image; the container keeps GPU 0, port 8770 and "
         "TALKER_NICE=-20", f"{PR}, body"),
        ("The new per-session setting is x_text_decoding; its default keeps today's sampling", f"{PR}, body"),
        ("It is for VUC-C9's nudging study, cell M12", f"{PR}, body"),
    ],
    "figures": [
        (f"Opened 24 November {TIMES['opened']}", SNAPSHOT),
        (f"Initial comment 25 November {TIMES['initial_comment']}", f"{SNAPSHOT}, check ci / post-initial-comment"),
        (f"Shard matrix 25 November {TIMES['shard_matrix'][0]}-{TIMES['shard_matrix'][1]}",
         f"{SNAPSHOT}, check ci / shard-matrix"),
        (f"Evaluation matrix: Linux, 26 shards, {TIMES['eval_matrix_linux'][0]}-{TIMES['eval_matrix_linux'][1]}; "
         f"Darwin, 4 shards, {TIMES['eval_matrix_darwin'][0]}-{TIMES['eval_matrix_darwin'][1]}",
         f"{SNAPSHOT}, checks ci / eval-matrix and ci-darwin / eval-matrix"),
        (f"Merge matrices, Linux and Darwin, running since {TIMES['merge_matrices']}, as of {TIMES['as_of']}",
         f"{SNAPSHOT}, checks ci / Merge matrices and ci-darwin / Merge matrices"),
        ("No finished check failed; no review is recorded", f"{SNAPSHOT}, statusCheckRollup and reviewDecision"),
    ],
    "other": [
        ("The operator approved the talker change and its redeploy through the host's config, by PR, on "
         "24 November", f"{PR}, body"),
        ("It leaves voice-stt, voice-tts and voice-containers.service untouched; llm-serve stays stopped",
         f"{PR}, body"),
    ],
}

# The brief in plain words (../brief/plain.py), what the talker speaks from
# first (the operator's verdict after window 2, 2026-11-26: why the decision
# matters and what it consists of, not PR numbers). Hand-written, as the
# rest of the brief; plain.validate() checks it names no identifier.
PLAIN = plain_layer.Plain(
    situation=("The change that updates the voice server, so it can run the study's last test, has been stuck "
               "in the shared test queue for about a day and a half. Nothing in it has failed: it is waiting its "
               "turn, a few hours before each stage."),
    why_it_matters=("Two things you care about wait on it: the last test of the voice-nudging study, and the "
                    "test runs of this very call demo. Every extra half day in the queue holds both."),
    options=[
        plain_layer.PlainOption("A", "Keep waiting. The update goes in the way you approved, through the "
                                     "server's checked configuration, but it could take another day."),
        plain_layer.PlainOption("B", "Someone installs the update on the voice server by hand today, so the "
                                     "study can go on now, and the queued change catches the record up when "
                                     "it lands. Faster, but for a while the server is not what its "
                                     "configuration says."),
        plain_layer.PlainOption("C", "Drop that last test from the study. Nothing waits any more, but the "
                                     "study loses one of its comparisons."),
    ],
    recommendation=("Keep waiting: you approved going through the checked configuration, and nothing is "
                    "wrong with the change, the delay is only the queue."),
)

NOT_KNOWN = [
    "Why the self-hosted runner pool is saturated.",
    f"The PR's state after {TIMES['as_of']} on 25 November: when Merge matrices ends, and when it lands.",
    "Whether a review is needed before it merges.",
]


def brief(kind: str) -> Brief:
    """The brief for a call of `kind` ("urgent" or "call_request")."""
    if kind not in KINDS:
        raise ValueError(f"kind {kind!r} is not one of {', '.join(KINDS)}")
    return Brief(
        title=TITLE,
        kind=kind,
        situation=SITUATION,
        questions=QUESTIONS,
        facts={group: [f"{text} (source: {source})" for text, source in items] for group, items in FACTS.items()},
        not_known=NOT_KNOWN,
        why_now=WHY_NOW if kind == "urgent" else None,
        expected_questions=EXPECTED,
    )


def markdown(kind: str) -> str:
    """The brief as the thinking assistant's first prompt and the call's context resource:
    the plain words first, then the VUC-C1 template's sections."""
    return plain_layer.render(brief(kind), PLAIN)


def talker_summary(kind: str) -> str:
    """The brief's summary for the talker: short declarative sentences, sent
    as a conversation item while the user is silent (BRIEF_ITEM in
    ../conductor/talker_prompts.py). Facts without their sources."""
    b = brief(kind)
    q = b.questions[0]
    parts = ["This call is about infra pull request 2492, the voice talker's redeploy, which has queued on CI.",
             b.situation]
    if b.why_now is not None:
        parts.append(f"Why now: {b.why_now.text} {b.why_now.cost_of_waiting}")
    parts.append(f"The user must decide: {q.question}")
    parts += [f"Option {o.label}: {o.description}" for o in q.options]
    parts.append(f"The recommendation is option {q.recommendation}, because {q.reason[0].lower()}{q.reason[1:]}")
    parts.append("Expected questions, with their answers:")
    parts += [f"Q: {e.question} A: {e.answer}" for e in b.expected_questions]
    parts.append("Facts: " + " ".join(f"{text}." for items in FACTS.values() for text, _ in items))
    parts.append("Not known: " + " ".join(b.not_known))
    # The plain words lead (../brief/plain.py); the facts with their identifiers follow, for when the user asks.
    spoken = plain_layer.plain_text(markdown(kind))
    return f"{plain_layer.TALKER_PLAIN_HEADING}\n{spoken}\n\n" + "\n".join(parts)


if __name__ == "__main__":
    kind = sys.argv[1] if len(sys.argv) > 1 else "urgent"
    what = sys.argv[2] if len(sys.argv) > 2 else "brief"
    print(talker_summary(kind) if what == "summary" else markdown(kind), end="")
