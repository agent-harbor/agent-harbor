# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""TaskDraft structuring of a project, a spec or a long dictation
(specs/Voice-Dictation-Intents.md § Structuring; milestone VUC-I2 of
milestones/2026-11-21-Voice-Use-Cases.milestones.org).

§ Structuring has a `DialogueBackend` (`local-manager`, `browser-chat` or
`api-realtime`, Voice-Backend-System.md) structure the text into a
`TaskDraft`: requirements, constraints, repository target, branch target,
desired agents, model preferences and risk notes. No `local-manager`
backend exists as runnable code: crates/ah-voice/src/manager_call.rs has
only a scripted mock call, and its `TaskDraft` (id, description, confirmed,
turns, artifact ids) has none of those fields. So, as the VUC-I2 brief
allows, this is the same model a local Manager would use, gpu-server-001's
llama.cpp (Qwen3.6-35B-A3B, ../brief/llm.py: temperature 0, seed 1234,
thinking off), behind the structuring prompt § Structuring describes.

The draft's identifier fields are held to the workspace context: the
repository is one of the context's or null, and agents and models are names
from the context's lists (the JSON schema's enums), so the backend cannot
invent one; the branch is free text (a dictation may name a new branch).

Also here, shared by i2_bench.py and check_i2_results.py: the pre-registered
scoring of a draft against its key (`score_draft`) and the invented-value
test (`invented_values`). Their rules are in i2_corpus.py's docstring.

Standard library only (plus ../brief/llm.py).
"""

from __future__ import annotations

import json
import re
import sys
from dataclasses import asdict, dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "brief"))

import llm  # noqa: E402

TEXT_FIELDS = ("requirements", "constraints", "risk_notes")
NAME_FIELDS = ("agents", "models")
SCALAR_FIELDS = ("repository", "branch")
FIELDS = ("requirements", "constraints", "repository", "branch", "agents", "models", "risk_notes")
KINDS = ("project", "spec", "task")
MAX_TOKENS = 900


@dataclass(frozen=True)
class Context:
    """What the structurer knows besides the dictation: the workspace."""
    repositories: dict  # name -> its branches
    agents: tuple[str, ...]
    models: tuple[str, ...]

    def describe(self) -> str:
        repos = "; ".join(f"{r} (branches: {', '.join(b)})" for r, b in self.repositories.items())
        return (f"Repositories: {repos}\nAgents: {', '.join(self.agents)}\nModels: {', '.join(self.models)}")

    def words(self) -> str:
        return " ".join([*self.repositories, *(b for bs in self.repositories.values() for b in bs),
                         *self.agents, *self.models])

    def to_dict(self) -> dict:
        return {"repositories": {k: list(v) for k, v in self.repositories.items()}, "agents": list(self.agents),
                "models": list(self.models)}


def schema(ctx: Context) -> dict:
    strings = {"type": "array", "items": {"type": "string"}}
    return {
        "type": "object",
        "properties": {
            "requirements": strings,
            "constraints": strings,
            "repository": {"type": ["string", "null"], "enum": [*ctx.repositories, None]},
            "branch": {"type": ["string", "null"]},
            "agents": {"type": "array", "items": {"type": "string", "enum": list(ctx.agents)}},
            "models": {"type": "array", "items": {"type": "string", "enum": list(ctx.models)}},
            "risk_notes": strings,
        },
        "required": list(FIELDS),
        "additionalProperties": False,
    }


SYSTEM = """You turn a user's dictated {kind} into a TaskDraft for Agent Harbor, a tool that
runs coding agents. The dictation is already transcribed. Fill these fields from what the
user said, and from the workspace below only to name what the user referred to:

- requirements: what is to be built, written or done; one short item per thing the user
  asked for.
- constraints: limits on how it is done: what must not happen, what it must stay
  compatible with, budgets, deadlines, limits and fixed choices.
- repository: the repository the user named, from the workspace list; null if none named.
- branch: the branch the user named (an existing one, or a new one they named); null if
  none named.
- agents: the coding agents the user asked for, from the workspace list; empty if none.
- models: the models the user asked for, from the workspace list; empty if none.
- risk_notes: risks, dangers or things to watch out for that the user mentioned; empty if
  none.

