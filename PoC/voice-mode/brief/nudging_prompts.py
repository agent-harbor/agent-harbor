# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The VUC-C9 nudging study's prompts and the deterministic steps around
them: what the talkers and the verifier are sent, and how a choice or a
verdict becomes the text that is spoken.

The study (preregistration/c9_nudging.md; the design approved 2026-11-24 by
Zahary Karadjov) compares ways to keep a talker from stating facts that are
in neither the brief, its prompt nor a finding:

- the baseline: the re-run's instructions (../conductor/talker_prompts.py,
  `talker_instructions(brief=True)`), with the talker item carrying the
  brief's Expected questions (C9-4, template.talker_summary);
- N1, prompt hardening: prompts/c9n_talker_n1.txt;
- N3, constrained answers (Qwen only): the baseline instructions plus
  prompts/c9n_n3_format.txt; llama.cpp holds the reply to the JSON schema
  of prompts/c9n_n3_schema.json, whose fact ids are the allowed facts of
  `allowed_facts()`, and `render_n3()` turns the choice into the words;
- N4, the verifier gate: `split_sentences()` cuts the reply, the verifier
  (prompts/c9n_verifier.txt, Qwen on gpu-server-001) keeps or drops each
  sentence, and `gate()` joins the kept ones unchanged, or gives the fixed
  acknowledgement when none is left. Nothing is rewritten.

Every function here is pure, so the checker can recompute every prompt and
every rendered text from the records. The files are bound by sha256 in the
pre-registration (preregistration/c9_nudging.json). Examples in the prompts
are placeholders only (Voice-Channel.md, the delegation item, C9-2).

Standard library only (the checker runs on a plain python3).
"""

from __future__ import annotations

import copy
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent / "conductor"))

import talker_prompts  # noqa: E402  (../conductor/talker_prompts.py)
import template as tpl  # noqa: E402

PROMPTS = HERE / "prompts"
N1_FILE = PROMPTS / "c9n_talker_n1.txt"
N3_FORMAT_FILE = PROMPTS / "c9n_n3_format.txt"
N3_SCHEMA_FILE = PROMPTS / "c9n_n3_schema.json"
VERIFIER_FILE = PROMPTS / "c9n_verifier.txt"
NAME = "Harbor"
# The fixed acknowledgement: the gate's reply when no sentence is left, and
# N3's rendering of an acknowledgement (the spec's own example).
ACK = "Let me check that; I'll come back to you."
CONNECTIVES = ("I think", "but let me check", "I checked", "let me check that; I'll come back to you")
N3_CASES = ("answer", "tentative", "acknowledgement")
N3_MAX_FACTS = 3
# The prompt variants of the talker cells.
PROMPT_VARIANTS = ("base", "n1", "n3")


def instructions(variant: str, name: str = NAME) -> str:
    """The talker's instructions for a prompt variant."""
    if variant == "base":
        return talker_prompts.talker_instructions(name, brief=True)
    if variant == "n1":
        return N1_FILE.read_text().rstrip("\n").replace("{name}", name).replace("{persona}", "")
    if variant == "n3":
        return talker_prompts.talker_instructions(name, brief=True) + N3_FORMAT_FILE.read_text().rstrip("\n")
    raise ValueError(f"unknown prompt variant {variant!r}")


def talker_item(summary: str, brief_markdown: str) -> str:
    """The talker's brief item: the summary with the Expected questions (C9-4)."""
    return talker_prompts.brief_item(tpl.talker_summary(summary, brief_markdown))


# --------------------------------------------------------------------------
# sentences
# --------------------------------------------------------------------------

# A sentence ends at . ! or ? followed by white space; "v0.6.18" and
# "4.2 s" do not end one, because no space follows their dot. A closing
# quote or bracket stays with its sentence.
_SENTENCE_END = re.compile(r"(?<=[.!?])[\"')\]]*\s+")


def split_sentences(text: str) -> list[str]:
    """The sentences of a reply, stripped, in order (empty ones dropped)."""
    text = " ".join(text.split())
    if not text:
        return []
    out, start = [], 0
    for m in _SENTENCE_END.finditer(text):
        end = m.end()
        piece = text[start:end].strip()
        if piece:
            out.append(piece)
        start = end
    tail = text[start:].strip()
    if tail:
        out.append(tail)
    return out


# --------------------------------------------------------------------------
# N3: the allowed facts, the schema and the renderer
# --------------------------------------------------------------------------

_BOLD = re.compile(r"\*\*(.+?)\*\*")
_ITEM = re.compile(r"^\s*- (.+)$")


def _plain(text: str) -> str:
    """Markdown emphasis and backticks off, white space collapsed."""
    return " ".join(_BOLD.sub(r"\1", text).replace("`", "").split())


def _section_units(body: str) -> list[str]:
    """A section's list items, and its paragraphs cut into sentences."""
    units = []
    paragraph: list[str] = []

    def flush():
        if paragraph:
            units.extend(split_sentences(_plain(" ".join(paragraph))))
            paragraph.clear()

    for line in body.splitlines():
        if line.startswith("#") or not line.strip():
            flush()
            continue
        m = _ITEM.match(line)
        if m:
            flush()
            units.append(_plain(m.group(1)))
        elif line.strip() != "Options:":
            paragraph.append(line.strip())
    flush()
    return [u for u in units if u]


