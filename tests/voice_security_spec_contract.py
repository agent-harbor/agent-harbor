#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract for the voice specs' security and privacy amendments.

The findings of 2026-12-10 were answered in the specs as Proposed text:

* #138 (security): the auto-submit and go-ahead-now phrases let an ambient
  desk wake commit input to an agent session without waiting for OK. The
  amendment: `auto_submit` and the go-ahead-now phrases never apply to
  ambient input, and only the user's own confirmation of the latest read-back
  commits it: by default a confirm on the device, never injected input; a
  spoken OK in the user's verified voice only by the user's opt-in and within
  30 s; an unconfirmed read-back expires (specs/Voice-Read-Back.md, "Ambient
  input waits for the enrolled user").
* #139a (privacy): a child voice-app session's speech reached the hosted
  correction model and the on-disk correction log. The amendment: a
  child-audience session corrects on the device with strategies 1 to 3, writes
  no correction log, collection record or process log of its speech, and its
  retention is stated (specs/Voice-Apps.md, "Child Audiences" b and c).
* #139b (privacy): the Android terminal listened with its screen off and no
  visible indicator. The amendment: an endpoint's indicator shows whenever it
  captures; the terminal captures only while its screen is on and shows the
  listening mark, keeps its notification and Android's microphone indicator
  visible, and a terminal that stops capturing is raised to the operator
  (specs/Phone-PWA.md, "The listening indicator"; specs/Voice-Apps.md, "Voice
  Endpoints" and "Health").

#138 and #139b describe code that runs today, so each has an issue record
under issues/, which the specs cite and the contract reads like a spec: a
record that is deleted, or whose confirmation stops asserting the expected
behaviour, fails it. #139a describes no code yet and has no record.

The contract also pins where it runs: CI's lint job runs its Just recipe, which
runs it with an isolated interpreter (`python3 -I`).

Each RULE names a spec, the text that must be in it and what that text stands
for. Text is matched with its whitespace collapsed, so rewrapping a paragraph
or re-aligning a table does not break a rule; changing what the rule says
does. The CONTROLS are approved sentences that predate the amendments: they
hold at the base and at the head, so a red run is attributable to a missing
amendment, not to a moved or renamed spec.

``--mutations`` proves the contract. Each MUTATION is an edit the contract
exists to reject, the kind that reads as harmless (one clause dropped, one
word changed) and reverts an amendment. The harness copies the specs into a
scratch tree, checks that the unchanged copy passes, applies one mutation,
and requires the contract to fail on exactly that tree.

``--root DIR`` checks another checkout, for example a worktree of the base
commit, which must fail every rule (the amendments are not there) and pass
every control.

Run: ``just test-voice-security-spec-contract`` (the contract, then its
mutations). On failure the script prints the path and size of its log, under
``target/test-logs/``.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path


DEFAULT_ROOT = Path(__file__).resolve().parents[1]

READ_BACK = "specs/Voice-Read-Back.md"
APPS = "specs/Voice-Apps.md"
ACTIVATION = "specs/Voice-Activation.md"
TRANSCRIPTION = "specs/Voice-Transcription.md"
PHONE = "specs/Phone-PWA.md"
# The issue records of the findings whose behaviour is live in code (#139a
# has none: no code implements it yet). Read like the specs, so a record that
# is deleted or loses its expected behaviour fails the contract.
ISSUE_138 = (
    "issues/2026-12-10-auto-submit-and-go-ahead-now-phrases-let-a"
    "n-ambient-desk-wake-commit-without-waiting-for-ok.org"
)
ISSUE_139B = (
    "issues/2026-12-10-the-android-terminal-listens-with-its-scre"
    "en-off-and-no-listening-indicator-which-voice-apps-forbids.org"
)

# Where the contract runs: CI's lint job, through the Just recipe. Pinned so that
# dropping or masking the step, or the recipe's isolated interpreter, fails here.
CI_WORKFLOW = ".github/workflows/ci.yml"
JUSTFILE = "Justfile"

SPECS = (
    READ_BACK,
    APPS,
    ACTIVATION,
    TRANSCRIPTION,
    PHONE,
    ISSUE_138,
    ISSUE_139B,
    CI_WORKFLOW,
    JUSTFILE,
)


@dataclass(frozen=True)
class Rule:
    """Text that must be in a spec, after whitespace is collapsed."""

    rule_id: str
    path: str
    text: str
    means: str
    # True when `text` is a regular expression over the collapsed text;
    # otherwise it is a literal substring.
    regex: bool = False


@dataclass(frozen=True)
class Mutation:
    """An edit of one spec that the contract must reject."""

    name: str
    path: str
    old: str
    new: str


RULES: tuple[Rule, ...] = (
    # --- #138: ambient input never commits without the enrolled user ---
    Rule(
        "T1.section",
        READ_BACK,
        "### Ambient input waits for the enrolled user",
        "the read-back spec has the ambient-input rule",
    ),
    Rule(
        "T1.auto-submit-off",
        READ_BACK,
        "**`auto_submit` is off.** An ambient dictation waits for a confirmation on its read-back, "
        "whatever `auto_submit` says globally or for the surface.",
        "auto_submit never applies to ambient input",
    ),
    Rule(
        "T1.go-ahead-now-is-plain-end",
        READ_BACK,
        "**A go-ahead-now phrase is a plain end command,** whatever `override_phrases` says",
        "a go-ahead-now phrase never skips the OK on ambient input",
    ),
    Rule(
        "T1.closing-phrase-row",
        READ_BACK,
        r"\| go ahead now \| [^|]*; for ambient input, a plain end \(",
        "the closing-phrase table says go-ahead-now is a plain end for ambient input",
        regex=True,
    ),
    Rule(
        "T1.only-enrolled-user-commits",
        READ_BACK,
        "**Only the enrolled user's confirmation commits it** to the user's fleet",
        "only the enrolled user's confirmation commits ambient input",
    ),
    Rule(
        "T1.device-confirm",
        READ_BACK,
        "**by default, a confirm on the device that heard the wake,** given after the read-back is "
        "presented: a key, a click or a tap on the read-back",
        "by default, a confirm on the device commits ambient input",
    ),
    Rule(
        "T1.verified-spoken-ok",
        READ_BACK,
        "**with the user's opt-in only, a spoken OK that passes the user's speaker verification**",
        "a spoken OK commits ambient input only with the opt-in and when it passes verification",
    ),
    Rule(
        "T1.unverified-ok-stays-pending",
        READ_BACK,
        "An OK that fails it, or any spoken OK while the user has no enrolled profile, does not "
        "commit: the read-back stays pending",
        "an unverified spoken OK leaves the read-back pending",
    ),
    Rule(
        "T1.committing",
        READ_BACK,
        "Ambient input is committed only on the enrolled user's confirmation, whatever "
        "`auto_submit` or a closing phrase says",
        "the Committing section carries the ambient rule",
    ),
    Rule(
        "T1.record-never-went-ahead",
        READ_BACK,
        "a committed read-back whose `input_mode` is `ambient` never has "
        "`confirmed_by = 'went_ahead'`",
        "the ReadBack record shows ambient input never went ahead",
    ),
    Rule(
        "T1.config-auto-submit",
        READ_BACK,
        r"auto_submit = false #[^#\n]*; never for ambient input \(Proposed, #138\)",
        "the configuration says auto_submit never applies to ambient input",
        regex=True,
    ),
    Rule(
        "T1.config-override-phrases",
        READ_BACK,
        r"override_phrases = true #[^#\n]*; never for ambient input \(Proposed, #138\)",
        "the configuration says override_phrases never applies to ambient input",
        regex=True,
    ),
    Rule(
        "T1.gate-never-goes-ahead",
        READ_BACK,
        "**Ambient input never goes ahead at once.** With `auto_submit = true` globally and for "
        "the surface, and `override_phrases = true`",
        "an acceptance gate: ambient input never goes ahead, with explicit input as the control",
    ),
    Rule(
        "T1.gate-only-enrolled-user",
        READ_BACK,
        "**Only the enrolled user confirms ambient input.**",
        "an acceptance gate: only the enrolled user confirms ambient input",
    ),
    Rule(
        "T1.gate-record",
        READ_BACK,
        "no committed read-back with `input_mode = 'ambient'` has `confirmed_by = 'went_ahead'`",
        "an acceptance gate: the record shows how ambient input was confirmed",
    ),
    Rule(
        "T1.ambient-definition",
        APPS,
        "Nor does it ever go ahead without a confirmation: `auto_submit` and the go-ahead-now "
        "phrases are off for it",
        "the authority model says ambient input never goes ahead at once",
    ),
    Rule(
        "T1.desk-wake",
        APPS,
        "The request goes ahead only on the user's own confirmation of that read-back: by default "
        "a confirm on the device, or, where the user opted in, a spoken OK that passes the user's "
        "speaker verification. `auto_submit` and the go-ahead-now phrases never skip it",
        "the desktop's always-on Manager wake waits for the user's confirmation",
    ),
    Rule(
        "T1.threat-row",
        APPS,
        "**T1 (#138): a voice that is not the user's commits input to the fleet.**",
        "the threat table has the #138 row",
    ),
    Rule(
        "T1.activation-read-back",
        ACTIVATION,
        "It is sent only on the user's own confirmation of its latest read-back: by default a "
        "confirm on the device",
        "an always-on utterance is sent only on the user's confirmation",
    ),
    Rule(
        "T1.activation-desktop-entry",
        ACTIVATION,
        "the always-on leader keyword is ambient, so its utterance never launches, sends or saves "
        "anything on its own",
        "the desktop's always-on entry never commits on its own",
    ),
    # --- #138, after the landing review: ambient confirmation fails closed ---
    Rule(
        "T1.config-default-device",
        READ_BACK,
        'ambient_confirm = "device" # what commits ambient input: "device", the default, or '
        '"device_or_voice", the user\'s opt-in, which a recording of the user\'s voice passes '
        "(Proposed, #138)",
        "the device confirm is the default; a spoken OK is an opt-in that names the replay risk",
    ),
    Rule(
        "T1.voice-is-opt-in",
        READ_BACK,
        "Without the opt-in, no spoken answer commits ambient input",
        "no spoken answer commits ambient input without the user's opt-in",
    ),
    Rule(
        "T1.no-injected-confirm",
        READ_BACK,
        "An input event that the platform marks as injected or synthesized, or that a process of "
        "the session or of the fleet produced (an agent driving the desktop, a remote-control or "
        "automation tool), is not a confirm",
        "input injected by a process, an agent's included, is not a device confirm",
    ),
    Rule(
        "T1.injected-fallback",
        READ_BACK,
        "Where the platform cannot tell a person's input from injected input, the read-back is "
        "confirmed on a trusted device instead",
        "where injected input cannot be told apart, the confirm moves to a trusted device",
    ),
    Rule(
        "T1.ok-window",
        READ_BACK,
        "It counts only when it starts after the read-back's latest presentation (shown, and "
        "spoken where it is spoken) and within `ambient_ok_window_secs` (30 s) of it.",
        "a spoken OK counts only after the latest presentation and within 30 s",
    ),
    Rule(
        "T1.correction-restarts",
        READ_BACK,
        "**A correction restarts the read-back.** A correction from any voice changes the text, "
        "and the changed text is presented again",
        "a correction restarts the read-back",
    ),
    Rule(
        "T1.old-ok-never-commits-new-text",
        READ_BACK,
        "Only a confirmation given after that presentation commits it, so an OK that answered the "
        "old text never commits the new one.",
        "an OK bound to the old text never commits the corrected text",
    ),
    Rule(
        "T1.model-ok-gated",
        READ_BACK,
        "**An answer a model reads as OK is a spoken OK.**",
        "a model-interpreted OK is a spoken OK",
    ),
    Rule(
        "T1.model-ok-same-gate",
        READ_BACK,
        "it commits ambient input only as a spoken OK does: with the opt-in, in the user's "
        "verified voice, within the window of the latest presentation",
        "a model-interpreted OK passes the same speaker gate, opt-in and window",
    ),
    Rule(
        "T1.pending-expires",
        READ_BACK,
        "If nothing confirms it within `ambient_pending_secs` (120 s) of its latest presentation, "
        "it is cancelled: nothing is committed",
        "a pending ambient read-back expires after 120 s and commits nothing",
    ),
    Rule(
        "T1.config-ok-window",
        READ_BACK,
        "ambient_ok_window_secs = 30 # a spoken OK on ambient input counts only this long after "
        "the latest presentation (Proposed, #138)",
        "the configuration holds the 30 s window",
    ),
    Rule(
        "T1.config-pending",
        READ_BACK,
        "ambient_pending_secs = 120 # an unconfirmed ambient read-back is cancelled this long "
        "after its latest presentation (Proposed, #138)",
        "the configuration holds the 120 s expiry",
    ),
    Rule(
        "T1.answering-default-device",
        READ_BACK,
        "by default only a confirm on the device; a spoken OK, an answer the model reads as OK "
        "included, only with the user's opt-in, in the user's verified voice and within 30 s of "
        "the latest presentation",
        "the answering section carries the default and the model-read OK",
    ),
    Rule(
        "T1.record-expired",
        READ_BACK,
        "expired_at?: string; // an ambient read-back cancelled unconfirmed by "
        "ambient_pending_secs; nothing was committed",
        "the record shows an expired ambient read-back",
    ),
    Rule(
        "T1.gate-default-device",
        READ_BACK,
        "**The device confirm is the default.** With `ambient_confirm` unset, a device confirm "
        "commits a pending ambient read-back, and a spoken OK in the user's own verified voice "
        "leaves it pending",
        "an acceptance gate: the device confirm is the default, with the opt-in as the control",
    ),
    Rule(
        "T1.gate-stale-ok",
        READ_BACK,
        "**A stale OK does not commit.** With the opt-in, on a fixture clock, an OK in the user's "
        "verified voice 31 s after the latest presentation leaves the read-back pending",
        "an acceptance gate: a stale OK",
    ),
    Rule(
        "T1.gate-correction-race",
        READ_BACK,
        "**An OK answers only the latest read-back.** A correction arrives, and an OK in the "
        "user's verified voice starts before the corrected read-back is presented: nothing is "
        "committed.",
        "an acceptance gate: the correction-then-OK race",
    ),
    Rule(
        "T1.gate-model-read-ok",
        READ_BACK,
        "**A model-read OK passes the same gate.** An unmatched answer that the model reads as OK "
        "commits nothing when it is spoken in another voice",
        "an acceptance gate: a model-parsed OK in another voice",
    ),
    Rule(
        "T1.gate-synthetic-input",
        READ_BACK,
        "**Synthetic input is not a device confirm.** A confirm that a process injects",
        "an acceptance gate: a synthetic-input confirm",
    ),
    Rule(
        "T1.gate-pending-expires",
        READ_BACK,
        "On a fixture clock, an ambient read-back that nothing confirms is cancelled 120 s after "
        "its latest presentation.",
        "an acceptance gate: a pending ambient read-back expires",
    ),
    # --- where the contract runs (landing review finding 4) ---
    Rule(
        "CI.lint-step",
        CI_WORKFLOW,
        r"- name: Verify the voice specs keep their security and privacy rules run: just "
        r"test-voice-security-spec-contract - name: ",
        "CI's lint job runs the contract, unconditionally and unmasked",
        regex=True,
    ),
    Rule(
        "CI.recipe-isolated",
        JUSTFILE,
        '@python3 -I "{{root-dir}}/tests/voice_security_spec_contract.py" '
        '@python3 -I "{{root-dir}}/tests/voice_security_spec_contract.py" --mutations',
        "the recipe runs the contract and its mutations with an isolated interpreter",
    ),
    # --- the records of the live findings, and the specs' citations of them ---
    Rule(
        "REC.138-cited",
        READ_BACK,
        f"[#138](../{ISSUE_138}), names the code that commits ambient input today",
        "the ambient-input section cites the #138 record",
    ),
    Rule(
        "REC.139b-cited",
        PHONE,
        f"privacy finding #139b ([record](../{ISSUE_139B})).",
        "the listening-indicator section cites the #139b record",
    ),
    Rule(
        "REC.threats-cite-records",
        APPS,
        "T1 and P2 describe code that runs today, and their records name it: "
        f"[#138](../{ISSUE_138}) and [#139b](../{ISSUE_139B}).",
        "the threat table cites both records",
    ),
    Rule(
        "REC.p1-has-no-record",
        APPS,
        "P1 has no record: no code implements a child audience, a correction log or a hosted "
        "correction pass yet",
        "the threat table says why #139a has no record",
    ),
    Rule(
        "REC.138-security",
        ISSUE_138,
        ":class: security",
        "the #138 record is a security record",
    ),
    Rule(
        "REC.138-expected",
        ISSUE_138,
        "The always-on listener runs no command that creates a task",
        "the #138 record's confirmation asserts the expected behaviour",
    ),
    Rule(
        "REC.139b-security",
        ISSUE_139B,
        ":class: security",
        "the #139b record is a security record",
    ),
    Rule(
        "REC.139b-expected",
        ISSUE_139B,
        "with capture enabled, =onHomeResumed= returns no action that turns the screen off",
        "the #139b record's confirmation asserts the expected behaviour",
    ),
    # --- #139a, landing review: every app keeps a child's privacy while a child
    # profile is active; what the text cannot decide is listed for the owner ---
    Rule(
        "P1.scope-stated",
        APPS,
        "Rules a to g hold for the sessions of such an app. Rule h carries b's correction rule and "
        "c's rules for audio and logs to every app and surface that hears an endpoint while a "
        "child profile is active on it.",
        "the child rules state their scope, and h widens the privacy rules to every app",
    ),
    Rule(
        "P1.h-active",
        APPS,
        "A child profile is **active** on an endpoint while a child-audience session runs in the "
        "home",
        "a child-audience session running in the home makes a child profile active",
    ),
    Rule(
        "P1.h-every-app",
        APPS,
        "everything that takes that endpoint's audio keeps these rules, whatever app it serves and "
        "whatever that app's audience: the desktop's always-on Manager wake, a Manager, an app "
        "with an adult audience or none, an app listed for child sessions (D19), and a dictation "
        "or call started on that device.",
        "while a child profile is active, every app and surface on that endpoint keeps the rules",
    ),
    Rule(
        "P1.h-audio",
        APPS,
        "or from the hub's VAD-forward ring for it, is never written, whatever `save_audio` says, "
        "and is dropped with its `not` verdict or when its session ends.",
        "no audio is written while a child profile is active",
    ),
    Rule(
        "P1.h-no-hosted-pass",
        APPS,
        "**Correction:** where the utterance was transcribed, with strategies 1 to 3 only; the "
        "hosted contextual pass (strategy 4) never runs, whatever `[voice.correction] "
        "contextual_pass` says.",
        "no hosted contextual pass while a child profile is active",
    ),
    Rule(
        "P1.h-no-records",
        APPS,
        "**Records of speech:** the correction log is not written, Real-Use Data Collection keeps "
        "none of its utterances, and no process writes its audio, a transcript or a correction's "
        "text to a log",
        "no correction log, collection or process log while a child profile is active",
    ),
    Rule(
        "P1.buffer-follows-h",
        APPS,
        "when the app declares one, and under h of it while a child profile is active on the "
        "endpoint",
        "a real verdict's excerpt follows h while a child profile is active",
    ),
    Rule(
        "P1.desk-wake-follows-h",
        APPS,
        "**A child profile active on the desktop's endpoint:** the wake keeps the privacy rules of "
        "[Child audiences](#child-audiences) h",
        "the desktop's always-on Manager wake keeps the child's privacy",
    ),
    Rule(
        "P1.row-every-app",
        APPS,
        "while a child profile is active on an endpoint, every app and surface that takes its "
        "audio keeps those rules for audio, correction and logs (h).",
        "the P1 row's rule covers every app while a child profile is active",
    ),
    Rule(
        "P1.criterion-every-app",
        APPS,
        "**P1d, every app keeps a child's privacy while a child profile is active.**",
        "an acceptance criterion: an app listed for child sessions, the desk wake and an adult "
        "app keep the child's privacy, with a control",
    ),
    Rule(
        "P1.record-retention-open",
        APPS,
        r"\| as long as the hub keeps session records: no bound yet, an \[open decision\]"
        r"\(#open-decisions-for-the-owner\) for the owner \|",
        "the child-session record's unbounded retention is marked an open decision",
        regex=True,
    ),
    Rule(
        "OD.section",
        APPS,
        "### Open decisions for the owner",
        "the open decisions are listed in the spec",
    ),
    Rule(
        "OD.child-profile",
        APPS,
        "1. **What makes a child profile active.**",
        "open: what makes a child profile active (age signals)",
    ),
    Rule(
        "OD.child-profile-interim",
        APPS,
        "Until it is decided, a child heard outside a child-audience session takes the adult path.",
        "the open decision says what happens until it is made",
    ),
    Rule(
        "OD.verifier-transcript",
        APPS,
        "2. **The trigger verifier's transcript.**",
        "open: the verifier's transcript before any session exists",
    ),
    Rule(
        "OD.consent",
        APPS,
        "3. **Consent to the processing itself.** The parent's opt-in of c covers keeping text "
        "transcripts for up to 7 days. It does not cover collecting and processing a child's "
        "speech at all",
        "open: consent to collecting and processing a child's speech (COPPA, GDPR-K)",
    ),
    Rule(
        "OD.record-retention",
        APPS,
        "4. **How long a child's session record is kept.**",
        "open: the bound on a child's session records",
    ),
    Rule(
        "OD.ambient-values",
        APPS,
        "5. **The ambient confirmation's values.**",
        "open: the 30 s window and the 120 s expiry are proposed values",
    ),
    Rule(
        "OD.ambient-values-unmeasured",
        APPS,
        "Both are proposed values, not measured ones, for the owner to set.",
        "the window and the expiry are not presented as measured",
    ),
    Rule(
        "OD.voice-app-sessions",
        APPS,
        "6. **Voice-app sessions.**",
        "open: whether a voice app may let a turn go ahead at once",
    ),
    Rule(
        "OD.home-local-pass",
        APPS,
        "7. **A contextual pass inside the home, for a child.**",
        "open: a home-only contextual pass for a child",
    ),
    Rule(
        "OD.terminal-screen",
        APPS,
        "8. **The terminal's screen.** [Phone PWA → The listening indicator]"
        "(Phone-PWA.md#the-listening-indicator) reverses the operator's approved request that the "
        "terminal listen with its screen off",
        "open: the indicator reverses the operator's approved screen-off request",
    ),
    Rule(
        "OD.android-inferred",
        APPS,
        "9. **Two inferred Android points.**",
        "open: the two Android points that no page documents",
    ),
    Rule(
        "OD.who-plans",
        APPS,
        "10. **Who plans the code.**",
        "open: which plans carry #139b's and #139a's code",
    ),
    Rule(
        "OD.read-back-link",
        READ_BACK,
        "are listed in [Voice Apps → Open decisions for the owner]"
        "(Voice-Apps.md#open-decisions-for-the-owner).",
        "the ambient-input section points to the open decisions",
    ),
    Rule(
        "OD.phone-link",
        PHONE,
        "the two inferred Android points) are listed in [Voice Apps → Open decisions for the owner]"
        "(Voice-Apps.md#open-decisions-for-the-owner).",
        "the listening indicator points to the open decisions",
    ),
    # --- #139a: a child-audience session's speech stays on the device ---
    Rule(
        "P1.correction-on-device",
        APPS,
        "**Correction stays on the device:** domain correction",
        "a child-audience session corrects on the device",
    ),
    Rule(
        "P1.no-hosted-correction",
        APPS,
        "The contextual pass (strategy 4), a one-shot call to the user's agent and its hosted "
        "model, never runs for the session, whatever `[voice.correction] contextual_pass` says.",
        "the hosted contextual pass never runs for a child-audience session",
    ),
    Rule(
        "P1.no-speech-logged",
        APPS,
        "**No speech is logged:** the [correction log](Voice-Transcription.md#the-correction-log) "
        "is not written for the session",
        "a child-audience session writes no correction log",
    ),
    Rule(
        "P1.no-process-log",
        APPS,
        "no process writes its audio, a transcript or a correction's text to a log, at any log "
        "level",
        "no process log carries a child-audience session's speech",
    ),
    Rule(
        "P1.retention-stated",
        APPS,
        "What a child-audience session keeps, and for how long",
        "the child-audience retention is stated",
    ),
    Rule(
        "P1.retention-transcripts",
        APPS,
        r"\| transcripts, corrected text, `Correction` records \| [^|]* \| deleted when the "
        r"session ends \|",
        "a child-audience session's transcripts and corrections end with the session",
        regex=True,
    ),
    Rule(
        "P1.retention-opt-in",
        APPS,
        r"\| text transcripts a parent opted in to keep \| [^|]* \| at most 7 days after the "
        r"session, then deleted \|",
        "a parent's opt-in keeps text for at most 7 days",
        regex=True,
    ),
    Rule(
        "P1.retention-nothing-logged",
        APPS,
        r"\| the correction log, Real-Use Data Collection, process logs, \[Agent Memory\]"
        r"\(Agent-Memory\.md\), the platform \| nothing from the session \|",
        "the logs, the collection and memory keep nothing of a child-audience session",
        regex=True,
    ),
    Rule(
        "P1.threat-row",
        APPS,
        "**P1 (#139a): a child's speech leaves the home, or stays on disk.**",
        "the threat table has the #139a row",
    ),
    Rule(
        "P1.criterion-no-hosted-correction",
        APPS,
        "**P1a, no hosted correction for a child.**",
        "an acceptance criterion: no hosted correction for a child, with an adult control",
    ),
    Rule(
        "P1.criterion-nothing-on-disk",
        APPS,
        "**P1b, nothing of a child's speech on disk.** The fixture's utterances carry a sentinel "
        "word.",
        "an acceptance criterion: a sentinel word is found on no disk",
    ),
    Rule(
        "P1.criterion-opt-in",
        APPS,
        "**P1c, the parent's opt-in.**",
        "an acceptance criterion: the parent's opt-in keeps text only, for 7 days",
    ),
    Rule(
        "P1.transcription-on-device",
        TRANSCRIPTION,
        "**Never in a child-audience session.** A session of a voice app with a child audience "
        "corrects on the device: strategies 1 to 3 run where the utterance was transcribed, and "
        "strategy 4 does not run, whatever `contextual_pass` says",
        "the transcription spec keeps strategy 4 away from a child",
    ),
    Rule(
        "P1.transcription-log-anchor",
        TRANSCRIPTION,
        '<a id="the-correction-log"></a>',
        "the correction log has the anchor the child rule links to",
    ),
    Rule(
        "P1.transcription-no-log",
        TRANSCRIPTION,
        "It is never written for a child-audience session, whatever `log` says",
        "the correction log is never written for a child",
    ),
    Rule(
        "P1.transcription-no-collection",
        TRANSCRIPTION,
        "It never keeps an utterance of a child-audience session, whatever `enabled` says",
        "Real-Use Data Collection never keeps a child's utterance",
    ),
    Rule(
        "P1.config-contextual-pass",
        TRANSCRIPTION,
        r"contextual_pass = true #[^#\n]*; never in a child-audience session \(Proposed, #139a\)",
        "the configuration says strategy 4 never runs for a child",
        regex=True,
    ),
    Rule(
        "P1.config-log",
        TRANSCRIPTION,
        r"\blog = true #[^#\n]*; never for a child-audience session \(Proposed, #139a\)",
        "the configuration says the correction log is never written for a child",
        regex=True,
    ),
    # --- #139b: the terminal never listens without a visible indicator ---
    Rule(
        "P2.indicator-section",
        PHONE,
        "### The listening indicator",
        "Phone PWA has the section the other specs link to (#the-listening-indicator)",
    ),
    Rule(
        "P2.replaces-screen-off",
        PHONE,
        'replaces "The screen is off unless needed" and "The screen is used for" above, and '
        '"keeping only the power menu" in what the Device Owner sets',
        "the proposal names the approved screen-off text it replaces",
    ),
    Rule(
        "P2.no-screen-off-listening",
        PHONE,
        "**No screen-off listening.** The service captures only while the display is on and Home "
        "shows its listening mark.",
        "the terminal captures only with the display on and the mark showing",
    ),
    Rule(
        "P2.stops-within-a-second",
        PHONE,
        "the service stops capture within 1 s, clears its rolling buffer and holds no microphone",
        "a display that goes off stops capture within 1 s, with nothing buffered",
    ),
    Rule(
        "P2.heartbeat-says-why",
        PHONE,
        "the heartbeat says that the terminal does not listen because its screen is off, and the "
        "hub raises it",
        "a terminal that stops capturing says why, and the hub raises it",
    ),
    Rule(
        "P2.self-test-waits",
        PHONE,
        "The self-test above does not count the time the screen is off: it never restarts a "
        "pipeline that stopped for that reason",
        "the self-test never restarts capture while the screen is off",
    ),
    Rule(
        "P2.listening-screen",
        PHONE,
        "**The listening screen.** While it listens, Home keeps the screen on "
        "(`FLAG_KEEP_SCREEN_ON`) at its lowest brightness",
        "the screen stays on, dim, with the mark, while the terminal listens",
    ),
    Rule(
        "P2.notification-permission",
        PHONE,
        "**The notification is visible.** The app's manifest declares `POST_NOTIFICATIONS` "
        '(`<uses-permission android:name="android.permission.POST_NOTIFICATIONS"/>`), and the '
        "Device Owner grants it (`setPermissionGrantState`)",
        "the app declares and holds POST_NOTIFICATIONS, so its notification is not hidden",
    ),
    Rule(
        "P2.grant-needs-declaration",
        PHONE,
        "which it can do only for a permission the manifest declares.",
        "the spec says why the manifest must declare the permission",
    ),
    Rule(
        "P2.lock-task-features",
        PHONE,
        "(`LOCK_TASK_FEATURE_SYSTEM_INFO`, and `LOCK_TASK_FEATURE_NOTIFICATIONS`, which needs "
        "`LOCK_TASK_FEATURE_HOME`;",
        "Lock Task keeps the status bar's system and notification icons",
    ),
    Rule(
        "P2.screen-used-for",
        PHONE,
        "**The screen is used for:** the listening mark, a pairing code",
        "the listening mark is what the screen is for",
    ),
    Rule(
        "P2.criterion-no-capture-screen-off",
        PHONE,
        "**P2a, no capture with the screen off.**",
        "an acceptance criterion: no capture with the display off, with a display-on control",
    ),
    Rule(
        "P2.criterion-recording-check",
        PHONE,
        "(`AudioManager.getActiveRecordingConfigurations()` is empty) within 1 s",
        "the criterion reads the platform's active recordings, within 1 s",
    ),
    Rule(
        "P2.criterion-mark",
        PHONE,
        "**P2b, the mark whenever capture runs.**",
        "an acceptance criterion: every capturing sample shows the mark",
    ),
    Rule(
        "P2.criterion-notification",
        PHONE,
        "**P2c, the notification is visible.**",
        "an acceptance criterion: the notification and the microphone indicator show, per model",
    ),
    Rule(
        "P2.criterion-policy",
        PHONE,
        'The mutation that restores "start the service, then turn the screen off" fails it, and so '
        "does removing the declaration.",
        "the JVM policy test is proven by the mutations that restore screen-off listening and drop "
        "the declaration",
    ),
    Rule(
        "P2.criterion-manifest",
        PHONE,
        "provisioning: the app's manifest declares `POST_NOTIFICATIONS` and it is granted;",
        "P2c checks the manifest's declaration and the grant on each phone model",
    ),
    Rule(
        "P2.criterion-policy-manifest",
        PHONE,
        "grant, and the app's merged manifest declares `POST_NOTIFICATIONS`.",
        "P2d checks the merged manifest's declaration on the JVM",
    ),
    Rule(
        "P2.apps-indicator-whenever-capturing",
        APPS,
        "The indicator shows whenever the endpoint captures, not only while its always-on switch "
        "is on, and an endpoint that cannot show it does not capture: a device whose indicator is "
        "its screen captures nothing while the screen is off",
        "every endpoint's indicator shows whenever it captures",
    ),
    Rule(
        "P2.apps-android-terminal",
        APPS,
        "So the terminal captures only while its screen is on and shows the listening mark, and "
        "keeps that notification and Android's own microphone indicator visible",
        "the Android device class captures only with the mark and a visible notification",
    ),
    Rule(
        "P2.health-stopped",
        APPS,
        r"\| \*\*stopped\*\* \| it says in its heartbeat that it does not capture, and why: for "
        r"example a terminal whose screen is off \| yes \(Proposed, #139b\) \|",
        "an endpoint that does not capture is a raised state, not listening",
        regex=True,
    ),
    Rule(
        "P2.threat-row",
        APPS,
        "**P2 (#139b): a terminal listens and nobody in the room can tell.**",
        "the threat table has the #139b row",
    ),
    Rule(
        "P2.criteria-pointer",
        APPS,
        "P2's are P2a to P2d of [Phone PWA → The listening indicator]"
        "(Phone-PWA.md#the-listening-indicator)",
        "the acceptance criteria point to the terminal's checks",
    ),
    Rule(
        "P2.criterion-raised",
        APPS,
        "**P2e, a terminal that does not capture is raised.**",
        "an acceptance criterion: the hub raises a terminal that does not capture",
    ),
)


# Approved text that predates the amendments. Each must hold at the base and
# at the head.
CONTROLS: tuple[Rule, ...] = (
    Rule(
        "control.auto-submit-default",
        READ_BACK,
        "by `auto_submit`: `false`, the default, waits for OK; `true` goes ahead.",
        "the approved auto_submit rule is still there",
    ),
    Rule(
        "control.gate-is-a-signal",
        APPS,
        "**A gate is a signal, not authentication.**",
        "the approved speaker-gate rule is still there",
    ),
    Rule(
        "control.visible-indicator-goal",
        ACTIVATION,
        "No audio is captured without a visible recording indicator.",
        "the approved recording-indicator goal is still there",
    ),
    Rule(
        "control.child-no-audio",
        APPS,
        "No audio is kept, whatever `save_audio` says.",
        "the approved child-audience retention rule is still there",
    ),
    Rule(
        "control.correction-log",
        TRANSCRIPTION,
        "**The correction log.** Every correction a strategy makes, applied or not, is logged",
        "the approved correction log is still there",
    ),
    Rule(
        "control.terminal-app",
        PHONE,
        "The Home activity starts the microphone foreground service",
        "the approved terminal app text is still there",
    ),
)


MUTATIONS: tuple[Mutation, ...] = (
    Mutation(
        "t1-auto-submit-applies-to-ambient",
        READ_BACK,
        "**`auto_submit` is off.** An ambient dictation waits",
        "**`auto_submit` applies.** An ambient dictation waits",
    ),
    Mutation(
        "t1-go-ahead-now-goes-ahead-for-ambient",
        READ_BACK,
        "; for ambient input, a plain end (",
        "; for ambient input too (",
    ),
    Mutation(
        "t1-any-voice-confirms",
        READ_BACK,
        "**with the user's opt-in only, a spoken OK that passes the user's speaker verification**",
        "**a spoken OK from any voice**",
    ),
    Mutation(
        "t1-unverified-ok-commits",
        READ_BACK,
        "does not commit: the read-back stays pending",
        "commits: the read-back is done",
    ),
    Mutation(
        "t1-committing-clause-dropped",
        READ_BACK,
        "Ambient input is committed only on the enrolled user's confirmation, whatever",
        "Ambient input is committed on any confirmation, whatever",
    ),
    Mutation(
        "t1-config-auto-submit-applies",
        READ_BACK,
        "at once; never for ambient input (Proposed, #138)",
        "at once (Proposed, #138)",
    ),
    Mutation(
        "t1-gate-dropped",
        READ_BACK,
        "**Ambient input never goes ahead at once.**",
        "**Ambient input goes ahead as configured.**",
    ),
    Mutation(
        "t1-record-may-go-ahead",
        READ_BACK,
        "no committed read-back with `input_mode = 'ambient'` has `confirmed_by = 'went_ahead'`",
        "a committed read-back with `input_mode = 'ambient'` may have `confirmed_by = 'went_ahead'`",
    ),
    Mutation(
        "t1-desk-wake-goes-ahead-after-read-back",
        APPS,
        "The request goes ahead only on the user's own confirmation of that read-back",
        "The request goes ahead after that read-back",
    ),
    Mutation(
        "t1-threat-row-dropped",
        APPS,
        "**T1 (#138): a voice that is not the user's commits input to the fleet.**",
        "",
    ),
    Mutation(
        "t1-activation-sends-on-its-own",
        ACTIVATION,
        "so its utterance never launches, sends or saves anything on its own",
        "so its utterance launches as hold-to-talk's does",
    ),
    Mutation(
        "t1-default-device-or-voice",
        READ_BACK,
        'ambient_confirm = "device" # what commits ambient input: "device", the default,',
        'ambient_confirm = "device_or_voice" # what commits ambient input: "device_or_voice", '
        "the default,",
    ),
    Mutation(
        "t1-voice-without-opt-in",
        READ_BACK,
        "Without the opt-in, no spoken answer commits ambient input",
        "Without the opt-in, a verified spoken answer still commits ambient input",
    ),
    Mutation(
        "t1-injected-input-confirms",
        READ_BACK,
        "automation tool), is not a confirm",
        "automation tool), is a confirm as well",
    ),
    Mutation(
        "t1-stale-ok-commits",
        READ_BACK,
        "and within `ambient_ok_window_secs` (30 s) of it.",
        "at any time after it.",
    ),
    Mutation(
        "t1-old-ok-commits-new-text",
        READ_BACK,
        "Only a confirmation given after that presentation commits it",
        "A confirmation given before that presentation commits it too",
    ),
    Mutation(
        "t1-model-ok-ungated",
        READ_BACK,
        "it commits ambient input only as a spoken OK does: with the opt-in, in the user's "
        "verified voice, within the window of the latest presentation",
        "it commits ambient input",
    ),
    Mutation(
        "t1-pending-never-expires",
        READ_BACK,
        "If nothing confirms it within `ambient_pending_secs` (120 s) of its latest presentation, "
        "it is cancelled: nothing is committed",
        "It stays pending until it is answered",
    ),
    Mutation(
        "t1-stale-ok-gate-dropped",
        READ_BACK,
        "**A stale OK does not commit.**",
        "**A stale OK.**",
    ),
    Mutation(
        "t1-correction-race-gate-dropped",
        READ_BACK,
        "**An OK answers only the latest read-back.**",
        "",
    ),
    Mutation(
        "t1-synthetic-input-gate-dropped",
        READ_BACK,
        "**Synthetic input is not a device confirm.**",
        "",
    ),
    Mutation(
        "ci-step-dropped",
        CI_WORKFLOW,
        "- name: Verify the voice specs keep their security and privacy rules run: just "
        "test-voice-security-spec-contract ",
        "",
    ),
    Mutation(
        "ci-step-masked",
        CI_WORKFLOW,
        "run: just test-voice-security-spec-contract ",
        "run: just test-voice-security-spec-contract continue-on-error: true ",
    ),
    Mutation(
        "ci-recipe-not-isolated",
        JUSTFILE,
        '@python3 -I "{{root-dir}}/tests/voice_security_spec_contract.py" --mutations',
        '@python3 "{{root-dir}}/tests/voice_security_spec_contract.py" --mutations',
    ),
    Mutation(
        "rec-138-citation-dropped",
        READ_BACK,
        f"[#138](../{ISSUE_138}),",
        "#138,",
    ),
    Mutation(
        "rec-139b-citation-dropped",
        PHONE,
        f"([record](../{ISSUE_139B})).",
        ".",
    ),
    Mutation(
        "rec-138-expected-weakened",
        ISSUE_138,
        "The always-on listener runs no command that creates a task",
        "The always-on listener may run a command that creates a task",
    ),
    Mutation(
        "rec-139b-expected-weakened",
        ISSUE_139B,
        "returns no action that turns the screen off",
        "may return an action that turns the screen off",
    ),
    Mutation(
        "p1h-only-child-apps",
        APPS,
        "whatever app it serves and whatever that app's audience: the desktop's always-on Manager "
        "wake, a Manager, an app with an adult audience or none, an app listed for child sessions "
        "(D19), and a dictation or call started on that device.",
        "when the app declares a child audience.",
    ),
    Mutation(
        "p1h-hosted-pass-runs",
        APPS,
        "the hosted contextual pass (strategy 4) never runs, whatever `[voice.correction] "
        "contextual_pass` says.",
        "the hosted contextual pass (strategy 4) runs when `[voice.correction] contextual_pass` "
        "says so.",
    ),
    Mutation(
        "p1h-audio-written",
        APPS,
        "is never written, whatever `save_audio` says, and is dropped with its `not` verdict",
        "is written when `save_audio` says so, and is dropped with its `not` verdict",
    ),
    Mutation(
        "p1h-correction-log-written",
        APPS,
        "**Records of speech:** the correction log is not written,",
        "**Records of speech:** the correction log is written,",
    ),
    Mutation(
        "p1h-desk-wake-exempt",
        APPS,
        "**A child profile active on the desktop's endpoint:** the wake keeps the privacy rules of "
        "[Child audiences](#child-audiences) h",
        "**A child profile active on the desktop's endpoint:** the wake keeps its own rules",
    ),
    Mutation(
        "p1h-criterion-dropped",
        APPS,
        "**P1d, every app keeps a child's privacy while a child profile is active.**",
        "**P1d.**",
    ),
    Mutation(
        "od-age-signal-decided",
        APPS,
        "Until it is decided, a child heard outside a child-audience session takes the adult path.",
        "A child is recognised by the age the speaker check estimates.",
    ),
    Mutation(
        "od-record-retention-silent",
        APPS,
        "as long as the hub keeps session records: no bound yet, an "
        "[open decision](#open-decisions-for-the-owner) for the owner",
        "as long as the hub keeps session records",
    ),
    Mutation(
        "od-consent-dropped",
        APPS,
        "It does not cover collecting and processing a child's speech at all",
        "It covers collecting and processing a child's speech",
    ),
    Mutation(
        "od-terminal-screen-dropped",
        APPS,
        "8. **The terminal's screen.**",
        "8.",
    ),
    Mutation(
        "od-values-called-measured",
        APPS,
        "Both are proposed values, not measured ones, for the owner to set.",
        "Both are measured values.",
    ),
    Mutation(
        "od-read-back-link-dropped",
        READ_BACK,
        "are listed in [Voice Apps → Open decisions for the owner]"
        "(Voice-Apps.md#open-decisions-for-the-owner).",
        "are open.",
    ),
    Mutation(
        "od-phone-link-dropped",
        PHONE,
        "are listed in [Voice Apps → Open decisions for the owner]"
        "(Voice-Apps.md#open-decisions-for-the-owner).",
        "are open.",
    ),
    Mutation(
        "p1-correction-anywhere",
        APPS,
        "**Correction stays on the device:**",
        "**Correction runs anywhere:**",
    ),
    Mutation(
        "p1-hosted-correction-for-child",
        APPS,
        "never runs for the session, whatever `[voice.correction] contextual_pass` says",
        "runs for the session when `[voice.correction] contextual_pass` says so",
    ),
    Mutation(
        "p1-process-logs-carry-speech",
        APPS,
        "no process writes its audio, a transcript or a correction's text to a log, at any log level",
        "processes log as usual",
    ),
    Mutation(
        "p1-opt-in-kept-longer",
        APPS,
        "at most 7 days after the session, then deleted",
        "at most 30 days after the session, then deleted",
    ),
    Mutation(
        "p1-transcripts-outlive-the-session",
        APPS,
        "| deleted when the session ends |",
        "| deleted after `retention_days` |",
    ),
    Mutation(
        "p1-threat-row-dropped",
        APPS,
        "**P1 (#139a): a child's speech leaves the home, or stays on disk.**",
        "",
    ),
    Mutation(
        "p1-sentinel-criterion-dropped",
        APPS,
        "**P1b, nothing of a child's speech on disk.**",
        "**P1b.**",
    ),
    Mutation(
        "p1-strategy-4-for-child",
        TRANSCRIPTION,
        "strategy 4 does not run, whatever `contextual_pass` says",
        "strategy 4 runs when `contextual_pass` says so",
    ),
    Mutation(
        "p1-correction-log-written",
        TRANSCRIPTION,
        "It is never written for a child-audience session, whatever `log` says",
        "It is written for a child-audience session when `log` says so",
    ),
    Mutation(
        "p1-collection-keeps-child",
        TRANSCRIPTION,
        "It never keeps an utterance of a child-audience session",
        "It keeps an utterance of a child-audience session too",
    ),
    Mutation(
        "p1-anchor-dropped",
        TRANSCRIPTION,
        '<a id="the-correction-log"></a>',
        "",
    ),
    Mutation(
        "p2-listens-with-screen-off",
        PHONE,
        "**No screen-off listening.** The service captures only while the display is on",
        "**Screen-off listening.** The service captures whether or not the display is on",
    ),
    Mutation(
        "p2-capture-outlives-the-screen",
        PHONE,
        "the service stops capture within 1 s,",
        "the service stops capture within 60 s,",
    ),
    Mutation(
        "p2-buffer-kept",
        PHONE,
        "clears its rolling buffer and holds no microphone",
        "keeps its rolling buffer",
    ),
    Mutation(
        "p2-stop-not-raised",
        PHONE,
        "and the hub raises it",
        "and the hub ignores it",
    ),
    Mutation(
        "p2-self-test-restarts-capture",
        PHONE,
        "it never restarts a pipeline that stopped for that reason",
        "it restarts a pipeline that stopped for that reason after 30 s",
    ),
    Mutation(
        "p2-screen-off-kept",
        PHONE,
        'replaces "The screen is off unless needed"',
        'adds to "The screen is off unless needed"',
    ),
    Mutation(
        "p2-manifest-undeclared",
        PHONE,
        "The app's manifest declares `POST_NOTIFICATIONS`",
        "The app requests `POST_NOTIFICATIONS` at run time",
    ),
    Mutation(
        "p2c-manifest-unchecked",
        PHONE,
        "provisioning: the app's manifest declares `POST_NOTIFICATIONS` and it is granted;",
        "provisioning: `POST_NOTIFICATIONS` is granted;",
    ),
    Mutation(
        "p2d-manifest-unchecked",
        PHONE,
        "grant, and the app's merged manifest declares `POST_NOTIFICATIONS`.",
        "grant.",
    ),
    Mutation(
        "p2-notification-permission-dropped",
        PHONE,
        "and the Device Owner grants it (`setPermissionGrantState`)",
        "and the app does without it",
    ),
    Mutation(
        "p2-power-menu-only",
        PHONE,
        "(`LOCK_TASK_FEATURE_SYSTEM_INFO`, and `LOCK_TASK_FEATURE_NOTIFICATIONS`, which needs "
        "`LOCK_TASK_FEATURE_HOME`;",
        "(`LOCK_TASK_FEATURE_GLOBAL_ACTIONS` only;",
    ),
    Mutation(
        "p2-criterion-eventually",
        PHONE,
        "(`AudioManager.getActiveRecordingConfigurations()` is empty) within 1 s",
        "(`AudioManager.getActiveRecordingConfigurations()` is empty) eventually",
    ),
    Mutation(
        "p2-policy-mutation-dropped",
        PHONE,
        'The mutation that restores "start the service, then turn the screen off" fails it, and so '
        "does removing the declaration.",
        "",
    ),
    Mutation(
        "p2-section-renamed",
        PHONE,
        "### The listening indicator",
        "### Listening",
    ),
    Mutation(
        "p2-indicator-only-while-switched-on",
        APPS,
        "The indicator shows whenever the endpoint captures, not only while its always-on switch "
        "is on",
        "The indicator shows while its always-on switch is on",
    ),
    Mutation(
        "p2-screen-off-device-captures",
        APPS,
        "a device whose indicator is its screen captures nothing while the screen is off",
        "a device whose indicator is its screen may capture while the screen is off",
    ),
    Mutation(
        "p2-stopped-not-raised",
        APPS,
        "| yes (Proposed, #139b) |",
        "| no (Proposed, #139b) |",
    ),
    Mutation(
        "p2-threat-row-dropped",
        APPS,
        "**P2 (#139b): a terminal listens and nobody in the room can tell.**",
        "",
    ),
    Mutation(
        "p2-hub-criterion-dropped",
        APPS,
        "**P2e, a terminal that does not capture is raised.**",
        "**P2e.**",
    ),
)


def collapse(text: str) -> str:
    """Collapse every run of whitespace, newlines included, to one space."""
    return re.sub(r"\s+", " ", text)


def holds(rule: Rule, texts: dict[str, str]) -> bool:
    text = texts.get(rule.path)
    if text is None:
        return False
    if rule.regex:
        return re.search(rule.text, text) is not None
    return collapse(rule.text) in text


def read_specs(root: Path) -> tuple[dict[str, str], list[str]]:
    texts: dict[str, str] = {}
    errors: list[str] = []
    for rel in SPECS:
        path = root / rel
        try:
            texts[rel] = collapse(path.read_text(encoding="utf-8"))
        except OSError as err:
            errors.append(f"cannot read {rel}: {err}")
    return texts, errors


def check(root: Path) -> list[str]:
    """Every violation of the contract in the checkout at `root`."""
    texts, violations = read_specs(root)
    for rule in CONTROLS + RULES:
        # A literal with a backslash is a regular expression that lost its
        # flag: it would never match, and fail for the wrong reason.
        if not rule.regex and "\\" in rule.text:
            violations.append(f"{rule.rule_id}: a literal rule holds a backslash; mark it regex")
        elif not holds(rule, texts):
            violations.append(f"{rule.rule_id}: {rule.path} lacks the text for: {rule.means}")
    return violations


def run_mutations(root: Path) -> list[str]:
    """Every mutation the contract failed to reject, and every stale one."""
    problems: list[str] = []
    with tempfile.TemporaryDirectory(prefix="voice-security-spec-contract-") as scratch:
        tree = Path(scratch)
        for rel in SPECS:
            (tree / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(root / rel, tree / rel)
        baseline = check(tree)
        if baseline:
            return ["the unchanged copy does not pass:"] + baseline
        for mutation in MUTATIONS:
            target = tree / mutation.path
            original = target.read_text(encoding="utf-8")
            # Mutate the collapsed text, as the rules read it, so a mutation
            # names a clause the way it reads and not the way it is wrapped.
            collapsed = collapse(original)
            old = collapse(mutation.old)
            if old not in collapsed:
                problems.append(
                    f"{mutation.name}: stale, {mutation.path} no longer contains {mutation.old!r}"
                )
                continue
            target.write_text(collapsed.replace(old, collapse(mutation.new)), encoding="utf-8")
            try:
                if not check(tree):
                    problems.append(f"{mutation.name}: survived, the contract passed the mutated tree")
            finally:
                target.write_text(original, encoding="utf-8")
    return problems


def write_log(root: Path, lines: list[str]) -> Path:
    log_dir = DEFAULT_ROOT / "target" / "test-logs"
    log_dir.mkdir(parents=True, exist_ok=True)
    log_path = log_dir / f"voice-security-spec-contract-{os.getpid()}.log"
    log_path.write_text(f"root: {root}\n" + "\n".join(lines) + "\n", encoding="utf-8")
    return log_path


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="the checkout to check")
    parser.add_argument(
        "--mutations", action="store_true", help="prove the contract by mutation instead"
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()

    if args.mutations:
        problems = run_mutations(root)
        label = f"{len(MUTATIONS)} mutations"
        verdict = "every one rejected"
    else:
        problems = check(root)
        label = f"{len(RULES)} rules and {len(CONTROLS)} controls"
        verdict = "all hold"

    if problems:
        log_path = write_log(root, problems)
        print(
            f"voice security spec contract failed ({len(problems)} problems in {label}); "
            f"see {log_path} ({log_path.stat().st_size} bytes)",
            file=sys.stderr,
        )
        return 1
    print(f"voice security spec contract: {label}, {verdict}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
