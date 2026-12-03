#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Manager's call brief writer (VUC-C1; specs/Voice-Channel.md, "The
Prepared Call" and "The call brief").

Given a situation (a structured record: what happened, the repositories and
branches, sessions, files, logs, figures, options, the caller's
recommendation, what is not known), it writes:

1. the call brief: the model fills the template's fields as JSON (a JSON
   schema constrains the reply), and template.render() writes the Markdown,
   so every brief has the template's sections whatever the model writes;
   Why now is asked for, and kept, only for an urgent call, whose reason
   comes from the situation record, not from the model; Expected questions
   (VUC-C9) are the questions the writer itself expects the user to ask,
   each with a short answer from the Facts or "Not known.";
2. the talker summary: plain spoken text written from the brief alone, with
   the brief's Expected questions and their answers appended verbatim
   (template.talker_summary, C9-4), which must fit the talker's context (SUMMARY_TOKEN_LIMIT, counted with the
   talker's tokenizer as the talker prefills it). A summary over the limit
   is written again, shorter, up to SHORTER_ATTEMPTS times; one still over
   the limit is returned with `within_limit` false, never cut.

    ./run.sh write preregistration/situations.json S04     # one situation's brief and summary

The writer sees only `writer_input()` of a situation: never its questions or
keys (preregistration/judging.md, "Who sees what").
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import plain as pl  # noqa: E402
import template as tpl  # noqa: E402
from llm import Client, LlmError  # noqa: E402

PROMPTS = HERE / "prompts"
SUMMARY_TOKEN_LIMIT = 4000  # specs/Voice-Channel.md: "about 4000 tokens for MiniCPM-o 4.5 on a 24 GB GPU"
SUMMARY_MAX_WORDS = 600
SHORTER_ATTEMPTS = 2
BRIEF_MAX_TOKENS = 6000
SUMMARY_MAX_TOKENS = 2000
# The fields of a situation the writer may see.
WRITER_FIELDS = ("id", "kind", "urgency_reason", "input")


def prompt(name: str) -> str:
    return (PROMPTS / name).read_text()


def fill(text: str, **values: str) -> str:
    """Substitute {name} placeholders. Not str.format: briefs and records
    contain braces of their own ({requestId})."""
    for key, value in values.items():
        text = text.replace("{" + key + "}", value)
    return text


def writer_input(situation: dict) -> dict:
    """What the writer sees of a situation: no questions, keys or title."""
    return {k: situation[k] for k in WRITER_FIELDS if k in situation}


def brief_schema(urgent: bool) -> dict:
    """The JSON schema of the model's reply: the template's fields."""
    strings = {"type": "array", "items": {"type": "string"}}
    props = {
        "title": {"type": "string"},
        "situation": {"type": "string"},
        "questions": {"type": "array", "minItems": 1, "items": {
            "type": "object",
            "properties": {
                "question": {"type": "string"},
                "options": {"type": "array", "minItems": 2, "items": {
                    "type": "object",
                    "properties": {"label": {"type": "string"}, "description": {"type": "string"}},
                    "required": ["label", "description"]}},
                "recommendation": {"type": "string"},
                "reason": {"type": "string"},
            },
            "required": ["question", "options", "recommendation", "reason"]}},
        "facts": {"type": "object", "properties": {key: strings for key, _ in tpl.FACT_GROUPS},
                  "required": [key for key, _ in tpl.FACT_GROUPS]},
        "expected_questions": {"type": "array", "minItems": 1, "items": {
            "type": "object",
            "properties": {"question": {"type": "string"}, "answer": {"type": "string"}},
            "required": ["question", "answer"]}},
        "not_known": strings,
    }
    required = ["title", "situation", "questions", "expected_questions", "facts", "not_known"]
    if urgent:
        props["why_now"] = {"type": "object",
                            "properties": {"text": {"type": "string"}, "cost_of_waiting": {"type": "string"}},
                            "required": ["text", "cost_of_waiting"]}
        required.insert(2, "why_now")
    return {"type": "object", "properties": props, "required": required}


