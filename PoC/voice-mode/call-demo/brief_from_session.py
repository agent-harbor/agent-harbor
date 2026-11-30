# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A call brief from a fleet session that waits on a question (the
operator's request of 2026-11-26, item 4: "pick up one stuck session from
the fleet, create a brief out of its situation/question").

Inputs, all read-only:

- the report of `fleet-campaign harvest`, which lists every agent session
  that waits for input, with the question it asked (read from its
  transcript): this tool reads that report as text and never connects to
  the session;
- a read-only snapshot of the session's workspace (a `git archive` of its
  HEAD, extracted into a directory of the caller's; never the live
  checkout), with the revision and the time it was taken.

It builds the situation record the VUC-C1 brief writer takes
(../brief/writer.py, the same record shape as
../brief/preregistration/situations.json): whose question it is, that the
session is waiting, the question and its options with the session's own
recommendation, and the spec and milestone sections of the snapshot that
name the question's identifiers, each cited by path and heading. The writer
then writes the brief and the talker summary with the model
(../brief/llm.py: gpu-server-001's llama.cpp, which needs the GPU lock).

    brief_from_session.py --harvest harvest.txt --session home-pc:ai:23 \\
        --snapshot DIR --repo agent-harbor --revision SHA --taken-at 2026-11-26T10:30:21Z \\
        --workspace '~/ah/llm-ha' [--question HA-Q1] [--kind call_request] --out OUT_DIR
    brief_from_session.py ... --situation-only     # the record alone, no model

OUT_DIR gets situation.json, brief.md, summary.txt and terms.json (0600). Nothing is
sent to the session; what the operator decides on the call is relayed, if
he confirms it afterwards, by the session's own manager.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "brief"))

# A session line of the harvest report:
# ===== <host> <session>:<window>.<pane> <name>@<manager> [<STATE>] cmd=... cwd=<dir> ...
_SESSION = re.compile(r"^===== (?P<host>\S+) (?P<win>\S+) (?P<title>\S+) \[(?P<state>[A-Z-]+)\](?P<rest>.*)$")
_QUESTION = re.compile(r"^  \[AskUserQuestion\] \((?P<header>[^)]*)\) (?P<text>.+)$")
_OPTION = re.compile(r"^    (?P<n>\d+)\. (?P<label>[^:]+?)(?P<rec> \(Recommended\))?: (?P<desc>.+)$")
# Task, question and milestone ids as the specs write them: HA-Q1, Q59, HA-M0, RLP-AREQ11.
_ID = re.compile(r"\b(?:[A-Z][A-Z0-9]*-)?(?:Q|M|AREQ)\d+\b")
_ID_LEADING = re.compile(r"^(?P<id>[A-Z][A-Z0-9]*-Q\d+):\s*")
_HEADING = re.compile(r"^(?P<marks>#{1,6}|\*{1,6})\s+(?P<title>.+?)\s*$")
TEXT_SUFFIXES = {".md", ".org", ".txt", ".toml", ".rs", ".py", ".ts", ".nix", ".json", ".yaml", ".yml"}


class SessionError(ValueError):
    """The session named is not in the report, or waits on no question."""


@dataclass
class Option:
    label: str
    description: str


@dataclass
class SessionQuestion:
    header: str
    text: str
    id: str | None
    options: list[Option] = field(default_factory=list)
    recommended: str | None = None


@dataclass
class Session:
    window: str  # host:session:window.pane
    name: str
    manager: str | None
    state: str
    cwd: str | None
    questions: list[SessionQuestion] = field(default_factory=list)


@dataclass
class Snapshot:
    root: Path
    repo: str
    revision: str
    taken_at: str
    workspace: str
    branch: str | None = None  # the checkout's branch; given, so the writer never guesses one


@dataclass
class Excerpt:
    path: str  # relative to the snapshot
    heading: str
    text: str
    hits: int


def parse_harvest(text: str) -> list[Session]:
    """The sessions of a `fleet-campaign harvest` report, with their questions.

    Each question's options are the numbered lines right after it; the menu
    the terminal draws below the questions (options without descriptions,
    "Type something.") ends the question list."""
    sessions: list[Session] = []
    current: SessionQuestion | None = None
    closed = False
    for line in text.splitlines():
        m = _SESSION.match(line)
        if m:
            title = m["title"]
            name, _, manager = title.partition("@")
            cwd = re.search(r"\bcwd=(\S+)", m["rest"])
            sessions.append(Session(window=f"{m['host']}:{m['win']}", name=name, manager=manager or None,
                                    state=m["state"], cwd=cwd[1] if cwd else None))
            current, closed = None, False
            continue
        if not sessions or closed:
            continue
        m = _QUESTION.match(line)
        if m:
            text_ = m["text"].strip()
            lead = _ID_LEADING.match(text_)
            current = SessionQuestion(header=m["header"], text=text_[lead.end():] if lead else text_,
                                      id=lead["id"] if lead else None)
            sessions[-1].questions.append(current)
            continue
        m = _OPTION.match(line)
        if m and current is not None:
            option = Option(label=m["label"].strip(), description=m["desc"].strip())
            current.options.append(option)
            if m["rec"]:
                current.recommended = option.label
            continue
        if current is not None and line.strip():
            closed = True  # the terminal's own menu, redrawn below the questions
    return sessions


def _window_key(window: str) -> str:
    return window if window.count(".") else f"{window}.0"


def find_session(sessions: list[Session], window: str) -> Session:
    """The session at host:session:window (the pane defaults to .0) that waits on a question."""
    want = _window_key(window)
    for s in sessions:
        if _window_key(s.window) == want:
            if s.state != "WAITING-QUESTION" or not s.questions:
                raise SessionError(f"{s.window} ({s.name}) is not waiting on a question: {s.state}")
            return s
    raise SessionError(f"no session at {window} in the harvest report")


def pick_question(session: Session, wanted: str | None) -> SessionQuestion:
    """The question named by its id (HA-Q1) or its header ("Withdrawal", any case); the first one by default."""
    if not wanted:
        return session.questions[0]
    for q in session.questions:
        if q.id == wanted or q.header.strip().lower() == wanted.strip().lower():
            return q
    raise SessionError(f"{session.window} does not wait on {wanted}")


# Code-like terms, for a question that names no id (2026-11-27: "Tick source",
# "Withdrawal"): code spans, command-line flags and snake_case names.
_CODE_SPAN = re.compile(r"`([^`]{2,80})`")
_FLAG = re.compile(r"(?<![\w-])--[a-z][a-z0-9-]{2,}")
_SNAKE = re.compile(r"\b[a-z][a-z0-9]*_[a-z0-9_]+\b")


def identifiers(q: SessionQuestion) -> list[str]:
    """The ids and code-like terms a question names, its own id first, each once, in order."""
    texts = [q.text] + [f"{o.label} {o.description}" for o in q.options]
    found = [q.id] if q.id else []
    for text in texts:
        found += _ID.findall(text)
    for text in texts:
        found += _CODE_SPAN.findall(text) + _FLAG.findall(text) + _SNAKE.findall(text)
    return list(dict.fromkeys(t.strip() for t in found if t and t.strip()))


def _sections(lines: list[str]):
    """(heading, level, start, end) of each section of a Markdown or Org file."""
    heads = []
    for i, line in enumerate(lines):
        m = _HEADING.match(line)
        if m:
            heads.append((m["title"], len(m["marks"]), i))
    for n, (title, level, start) in enumerate(heads):
        end = len(lines)
        for _t, lv, s in heads[n + 1:]:
            if lv <= level:
                end = s
                break
        # A section's own text: up to its first subsection, so a parent does not repeat its children.
        own_end = next((s for _t, _lv, s in heads[n + 1:] if s < end), end)
        yield title, level, start, own_end


def spec_context(root: Path, ids: list[str], max_chars: int = 24_000, ignore_case: bool = False,
                 prefix: bool = False) -> list[Excerpt]:
    """The sections of the snapshot's text files that name any of `ids`.

    Ranked: a section whose heading names the first id (the question itself)
    first, then by how many of the ids it names; kept until `max_chars`."""
    root = Path(root)
    flags = re.IGNORECASE if ignore_case else 0
    tail = "" if prefix else r"(?![\w-])"
    patterns = [re.compile(rf"(?<![\w-]){re.escape(i)}{tail}", flags) for i in ids]
    found: list[tuple[tuple, Excerpt]] = []
    for path in sorted(p for p in root.rglob("*") if p.is_file() and p.suffix in TEXT_SUFFIXES):
        try:
            content = path.read_text(encoding="utf-8")
        except (UnicodeDecodeError, OSError):
            continue
        if not any(p.search(content) for p in patterns):
            continue
        lines = content.splitlines()
        for title, _level, start, end in _sections(lines):
            body = "\n".join(lines[start:end]).strip()
            hits = sum(1 for p in patterns if p.search(body))
            if not hits:
                continue
            names_question = bool(ids) and bool(patterns[0].search(title))
            rank = (not names_question, -hits, str(path.relative_to(root)), start)
            found.append((rank, Excerpt(path=str(path.relative_to(root)), heading=title, text=body, hits=hits)))
    kept, used = [], 0
    for _rank, excerpt in sorted(found, key=lambda f: f[0]):
        if used + len(excerpt.text) > max_chars:
            room = max_chars - used
            if not kept and room > 0:  # the first section is kept, cut to the budget
                kept.append(Excerpt(excerpt.path, excerpt.heading, excerpt.text[:room], excerpt.hits))
            break
        kept.append(excerpt)
        used += len(excerpt.text)
    return kept


def situation(session: Session, question: SessionQuestion, snap: Snapshot, *, kind: str = "call_request",
              max_chars: int = 24_000) -> dict:
    """The brief writer's situation record for one question of a waiting session."""
    labels = [chr(ord("A") + i) for i in range(len(question.options))]
    options = [{"id": label, "description": f"{o.label}: {o.description}"}
               for label, o in zip(labels, question.options, strict=True)]
    recommended = next((label for label, o in zip(labels, question.options, strict=True)
                        if o.label == question.recommended), None)
    qid = question.id or question.header
    others = [q for q in session.questions if q is not question]
    excerpts = spec_context(snap.root, identifiers(question), max_chars=max_chars)
    if not excerpts:
        # No id or code term is in the snapshot: the header's own words (a stem, so
        # "Withdrawal" finds "withdrawn"), case-insensitively, as the last resort.
        words = [w.lower()[:7] for w in re.findall(r"[A-Za-z]{5,}", question.header)]
        excerpts = spec_context(snap.root, words, max_chars=max_chars, ignore_case=True, prefix=True)
    # By name: a window id ("arch:ai:5.0") is read out as noise (window 4a: "archai50").
    owner = session.name + (f", run by {session.manager}," if session.manager else "")
    record = {
        "id": f"{session.name}-{qid}",
        "title": f"{session.name}: {question.header}",
        "kind": kind,
        "urgency_reason": "fleet_blocked" if kind == "urgent" else None,
        "input": {
            "trigger": (f"The agent session {owner} is waiting on a question for the user, {qid} "
                        f"({question.header}); no work on it goes on until the user answers. "
                        f"Its manager, {session.manager or 'unknown'}, agreed to this call."),
            "what_happened": f"{qid}: {question.text}",
            "repos": [{"name": snap.repo, **({"branch": snap.branch} if snap.branch else {}), "head": snap.revision,
                       "note": f"read-only snapshot of {snap.workspace}, taken {snap.taken_at}"}],
            # By name only: the window id reaches speech otherwise (window 4a: "archai50").
            "sessions": [{"id": session.name, "agent": session.name, "state": f"waiting on question {qid}",
                          "task": f"the work in {session.cwd or snap.workspace}"}],
            "logs": [{"source": f"{e.path}, {e.heading}", "excerpt": e.text} for e in excerpts],
            "figures": {"snapshot taken": snap.taken_at, "snapshot revision": snap.revision},
            "options": options,
            "recommendation": {"option": recommended,
                               "reason": "the session recommends it; its reasons are in the option's description"}
            if recommended else None,
            # The session's other questions stay out: in window 4a MiniCPM-o took one of them
            # ("Premain plan") for the next item. Only that there are others is said.
            "unknowns": ([f"The session has {len(others)} other questions waiting; they are not this call's "
                          "decisions and are not discussed on it."] if others else [])
            + [f"Anything in the workspace after the snapshot ({snap.taken_at})."],
        },
    }
    return record


@dataclass
class Written:
    markdown: str  # the brief, its plain words first
    summary: str  # the talker summary, led by the plain words
    tokens: int  # the talker item's tokens
    within_limit: bool
    # The glossary terms the brief uses (glossary.used_in), each once, in glossary
    # order: the writers were told to keep them, and the call's Bulgarian STT prompt
    # leads with them (terms.json; VUC, agreed 2026-11-28).
    terms: list[str] = field(default_factory=list)


def glossary_terms(root: Path) -> list[str]:
    """The terms of the snapshot's glossary (specs/Glossary.md), or none without one."""
    import glossary  # noqa: PLC0415 - beside ../brief

    path = root / "specs" / "Glossary.md"
    try:
        return glossary.terms(path.read_text(encoding="utf-8", errors="replace"))
    except OSError:
        return []


def write(client, record: dict, kind: str, count, terms=()) -> Written:
    """The model's part (../brief/writer.py): the brief, its plain words
    (../brief/plain.py: no identifiers, inserted first), then the talker
    summary, which leads with the plain words. `count` gives a summary's
    talker tokens. `terms`: the project's glossary terms (glossary_terms); those
    the brief uses are kept as they are in the plain words (the operator after
    window 4b, 2026-11-28)."""
    import glossary  # noqa: PLC0415
    import plain as pl  # noqa: PLC0415 - the writer's modules, beside ../brief
    import writer  # noqa: PLC0415

    brief, markdown, _secs = writer.write_brief(client, record)
    # The model's title may itself begin "Call brief:", which the template already writes (window 3a).
    title = re.sub(r"^\s*call brief\s*:\s*", "", brief.title, flags=re.IGNORECASE)
    if title != brief.title:
        markdown = markdown.replace(f"# Call brief: {brief.title}", f"# Call brief: {title}", 1)
        brief.title = title
    used = glossary.used_in(list(terms), markdown)
    markdown = pl.with_plain(markdown, writer.write_plain(client, markdown, brief, terms=used))
    summary, tokens, within, _attempts, _ = writer.write_summary(client, markdown, kind, count, terms=used)
    return Written(markdown=markdown, summary=summary, tokens=tokens, within_limit=within, terms=used)


def save(out: Path, written: Written):
    """A written brief's files in `out`, each 0600: brief.md, summary.txt and
    terms.json (a JSON list; ../conductor/call_server.py's dir_brief_provider reads them)."""
    _write_private(out / "brief.md", written.markdown)
    _write_private(out / "summary.txt", written.summary)
    _write_private(out / "terms.json", json.dumps(written.terms, ensure_ascii=False))


def _write_private(path: Path, text: str):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        f.write(text)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--harvest", required=True, help="a saved `fleet-campaign harvest` report")
    ap.add_argument("--session", required=True, help="host:session:window of the waiting session")
    ap.add_argument("--question", help="the question's id or header (default: the first it waits on)")
    ap.add_argument("--snapshot", required=True, help="the extracted read-only snapshot of its workspace")
    ap.add_argument("--repo", required=True)
    ap.add_argument("--revision", required=True)
    ap.add_argument("--branch", help="the checkout's branch (git rev-parse --abbrev-ref HEAD)")
    ap.add_argument("--taken-at", required=True)
    ap.add_argument("--workspace", required=True, help="the live workspace's path (shown, never read)")
    ap.add_argument("--kind", choices=["call_request", "urgent"], default="call_request")
    ap.add_argument("--max-context", type=int, default=24_000, help="characters of spec context")
    ap.add_argument("--llm", help="the writer's model base URL (default: ../brief/llm.py's)")
    ap.add_argument("--out", required=True)
    ap.add_argument("--situation-only", action="store_true", help="write situation.json only, no model")
    ap.add_argument("--glossary", action="append", default=[],
                    help="a glossary whose terms the plain words keep (default: the snapshot's specs/Glossary.md); "
                         "may be given more than once")
    opts = ap.parse_args(argv)

    session = find_session(parse_harvest(Path(opts.harvest).read_text()), opts.session)
    question = pick_question(session, opts.question)
    snap = Snapshot(root=Path(opts.snapshot), repo=opts.repo, revision=opts.revision, taken_at=opts.taken_at,
                    workspace=opts.workspace, branch=opts.branch)
    record = situation(session, question, snap, kind=opts.kind, max_chars=opts.max_context)
    out = Path(opts.out)
    out.mkdir(mode=0o700, parents=True, exist_ok=True)
    _write_private(out / "situation.json", json.dumps(record, indent=1, ensure_ascii=False))
    if opts.situation_only:
        return 0

    from llm import Client  # noqa: PLC0415 - the model's client only when a brief is written
    from tokens import TalkerTokenizer  # noqa: PLC0415

    client = Client(opts.llm) if opts.llm else Client()
    terms = glossary_terms(snap.root)
    for path in opts.glossary:
        import glossary  # noqa: PLC0415 - beside ../brief

        terms += [t for t in glossary.terms(Path(path).read_text(encoding="utf-8")) if t not in terms]
    written = write(client, record, opts.kind, TalkerTokenizer().talker_item_tokens, terms=terms)
    save(out, written)
    print(f"brief.md, summary.txt, terms.json ({written.tokens} talker tokens"
          f"{'' if written.within_limit else ', OVER the limit'}) in {out}")
    return 0 if written.within_limit else 2


if __name__ == "__main__":
    sys.exit(main())