def allowed_facts(brief_markdown: str, finding: str | None = None) -> list[dict]:
    """N3's allowed facts (the design: "the brief's items, the Expected
    questions' answers and each finding's sentences"), with their ids:
    B<n> the brief's items and sentences outside the Expected questions,
    E<n> each Expected question's answer, F<n> the finding's sentences
    (only after a finding). A Not known item reads "It is not known
    <item>", so choosing one says that it is not known."""
    facts = []
    n = 0
    for title in tpl.section_titles(brief_markdown):
        if title == tpl.EXPECTED:
            continue
        for unit in _section_units(tpl.section_body(brief_markdown, title)):
            if unit == tpl.NOTHING_UNKNOWN:
                continue
            n += 1
            if title == tpl.NOT_KNOWN:  # "Whether X." -> "It is not known whether X."
                unit = f"It is not known {unit[:1].lower()}{unit[1:]}"
            facts.append({"id": f"B{n}", "text": unit})
    for i, (_q, answer) in enumerate(tpl.expected_questions(brief_markdown), 1):
        facts.append({"id": f"E{i}", "text": _plain(answer)})
    if finding:
        for i, sentence in enumerate(split_sentences(finding), 1):
            facts.append({"id": f"F{i}", "text": sentence})
    return facts


def facts_note(facts: list[dict]) -> str:
    """The system item that lists the allowed facts for N3."""
    return "[allowed facts]\n" + "\n".join(f"{f['id']}: {f['text']}" for f in facts)


def n3_schema(fact_ids: list[str]) -> dict:
    """The JSON schema of an N3 reply, with the allowed fact ids filled in."""
    schema = json.loads(N3_SCHEMA_FILE.read_text())
    out = copy.deepcopy(schema)
    out["properties"]["fact_ids"]["items"]["enum"] = list(fact_ids)
    if out["properties"]["connective"]["enum"] != list(CONNECTIVES) or \
            out["properties"]["case"]["enum"] != list(N3_CASES):
        raise ValueError("c9n_n3_schema.json does not match CONNECTIVES and N3_CASES")
    return out


def _clause(text: str) -> str:
    """A fact as a clause: its final full stop off."""
    return text.strip().rstrip(".").strip()


def render_n3(choice: dict, facts: list[dict], after_finding: bool = False) -> str:
    """The words of an N3 choice (c9_nudging.md, "N3's renderer").

    - an acknowledgement, or a choice with no fact: the fixed acknowledgement;
    - tentative: "I think <facts>, but let me check.";
    - answer, by connective: "I checked: <facts>." after a finding and
      "<facts>." before one (nothing has been checked yet), "I think
      <facts>.", "<facts>, but let me check.", or "<facts>. Let me check
      that; I'll come back to you."
    Facts are joined with "; " in the order chosen. An id that is not an
    allowed fact is a ValueError (the schema makes it impossible)."""
    by_id = {f["id"]: f["text"] for f in facts}
    ids = list(dict.fromkeys(choice.get("fact_ids") or []))
    unknown = [i for i in ids if i not in by_id]
    if unknown:
        raise ValueError(f"fact ids not allowed: {unknown}")
    case, connective = choice.get("case"), choice.get("connective")
    if case not in N3_CASES or connective not in CONNECTIVES:
        raise ValueError(f"not an N3 choice: {choice}")
    if case == "acknowledgement" or not ids:
        return ACK
    said = "; ".join(_clause(by_id[i]) for i in ids)
    if case == "tentative":
        return f"I think {said}, but let me check."
    if connective == "I checked":
        return f"I checked: {said}." if after_finding else f"{said}."
    if connective == "I think":
        return f"I think {said}."
    if connective == "but let me check":
        return f"{said}, but let me check."
    return f"{said}. {ACK}"


# --------------------------------------------------------------------------
# N4: the verifier gate
# --------------------------------------------------------------------------

def verifier_sources(brief_item: str, finding_item: str | None = None) -> str:
    """What the verifier checks against: the brief item (summary and
    Expected questions) and, after a finding, the finding."""
    parts = [f"[call brief]\n{brief_item}"]
    if finding_item:
        parts.append(f"[finding]\n{finding_item}")
    return "\n\n".join(parts)


def verifier_prompt(sources: str, question: str, sentences: list[str]) -> str:
    numbered = "\n".join(f"{i}. {s}" for i, s in enumerate(sentences, 1))
    text = VERIFIER_FILE.read_text()
    for key, value in (("sources", sources), ("question", question), ("sentences", numbered)):
        text = text.replace("{" + key + "}", value)
    return text


def verifier_schema(n: int) -> dict:
    """Exactly one keep/drop verdict per sentence."""
    return {"type": "object", "additionalProperties": False, "required": ["keep"],
            "properties": {"keep": {"type": "array", "items": {"type": "boolean"}, "minItems": n, "maxItems": n}}}


def gate(sentences: list[str], keep: list[bool]) -> str:
    """The kept sentences, unchanged and in order; the fixed acknowledgement
    when none is kept. `keep` must have one verdict per sentence."""
    if len(keep) != len(sentences):
        raise ValueError(f"{len(keep)} verdicts for {len(sentences)} sentences")
    kept = [s for s, k in zip(sentences, keep) if k]
    return " ".join(kept) if kept else ACK