def brief_from_reply(data: dict, kind: str, urgency_reason: str | None) -> tpl.Brief:
    """A Brief from the model's JSON. Why now is kept only for an urgent
    call, with the situation's own reason."""
    questions = []
    for q in data.get("questions", []):
        options = [tpl.Option(label=str(o.get("label", "")).strip().rstrip(".").strip(),
                              description=str(o.get("description", ""))) for o in q.get("options", [])]
        questions.append(tpl.Question(question=str(q.get("question", "")), options=options,
                                      recommendation=str(q.get("recommendation", "")).strip().rstrip(".").strip(),
                                      reason=str(q.get("reason", ""))))
    why = None
    if kind == "urgent":
        w = data.get("why_now") or {}
        why = tpl.WhyNow(reason=urgency_reason or "", text=str(w.get("text", "")),
                         cost_of_waiting=str(w.get("cost_of_waiting", "")))
    facts = {key: [str(i) for i in data.get("facts", {}).get(key, []) if str(i).strip()]
             for key, _ in tpl.FACT_GROUPS}
    expected = [tpl.ExpectedQuestion(question=str(e.get("question", "")).strip(), answer=str(e.get("answer", "")).strip())
                for e in data.get("expected_questions", []) if str(e.get("question", "")).strip()]
    return tpl.Brief(title=str(data.get("title", "")), kind=kind, situation=str(data.get("situation", "")),
                     questions=questions, facts=facts, not_known=[str(i) for i in data.get("not_known", [])],
                     why_now=why, expected_questions=expected)


def _recommendation_label(q: tpl.Question) -> None:
    """Accept "Option B" or "B: ..." for an option labelled "B"."""
    labels = {o.label for o in q.options}
    if q.recommendation in labels:
        return
    for label in labels:
        head = q.recommendation.removeprefix("Option").strip()
        if head == label or head.startswith(label + ":") or head.startswith(label + " "):
            q.recommendation = label
            return


@dataclass
class Written:
    brief: tpl.Brief
    markdown: str
    summary: str
    summary_tokens: int  # the talker item's tokens
    within_limit: bool
    summary_attempts: int
    secs: float


def write_brief(client: Client, situation: dict) -> tuple[tpl.Brief, str, float]:
    """The brief for one situation: (Brief, Markdown, model seconds)."""
    seen = writer_input(situation)
    kind = seen["kind"]
    urgent = kind == "urgent"
    rule = (f"- why_now: this is an urgent call (reason: {seen.get('urgency_reason')}). text: in one or two "
            "sentences, why the call cannot wait until the user next reads the inbox. cost_of_waiting: what "
            "waiting costs, with the record's figures and times.\n"
            if urgent else "- This is a call request, not an urgent call: there is no why_now.\n")
    text = fill(prompt("writer_brief.txt"), why_now_rule=rule,
                situation=json.dumps(seen, indent=2, ensure_ascii=False))
    secs = 0.0
    problems: list[str] = []
    for _ in range(2):  # one retry when the reply is not a valid brief (schema drift, truncation)
        reply = client.chat([{"role": "user", "content": text}], BRIEF_MAX_TOKENS, json_schema=brief_schema(urgent))
        secs += reply.secs
        try:
            data = json.loads(reply.text)
        except json.JSONDecodeError as error:
            problems = [f"reply is not JSON ({error}; finish_reason {reply.finish_reason})"]
            continue
        brief = brief_from_reply(data, kind, seen.get("urgency_reason"))
        for q in brief.questions:
            _recommendation_label(q)
        problems = tpl.validate(brief)
        if not problems:
            return brief, tpl.render(brief), secs
    raise LlmError(f"{seen.get('id')}: the model did not write a valid brief: {'; '.join(problems)}")


PLAIN_MAX_TOKENS = 1500


def plain_schema() -> dict:
    """The JSON schema of the plain layer (plain.Plain)."""
    return {"type": "object", "properties": {
        "situation": {"type": "string"},
        "why_it_matters": {"type": "string"},
        "options": {"type": "array", "minItems": 1, "items": {
            "type": "object", "properties": {"label": {"type": "string"}, "meaning": {"type": "string"}},
            "required": ["label", "meaning"]}},
        "recommendation": {"type": "string"},
    }, "required": ["situation", "why_it_matters", "options", "recommendation"]}


def _plain_label(raw: str, labels: list[str]) -> str:
    """The brief's label an option's plain words were written for: "A", "A.", "Option A" and
    "Option A: its title" (gpu-server-001's model, window 3a) are all option A."""
    head = raw.strip().removeprefix("Option").strip()
    for label in labels:
        if head == label or re.match(rf"{re.escape(label)}\b[\s.:)-]", head + " "):
            return label
    return raw.strip().rstrip(".").strip()


