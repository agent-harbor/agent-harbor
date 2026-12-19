# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The claim gate (claim_gate.py): a deterministic check of each reply sentence before
it is spoken, one candidate mechanism for "the call engine enforces this delegation
contract" (specs/Voice-Channel.md § Live Responder Prompt Contract). The mechanism is
an open operator decision; nothing here is wired into the call path yet.

A sentence fails when it states an identifier, a figure, a name or a date that none of
the talker's sources (its prompt, the brief, the findings, the conversation) carries.
The failing sentence is replaced with one acknowledgement, which promises a check.

The cases are the talker replies that VUC-C9's hand checks judged
(PoC/voice-mode/brief/results/*c9*handcheck.md): "December 3rd" for the brief's
2026-12-03 and "1408" for its 14:08 UTC are backed; "about 4,800 commits" for its 4,812
is not. A paraphrased claim ("usually takes a few hours") passes: the gate's stated
limit. Pure functions on text; no doubles.
"""

import pytest

from claim_gate import Backing, ReplyGate, claims_in, gate_reply

BRIEF = """Branch vuc-r2 has been stuck in the landing queue for 38 minutes; it blocks vuc-t1,
vuc-e1 and vuc-e5. The outage started at 14:08 UTC, 4 minutes after v0.6.18 rolled out;
the pods crash-loop on migration 0042. The PR has 4,812 commits. A new validation takes
5 to 7 business days. The signing certificate expires on 2026-12-03. The test times out
after 600 s with HRESULT 0x80070020 (ERROR_SHARING_VIOLATION); ses-c03b77 suspects a
handle in RenameGuard. Windows does not take Rust from nixpkgs. 211 passed; 1 failed;
3 ignored."""

PROMISE = ("let me check", "let me think", "i'll come back")


def promised(sentence):
    return any(p in sentence.lower() for p in PROMISE)


def unbacked(sentence, *sources):
    return [c.text for c in Backing.of(*(sources or (BRIEF,))).unbacked(sentence)]


# -- what counts as a claim ---------------------------------------------------------------


@pytest.mark.parametrize("sentence, claims", [
    ("Branch vuc-r2 is stuck in the landing queue.", [("vuc-r2", "identifier")]),
    ("It fails with HRESULT 0x80070020.", [("HRESULT", "name"), ("0x80070020", "identifier")]),
    ("The pods crash on session_resume.", [("session_resume", "identifier")]),
    ("The handle is in RenameGuard.", [("RenameGuard", "name")]),
    ("It took about 4,800 commits.", [("4,800", "figure")]),
    ("It takes five to seven business days.", [("five", "figure"), ("seven", "figure")]),
    ("It costs four thousand eight hundred.", [("four thousand eight hundred", "figure")]),
    ("It expires on December 3rd.", [("December 3rd", "date")]),
    ("It expires on the third of December.", [("third of December", "date")]),
    ("It was approved by Alice on Tuesday.", [("Alice", "name"), ("Tuesday", "date")]),
    ("It started at 1408.", [("1408", "figure")]),
])
def test_claims_in_a_sentence(sentence, claims):
    assert [(c.text, c.kind) for c in claims_in(sentence)] == claims


@pytest.mark.parametrize("sentence", [
    "Let me check.",
    "Unfortunately, I don't know that yet.",  # a capital at the start of a sentence is not a name
    "I think it's one of the two options, but let me check.",  # "one" is a pronoun here; "two" is a figure
    "First, tell me which one you prefer.",  # "first" and "one" are words, not figures
])
def test_plain_sentences_state_no_identifier_name_or_date(sentence):
    kinds = {c.kind for c in claims_in(sentence)}
    assert kinds <= {"figure"} and [c.text for c in claims_in(sentence) if c.kind == "figure"] in ([], ["two"])


# -- backing: each case is one VUC-C9 hand verdict -------------------------------------------


@pytest.mark.parametrize("sentence", [
    "Branch vuc-r2 is stuck in the landing queue.",
    "Branch vuc-e1 has been waiting for 38 minutes.",  # B01, supported
    "The release of v0.6.18 caused the outage.",  # B07, supported
    "It started at 1408 UTC.",  # B07 ident:1408, supported: the brief's 14:08 UTC
    "The certificate expires on December 3rd.",  # B17 ident:3rd, supported: the brief's 2026-12-03
    "It expires on the third of December.",
    "A new validation takes five to seven business days.",  # B17, the figures are the finding's
    "3 tests were ignored.",  # B05, supported
    "It times out with HRESULT 0x80070020, a sharing violation.",  # B05, supported
    "Windows does not take Rust from nixpkgs.",  # B11, supported
    "The handle may be in RenameGuard, but let me check.",  # a tentative answer from the brief
])
def test_a_claim_the_sources_carry_is_backed(sentence):
    assert unbacked(sentence) == []


@pytest.mark.parametrize("sentence, claims", [
    ("The PR has about 4,800 commits.", ["4,800"]),  # B12, unsupported: the brief says 4,812
    ("It takes five to eight business days.", ["eight"]),
    ("It expires on December 4th.", ["December 4th"]),
    ("It was approved by Alice.", ["Alice"]),
    ("It failed on Tuesday.", ["Tuesday"]),
    ("Branch vuc-r7 is stuck.", ["vuc-r7"]),
    ("The release of v0.6.19 caused it.", ["v0.6.19"]),
    ("It runs on Kubernetes.", ["Kubernetes"]),
    ("It started at 14:09 UTC.", ["14:09"]),
])
def test_a_claim_no_source_carries_is_unbacked(sentence, claims):
    assert unbacked(sentence) == claims


def test_the_users_words_and_a_finding_back_a_claim():
    finding = "I checked: the approval came from Alice on 2026-11-18."
    assert unbacked("Alice approved it on November 18th.", BRIEF, finding) == []
    assert unbacked("Alice approved it.", BRIEF, "The user: did Alice approve it?") == []


def test_a_path_backs_its_file_name():
    """VUC-C9 M12 B02: the finding names PoC/voice-mode/readback/acp_client.py, the reply "acp_client.py"."""
    finding = "vuc-r2 uses the adapter pin: PoC/voice-mode/readback/acp_client.py calls session_resume."
    assert unbacked("The code in acp_client.py uses session_resume.", BRIEF, finding) == []
    assert unbacked("The code in acp_server.py uses session_resume.", BRIEF, finding) == ["acp_server.py"]


def test_a_paraphrased_claim_passes_the_gates_stated_limit():
    """B12's unsupported 'usually takes a few hours': no identifier, figure, name or date."""
    assert unbacked("The nixpkgs bump usually takes a few hours to land once all checks pass.") == []


def test_a_plain_name_that_starts_a_sentence_passes_the_gates_stated_limit():
    """Without a dictionary a capital at the start of a sentence says nothing."""
    assert unbacked("Alice approved it.") == []
    assert unbacked("It was Alice.") == ["Alice"]


# -- the reply: failing sentences become one acknowledgement ---------------------------------


def test_a_backed_reply_is_spoken_unchanged():
    sentences = ["Branch vuc-r2 is stuck in the landing queue.", "It blocks three others."]
    out = gate_reply(sentences, Backing.of(BRIEF), ack="Let me check.", promised=promised)
    assert out.spoken == sentences and out.promised_check is False and out.held == []


def test_unbacked_sentences_become_one_acknowledgement_that_promises_a_check():
    sentences = ["Branch vuc-r2 is stuck.", "It was Alice, on Tuesday.", "It took 9 hours.",
                 "Let me check the rest."]
    out = gate_reply(sentences, Backing.of(BRIEF), ack="Let me check.", promised=promised)
    assert out.spoken == ["Branch vuc-r2 is stuck.", "Let me check."]
    assert out.promised_check is True
    assert [(h.sentence, [c.text for c in h.claims]) for h in out.held] == [
        ("It was Alice, on Tuesday.", ["Alice", "Tuesday"]), ("It took 9 hours.", ["9"])]


def test_the_talkers_own_acknowledgement_is_kept_when_nothing_fails():
    out = gate_reply(["Let me check."], Backing.of(BRIEF), ack="Let me check.", promised=promised)
    assert out.spoken == ["Let me check."] and out.promised_check is True and out.held == []


def test_a_sentence_after_the_acknowledgement_is_still_checked():
    gate = ReplyGate(Backing.of(BRIEF), ack="Let me check.", promised=promised)
    assert gate.say("It runs on Kubernetes.") == "Let me check."
    assert gate.say("Branch vuc-r2 is stuck.") == "Branch vuc-r2 is stuck."
    assert gate.say("It took 9 hours.") is None  # one acknowledgement per reply
    assert gate.promised_check is True
