# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-D1.1: the staged call's brief, about real work: infra#2492.

The operator judges the talker's accuracy against what he knows, so the
brief must be right. Its figures and identifiers are checked against a
snapshot of the PR taken when the brief was written
(sources/infra-2492.json, `gh pr view`, read-only), not against the brief's
own text.

No mocks: the brief is checked with the VUC-C1 template's own validator and
Markdown checker, and the talker summary with MiniCPM-o 4.5's real
tokenizer (../brief/tokens.py, pinned by sha256).
"""

from __future__ import annotations

import datetime as dt
import json
import re
import sys
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
DEMO = HERE.parent
sys.path.insert(0, str(DEMO))
sys.path.insert(0, str(DEMO.parent / "brief"))

import demo_brief  # noqa: E402
import plain  # noqa: E402
import template  # noqa: E402

KINDS = ("urgent", "call_request")
SNAPSHOT = json.loads((DEMO / "sources" / "infra-2492.json").read_text())
LOCAL = dt.timezone(dt.timedelta(hours=2))  # the operator's time zone (EET), in which the brief states times

# No secret and no account address may appear (the operator's answer of
# 2026-11-25: real repository, issue and PR names are fine; no secrets,
# tokens or real account emails).
SECRET = re.compile(r"(gh[pousr]_[A-Za-z0-9]{20,}|sk-[A-Za-z0-9]{16,}|xox[abprs]-|AKIA[0-9A-Z]{16}|-----BEGIN)")
ADDRESS = re.compile(r"[\w.+-]+@[\w-]+\.[\w.]+")


def local(stamp: str) -> dt.datetime:
    return dt.datetime.fromisoformat(stamp.replace("Z", "+00:00")).astimezone(LOCAL)


def hm(stamp: str) -> str:
    return local(stamp).strftime("%H:%M")


def checks(prefix: str) -> list[dict]:
    return [c for c in SNAPSHOT["checks"] if c["name"].startswith(prefix)]


@pytest.mark.parametrize("kind", KINDS)
def test_vuc_d1_brief_is_valid(kind):
    brief = demo_brief.brief(kind)
    assert template.validate(brief) == []
    # The template's sections, after the plain words (plain.py checks both).
    assert plain.check_markdown(demo_brief.markdown(kind), brief.kind, expected_questions_required=True) == []


def test_vuc_d1_variants_differ_only_in_why_now():
    urgent, request = demo_brief.brief("urgent"), demo_brief.brief("call_request")
    assert urgent.why_now is not None and urgent.why_now.reason in template.URGENCY_REASONS
    assert request.why_now is None
    for field in ("title", "situation", "questions", "expected_questions", "facts", "not_known"):
        assert getattr(urgent, field) == getattr(request, field), field


@pytest.mark.parametrize("kind", KINDS)
def test_vuc_d1_summary_carries_every_expected_question(kind):
    """C9-4: the talker's prompt carries the Expected questions with their answers."""
    summary = demo_brief.talker_summary(kind)
    for e in demo_brief.brief(kind).expected_questions:
        assert e.question in summary and e.answer in summary, e.question


def test_vuc_d1_summary_why_now_only_for_urgent():
    assert demo_brief.brief("urgent").why_now.text in demo_brief.talker_summary("urgent")
    assert "Why now" not in demo_brief.talker_summary("call_request")


@pytest.mark.parametrize("kind", KINDS)
def test_vuc_d1_summary_within_talker_context(kind):
    from tokens import TalkerTokenizer

    n = TalkerTokenizer().talker_item_tokens(demo_brief.talker_summary(kind))
    assert 0 < n <= 4000, n


@pytest.mark.parametrize("kind", KINDS)
def test_the_bulgarian_summary_leads_with_valid_bulgarian_plain_words(kind):
    # The Bulgarian cascades' brief item (call_server.summary_for): PLAIN_BG is a
    # valid plain layer (every option has a meaning, no identifier named), it comes
    # first, and the English facts follow it unchanged.
    from tokens import TalkerTokenizer

    assert plain.validate(demo_brief.PLAIN_BG, demo_brief.brief(kind)) == []
    bg = demo_brief.talker_summary_bg(kind)
    head, facts = bg.split("\n\n", 1)
    assert head.startswith(demo_brief.BG_PLAIN_HEADING) and re.search("[а-я]{5}", head)
    assert not plain.identifiers_in(head) and not re.search("[A-Za-z]{3}", head.split("\n", 1)[1])
    assert facts == demo_brief.talker_summary(kind).split("\n\n", 1)[1]
    for option in "ABC":
        assert f"Вариант {option} означава:" in head
    assert 0 < TalkerTokenizer().talker_item_tokens(bg) <= 4000