Use the user's own words: copy their phrases rather than rewording them. Never add a requirement, constraint, risk, repository, branch,
agent or model the user did not say: an empty list or null is correct when they said
nothing about it. Answer with the JSON object only."""


@dataclass
class Draft:
    fields: dict
    raw: str = ""
    error: str | None = None
    secs: float = 0.0
    usage: dict = field(default_factory=dict)

    def to_dict(self) -> dict:
        return asdict(self)


def messages(text: str, kind: str, ctx: Context) -> list[dict]:
    if kind not in KINDS:
        raise ValueError(f"unknown kind {kind!r}")
    return [{"role": "system", "content": SYSTEM.format(kind=kind)},
            {"role": "user", "content": f"Workspace:\n{ctx.describe()}\n\nDictation: {text}"}]


def empty_fields() -> dict:
    return {f: ([] if f not in SCALAR_FIELDS else None) for f in FIELDS}


def parse_reply(raw: str) -> Draft:
    """The model's reply as a Draft. A reply that is not an object is a Draft
    with every field empty and the reason (every keyed field then scores
    wrong). Values of the wrong type are dropped."""
    try:
        data = json.loads(raw)
        if not isinstance(data, dict):
            raise ValueError("not an object")
    except ValueError as e:
        return Draft(empty_fields(), raw=raw, error=f"not JSON: {e}")
    out = empty_fields()
    for f in FIELDS:
        v = data.get(f)
        if f in SCALAR_FIELDS:
            out[f] = v if isinstance(v, str) and v.strip() else None
        else:
            out[f] = [x for x in v if isinstance(x, str) and x.strip()] if isinstance(v, list) else []
    return Draft(out, raw=raw)


def structure(text: str, kind: str, ctx: Context, client: llm.Client) -> Draft:
    reply = client.chat(messages(text, kind, ctx), MAX_TOKENS, json_schema=schema(ctx))
    draft = parse_reply(reply.text)
    if reply.finish_reason not in (None, "stop") and draft.error is None:
        draft.error = f"finish_reason {reply.finish_reason}"
    draft.secs = round(reply.secs, 3)
    draft.usage = reply.usage
    return draft


# --------------------------------------------------------------------------
# scoring (pre-registered in i2_corpus.py)
# --------------------------------------------------------------------------


def norm(text: str) -> str:
    """Lowercase, every run of non-alphanumerics one space."""
    return " ".join(re.sub(r"[^a-z0-9]+", " ", text.lower()).split())


def alnum(text: str) -> str:
    return re.sub(r"[^a-z0-9]+", "", text.lower())


def item_matches(output: str, key_item: dict) -> bool:
    """A key item ({"match": [[alt, ...], ...]}) matches an output string when
    every group has an alternative that is a substring of the normalized
    output."""
    o = norm(output)
    return all(any(norm(alt) in o for alt in group) for group in key_item["match"])


def accepted_fields(key_item: dict, home: str) -> set:
    return {home, *key_item.get("alt", [])}


def score_draft(fields: dict, key: dict) -> dict:
    """Each of the seven fields right or wrong against the key.

    Text fields: right when every key item of the field is matched by an
    output item in a field that accepts it (its own, or one in its `alt`),
    and no output item of the field is misfiled (matches a key item that this
    field does not accept, and none it does). Scalar fields: equal after
    alnum(), or both null. Name fields: the same set."""
    result = {}
    all_items = [(f, k) for f in TEXT_FIELDS for k in key[f]]
    for f in TEXT_FIELDS:
        ok = True
        for k in key[f]:
            if not any(item_matches(o, k) for g in accepted_fields(k, f) for o in fields.get(g) or []):
                ok = False
        for o in fields.get(f) or []:
            own = any(item_matches(o, k) for hf, k in all_items if f in accepted_fields(k, hf))
            other = any(item_matches(o, k) for hf, k in all_items if f not in accepted_fields(k, hf))
            if other and not own:
                ok = False
        result[f] = ok
    for f in SCALAR_FIELDS:
        a, b = fields.get(f), key[f]
        result[f] = (a is None and b is None) or (a is not None and b is not None and alnum(a) == alnum(b))
    for f in NAME_FIELDS:
        result[f] = {alnum(x) for x in fields.get(f) or []} == {alnum(x) for x in key[f]}
    return result


STOP = set("""
about after also able been before being both could does doing done each every from have into just like
make made more most much must need needs only other over same should some such than that their them
then there these they this those under until very want were what when where which while will with
would your always never without using use used uses support supports ensure ensures implement
implements include includes including provide provides allow allows create creates add adds new
define defines defined describe describes specify specifies cover covers covering handle handles handling
strategy approach mechanism ability""".split())


def content_words(text: str) -> list[str]:
    return [w for w in norm(text).split() if len(w) >= 4 and w not in STOP and not w.isdigit()]


def supported(word: str, source_words: set) -> bool:
    """A word is supported when its first five letters (or all of a shorter
    word) begin a word of the source."""
    stem = word[:5]
    return any(s.startswith(stem) or (len(s) >= 4 and word.startswith(s)) for s in source_words)


SUPPORT_MIN = 0.5


def invented_values(fields: dict, dictation: str, ctx: Context) -> list[dict]:
    """The draft's values that are in neither the dictation nor its context.

    Repository, branch, agent and model values: invented when alnum(value) is
    not a substring of alnum(dictation + context). Text items: invented when
    fewer than SUPPORT_MIN of their content words (four letters or more, not
    in STOP) are supported by the dictation's and the context's words; an
    item with no content word is not invented."""
    source = f"{dictation} {ctx.words()}"
    flat = alnum(source)
    words = set(norm(source).split())
    out = []
    for f in SCALAR_FIELDS:
        v = fields.get(f)
        if v is not None and alnum(v) not in flat:
            out.append({"field": f, "value": v})
    for f in NAME_FIELDS:
        for v in fields.get(f) or []:
            if alnum(v) not in flat:
                out.append({"field": f, "value": v})
    for f in TEXT_FIELDS:
        for v in fields.get(f) or []:
            cw = content_words(v)
            if cw:
                share = sum(supported(w, words) for w in cw) / len(cw)
                if share < SUPPORT_MIN:
                    out.append({"field": f, "value": v, "support": round(share, 3)})
    return out