def write_plain(client: Client, markdown: str, brief: tpl.Brief, terms=()) -> pl.Plain:
    """The brief's plain-language layer (plain.py): what it is about, why it
    matters, what each option of the first question means for the user, and
    the recommendation, with no identifiers. Plain words that still name
    identifiers, or miss an option, are asked for once more; then LlmError.

    `terms`: the project's glossary terms the brief uses (glossary.py), which the
    plain words keep as they are (the operator after window 4b, 2026-11-28)."""
    labels = [o.label for o in brief.questions[0].options] if brief.questions else []
    # The brief last: its own text is never taken for a placeholder.
    messages = [{"role": "user", "content": fill(prompt("writer_plain.txt"), labels=", ".join(labels),
                                                 terms=", ".join(terms) or "(none in the glossary)",
                                                 brief=markdown)}]
    problems: list[str] = []
    for attempt in range(2):
        reply = client.chat(messages, PLAIN_MAX_TOKENS, json_schema=plain_schema())
        try:
            data = json.loads(reply.text)
            plain = pl.Plain(situation=str(data.get("situation", "")),
                             why_it_matters=str(data.get("why_it_matters", "")),
                             options=[pl.PlainOption(_plain_label(str(o.get("label", "")), labels),
                                                     str(o.get("meaning", ""))) for o in data.get("options", [])],
                             recommendation=str(data.get("recommendation", "")))
        except (json.JSONDecodeError, AttributeError, TypeError) as error:
            problems = [f"reply is not the plain layer's JSON ({error})"]
        else:
            # Labelled by title rather than letter (2026-11-27), one per option: take them in order.
            if (len(plain.options) == len(labels) and not any(o.label in labels for o in plain.options)):
                for option, label in zip(plain.options, labels, strict=True):
                    option.label = label
            problems = pl.validate(plain, brief)
            if not problems:
                return plain
        if attempt == 0:
            messages += [{"role": "assistant", "content": reply.text},
                         {"role": "user", "content": "Write it again, fixing: " + "; ".join(problems)
                          + ". Say what each identifier stands for in everyday words instead of naming it."}]
    raise LlmError(f"the model did not write valid plain words: {'; '.join(problems)}")


def write_summary(client: Client, markdown: str, kind: str, count, terms=()) -> tuple[str, int, bool, int, float]:
    """The talker summary of a brief: (text, item tokens, within the limit,
    attempts, model seconds). `count(summary)` gives the talker item's tokens.

    `terms`: the project's glossary terms the brief uses (glossary.py). The
    vocabulary rule is the writer's, so the talker's own prompt stays short and
    speaks the summary's words (question 17, B, the operator, 2026-11-28)."""
    hint = ", in one sentence: why it cannot wait (this is an urgent call)" if kind == "urgent" else ""
    # The brief last: its own text is never taken for a placeholder.
    messages = [{"role": "user", "content": fill(prompt("writer_summary.txt"), why_now_hint=hint,
                                                 max_words=str(SUMMARY_MAX_WORDS),
                                                 terms=", ".join(terms) or "(none in the glossary)",
                                                 brief=markdown)}]
    secs = 0.0
    max_words = SUMMARY_MAX_WORDS
    for attempt in range(1, SHORTER_ATTEMPTS + 2):
        reply = client.chat(messages, SUMMARY_MAX_TOKENS)
        secs += reply.secs
        # C9-4: the brief's Expected questions ride along verbatim, and the
        # limit applies to the whole item, appendix included. A brief with
        # plain words (plain.py) leads with them, verbatim too; without them
        # this is template.talker_summary's item, as the C9 runs had it.
        summary = pl.talker_summary(reply.text, markdown)
        tokens = count(summary)
        if tokens <= SUMMARY_TOKEN_LIMIT or attempt > SHORTER_ATTEMPTS:
            return summary, tokens, tokens <= SUMMARY_TOKEN_LIMIT, attempt, secs
        max_words = max(100, max_words // 2)
        messages += [{"role": "assistant", "content": reply.text},
                     {"role": "user", "content": fill(prompt("writer_summary_shorter.txt"), tokens=str(tokens),
                                                      limit=str(SUMMARY_TOKEN_LIMIT), max_words=str(max_words))}]
    raise AssertionError("unreachable")


def write(client: Client, situation: dict, count) -> Written:
    brief, markdown, secs = write_brief(client, situation)
    summary, tokens, ok, attempts, secs2 = write_summary(client, markdown, brief.kind, count)
    return Written(brief, markdown, summary, tokens, ok, attempts, secs + secs2)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("situations", type=Path, help="a situations file (preregistration/situations.json)")
    parser.add_argument("id", help="the situation id, e.g. S04")
    parser.add_argument("--base", default=None, help="the OpenAI-compatible server (default: llm.DEFAULT_BASE)")
    args = parser.parse_args(argv)
    from tokens import TalkerTokenizer

    situations = {s["id"]: s for s in json.loads(args.situations.read_text())["situations"]}
    if args.id not in situations:
        parser.error(f"no situation {args.id}")
    client = Client(args.base) if args.base else Client()
    tok = TalkerTokenizer()
    out = write(client, situations[args.id], tok.talker_item_tokens)
    print(out.markdown)
    print(f"--- talker summary ({out.summary_tokens} tokens, within limit: {out.within_limit}) ---")
    print(out.summary)
    return 0


if __name__ == "__main__":
    sys.exit(main())