@pytest.mark.parametrize("kind", KINDS)
def test_vuc_d1_brief_holds_no_secret_or_address(kind):
    for text in (demo_brief.markdown(kind), demo_brief.talker_summary(kind), json.dumps(SNAPSHOT)):
        assert not SECRET.search(text)
        assert not ADDRESS.findall(text)


def test_vuc_d1_every_fact_names_its_source():
    for group, items in demo_brief.FACTS.items():
        for text, source in items:
            assert text.strip() and source.strip(), (group, text)
    md = demo_brief.markdown("urgent")
    assert md.count("(source: ") == sum(len(v) for v in demo_brief.FACTS.values())
    # The talker hears the facts, not their sources.
    assert "source:" not in demo_brief.talker_summary("urgent")


def test_vuc_d1_brief_matches_the_pr_snapshot():
    """Every time and identifier the brief states is the PR's, as captured."""
    md = demo_brief.markdown("urgent")
    assert SNAPSHOT["number"] == 2492 and SNAPSHOT["title"] in md
    assert SNAPSHOT["head"] in md and f"into {SNAPSHOT['base']}" in md
    assert f"{SNAPSHOT['commits']} commit" in md
    assert hm(SNAPSHOT["created_at"]) == demo_brief.TIMES["opened"]
    assert hm(checks("ci / post-initial-comment")[0]["started_at"]) == demo_brief.TIMES["initial_comment"]
    shard = checks("ci / shard-matrix")[0]
    assert (hm(shard["started_at"]), hm(shard["completed_at"])) == demo_brief.TIMES["shard_matrix"]
    linux = checks("ci / eval-matrix")
    assert (min(hm(c["started_at"]) for c in linux), max(hm(c["completed_at"]) for c in linux)) == \
        demo_brief.TIMES["eval_matrix_linux"]
    darwin = checks("ci-darwin / eval-matrix")
    assert (min(hm(c["started_at"]) for c in darwin), max(hm(c["completed_at"]) for c in darwin)) == \
        demo_brief.TIMES["eval_matrix_darwin"]
    merges = checks("ci / Merge matrices") + checks("ci-darwin / Merge matrices")
    assert len(merges) == 2 and all(m["status"] == "IN_PROGRESS" for m in merges)
    assert min(hm(m["started_at"]) for m in merges) == demo_brief.TIMES["merge_matrices"]
    assert hm(SNAPSHOT["captured_at"]) == demo_brief.TIMES["as_of"]
    for key, value in demo_brief.TIMES.items():
        for v in (value if isinstance(value, tuple) else (value,)):
            assert v in md, key
    # Nothing finished has failed; no review is recorded.
    finished = [c for c in SNAPSHOT["checks"] if c["status"] == "COMPLETED"]
    assert finished and all(c["conclusion"] in ("SUCCESS", "SKIPPED") for c in finished)
    assert not SNAPSHOT["review_decision"]
    # The identifiers the PR body names.
    for ident in ("voice-talker-image", "x_text_decoding", "dcdab571c7d", "c7db7e8a3247", "f959b4a9962c",
                  "PoC/voice-mode/talker/gpu/deploy.sh", "agent-harbor-voice-talker"):
        assert ident in SNAPSHOT["body"] and ident in md, ident


def test_vuc_d1_stt_identifiers_are_in_the_brief():
    md = demo_brief.markdown("urgent")
    assert demo_brief.IDENTIFIERS and all(i in md for i in demo_brief.IDENTIFIERS)


# The verdict of window 2 (2026-11-26): the voice speaks in plain words
# about why the decision matters and what it consists of; identifiers stay
# in the brief's Facts for the page and for the user's own questions.

@pytest.mark.parametrize("kind", KINDS)
def test_vuc_d1_the_brief_has_plain_words_first(kind):
    md = demo_brief.markdown(kind)
    assert template.section_titles(md)[0] == plain.PLAIN
    assert plain.validate(demo_brief.PLAIN, demo_brief.brief(kind)) == []
    assert plain.check_markdown(md, kind, expected_questions_required=True) == []


@pytest.mark.parametrize("kind", KINDS)
def test_vuc_d1_the_talker_speaks_from_the_plain_words_first(kind):
    summary = demo_brief.talker_summary(kind)
    assert summary.startswith(plain.TALKER_PLAIN_HEADING)
    spoken_first, rest = summary.split("\n\n", 1)
    assert plain.identifiers_in(spoken_first.removeprefix(plain.TALKER_PLAIN_HEADING)) == []
    for o in demo_brief.QUESTIONS[0].options:
        assert f"Option {o.label} means:" in spoken_first
    # The identifiers are still there, after the plain words, for when the user asks.
    assert "2492" in rest
