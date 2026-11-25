#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Scrub a captured Claude Code for web cloud-session API answer into a fixture.

Governing spec: ``specs/3rd-Party-Agents/Claude-Code-Web.md`` § Test fixtures.
The fixtures live in ``crates/ah-claude-cloud/tests/fixtures/``.

What is kept:

* every key that is not id-shaped, and every number, boolean and ``null``;
* RFC 3339 / ISO 8601 timestamps;
* the ``sequence_num`` and ``next_cursor`` values that are digit-only strings
  (live events number ``sequence_num`` from ``"1"`` as a string, and an events
  page's ``next_cursor`` is its last event's ``sequence_num``): a position in
  a session's event stream is not private, and the fixtures need it to resume
  from a recorded sequence;
* the values of the fields the state mapping reads (``status``,
  ``worker_status``, ``status_bucket``, ``connection_status``,
  ``status_category``; spec § Fields the state mapping reads), the rate-limit
  window names ``status`` prints (``rateLimitType``, ``overageStatus``), and
  the structural discriminators a fixture needs to stay usable (``type``,
  ``subtype``, ``event_type``, ``role``, ``environment_kind``, ``source``,
  ``behavior``, ``tool_name``). For these
  keys a value is kept only when it is identifier-shaped
  (``[A-Za-z][A-Za-z0-9_]{0,63}``), which no e-mail address, URL, token or
  sentence is; anything else is scrubbed like free text.

Everything else that is a string -- ids, titles, repository and branch names,
URLs, e-mail addresses, tokens, free text -- is replaced by a placeholder that
is stable within one run (the same input string always gets the same
placeholder) and keeps the shape a parser needs: a ``session_…`` id stays a
valid session id, a UUID stays a UUID, a ``claude/…`` branch stays a branch,
a URL stays a URL.

An object key that is id-shaped -- a UUID, or a prefixed id such as
``toolu_01Ab…``, ``session_…``, ``cse_…``, ``msg_…`` (a lower-case prefix,
``_``, then at least eight id characters with a digit or an upper-case letter
among them, which no field name like ``status_category`` has) -- is replaced
by the same placeholder the string gets as a value, so a map keyed by tool-use
ids still lines up with the ``tool_use_id`` values that name them.

Before writing anything the output is checked, and refused (exit 3, nothing
written) if it still holds an ``sk-ant-`` token, a JWT-looking string or an
e-mail address -- keys that are not id-shaped are kept verbatim, so a key can
carry one.

Usage::

    python3 -I scripts/scrub-cloud-fixture.py CAPTURE.json [-o FIXTURE.json]
    python3 -I scripts/scrub-cloud-fixture.py --self-test

``CAPTURE.json`` may be ``-`` for standard input; without ``-o`` the result
goes to standard output. Exit codes: 0 written, 2 usage or unreadable input,
3 refused by the secret check, 1 self-test failure.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from typing import Any

# Keys whose identifier-shaped values are kept (see the module docstring).
STATE_KEYS = frozenset(
    {"status", "worker_status", "status_bucket", "connection_status", "status_category"}
)
RATE_LIMIT_KEYS = frozenset({"rateLimitType", "overageStatus"})
STRUCTURAL_KEYS = frozenset(
    {"type", "subtype", "event_type", "role", "environment_kind", "source", "behavior", "tool_name"}
)
KEPT_VALUE_KEYS = STATE_KEYS | RATE_LIMIT_KEYS | STRUCTURAL_KEYS
IDENTIFIER_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_]{0,63}$")
# Keys whose digit-only values are kept (see the module docstring).
POSITION_KEYS = frozenset({"sequence_num", "next_cursor"})
DIGITS_RE = re.compile(r"^[0-9]{1,20}$")

TIMESTAMP_RE = re.compile(
    r"^\d{4}-\d{2}-\d{2}([T ]\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:?\d{2})?)?$"
)
UUID_RE = re.compile(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")
URL_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*://")
# A prefixed id such as session_01AbC, cse_…, toolu_…, req_…, evt_….
PREFIXED_ID_RE = re.compile(r"^([a-z]{2,12})_[A-Za-z0-9_-]+$")
BRANCH_RE = re.compile(r"^claude/")
# An id-shaped object key: a prefixed id whose tail has a digit or an
# upper-case letter (field names have neither), or a UUID.
ID_KEY_RE = re.compile(r"^[a-z]{2,12}_(?=[A-Za-z0-9_-]*[0-9A-Z])[A-Za-z0-9_-]{8,}$")

# The refusal check (spec: "refuses to write output that still holds a
# sk-ant- token, a JWT-looking string or an e-mail address").
SECRET_PATTERNS = (
    ("an sk-ant- token", re.compile(r"sk-ant-")),
    ("a JWT-looking string", re.compile(r"eyJ[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]*")),
    ("an e-mail address", re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}")),
)


class Refused(Exception):
    """The output still holds something the secret check forbids."""


class Scrubber:
    """Replaces strings with placeholders that are stable within one run."""

    def __init__(self) -> None:
        self._seen: dict[str, str] = {}

    def placeholder(self, value: str) -> str:
        if value in self._seen:
            return self._seen[value]
        n = len(self._seen) + 1
        if UUID_RE.match(value):
            out = f"00000000-0000-4000-8000-{n:012d}"
        elif URL_RE.match(value):
            out = f"https://example.invalid/scrubbed-{n}"
        elif BRANCH_RE.match(value):
            out = f"claude/scrubbed-{n}"
        elif "@" not in value and (m := PREFIXED_ID_RE.match(value)) and len(value) <= 128:
            out = f"{m.group(1)}_scrubbed{n}"
        else:
            out = f"scrubbed-{n}"
        self._seen[value] = out
        return out

    def scrub_key(self, key: str) -> str:
        """An id-shaped key becomes its placeholder; any other key is kept."""
        if UUID_RE.match(key) or (ID_KEY_RE.match(key) and len(key) <= 128):
            return self.placeholder(key)
        return key

    def scrub(self, value: Any, key: str | None = None) -> Any:
        if isinstance(value, dict):
            return {self.scrub_key(k): self.scrub(v, k) for k, v in value.items()}
        if isinstance(value, list):
            return [self.scrub(v, key) for v in value]
        if isinstance(value, str):
            if TIMESTAMP_RE.match(value):
                return value
            if key in KEPT_VALUE_KEYS and IDENTIFIER_RE.match(value):
                return value
            if key in POSITION_KEYS and DIGITS_RE.match(value):
                return value
            return self.placeholder(value)
        # Numbers, booleans and null are kept.
        return value


def check_no_secrets(text: str) -> None:
    """Raises Refused naming the first kind of secret found (never the value)."""
    for kind, pattern in SECRET_PATTERNS:
        if pattern.search(text):
            raise Refused(f"the scrubbed output still holds {kind}")


def scrub_document(doc: Any) -> str:
    """The scrubbed document as JSON text, after the secret check."""
    text = json.dumps(Scrubber().scrub(doc), indent=2, ensure_ascii=False) + "\n"
    check_no_secrets(text)
    return text


def self_test() -> int:
    """Checks the scrubber rules on an embedded sample. Returns an exit code."""
    failures: list[str] = []

    def expect(cond: bool, what: str) -> None:
        if not cond:
            failures.append(what)

    sample = {
        "data": [
            {
                "id": "session_01HandMadeAbc",
                "title": "Fix the login bug for alice@example.com",
                "status": "active",
                "worker_status": "requires_action",
                "status_bucket": "blocked",
                "connection_status": "disconnected",
                "status_line": "Running cargo test",
                "created_at": "2026-11-20T10:00:00.123Z",
                "user_message_count": 3,
                "unread": True,
                "session_url": "https://claude.ai/code/session_01HandMadeAbc",
                "config": {"sources": [{"url": "https://github.com/acme/secret-repo", "revision": "main"}]},
                "external_metadata": {
                    "current_branches": {"": "claude/fix-login-a1b2c3"},
                    "pending_action": {"tool_name": "Bash", "request_id": "req_0123abc"},
                    "rate_limit_info": {
                        "status": "rejected",
                        "rateLimitType": "seven_day_overage_included",
                        "overageStatus": "rejected",
                        "unifiedWindows": {"five_hour": {"utilization": 0.9, "resetsAt": 1795000000}},
                    },
                    "post_turn_summary": {"status_category": "need_input", "status_detail": "Waiting on bob"},
                },
                "post_turn_summary": {"status_category": "see https://claude.ai/x"},
                "token_echo": "sk-ant-oat01-abcdefghijklmnop",
                "jwt": "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2lnbmF0dXJl",
                "status_novel": "brand_new_value",
                "type": "Hello there, a sentence",
                "sequence_num": "42",
                "tool_use_id": "toolu_01AbCdEfGh2345",
                "tool_inputs": {
                    "toolu_01AbCdEfGh2345": {"command": "ls"},
                    "6a1f0c3e-1b2c-4d5e-8f90-abcdefabcdef": 1,
                },
            },
            {"id": "session_01HandMadeAbc", "status": "a@b.example.org", "sequence_num": "4x2"},
        ],
        "events": {"data": [{"sequence_num": "16108"}, {"sequence_num": 7}], "next_cursor": "16099"},
        "next_cursor": "opaque-cursor-xyz",
        "uuid": "5f0c8a3e-1b2c-4d5e-8f90-123456789abc",
    }
    try:
        out = json.loads(scrub_document(sample))
    except Refused as e:
        print(f"FAIL: the sample was refused: {e}", file=sys.stderr)
        return 1
    first, second = out["data"]
    meta = first["external_metadata"]

    # Kept: keys, numbers, booleans, timestamps, state-mapping values.
    expect(set(first) == set(sample["data"][0]), "keys that are not id-shaped are kept")
    expect(first["status"] == "active", "status kept")
    expect(first["worker_status"] == "requires_action", "worker_status kept")
    expect(first["status_bucket"] == "blocked", "status_bucket kept")
    expect(first["connection_status"] == "disconnected", "connection_status kept")
    expect(meta["rate_limit_info"]["status"] == "rejected", "rate-limit status kept")
    expect(meta["rate_limit_info"]["rateLimitType"] == "seven_day_overage_included", "rateLimitType kept")
    expect(meta["rate_limit_info"]["overageStatus"] == "rejected", "overageStatus kept")
    expect(meta["post_turn_summary"]["status_category"] == "need_input", "status_category kept")
    expect(meta["post_turn_summary"]["status_detail"].startswith("scrubbed-"), "status_detail replaced")
    expect(
        first["post_turn_summary"]["status_category"].startswith("scrubbed-"),
        "a non-identifier status_category is replaced",
    )
    expect(meta["pending_action"]["tool_name"] == "Bash", "tool_name kept")
    expect(first["created_at"] == "2026-11-20T10:00:00.123Z", "timestamp kept")
    expect(first["user_message_count"] == 3 and first["unread"] is True, "numbers and booleans kept")
    expect(meta["rate_limit_info"]["unifiedWindows"]["five_hour"] == {"utilization": 0.9, "resetsAt": 1795000000}, "windows kept")

    # Replaced, stably and in shape.
    expect(first["id"] != "session_01HandMadeAbc", "session id replaced")
    expect(re.match(r"^(?:session|cse)_[A-Za-z0-9_-]+$", first["id"]) is not None, "session id keeps its shape")
    expect(second["id"] == first["id"], "the same id gets the same placeholder")
    expect(meta["pending_action"]["request_id"].startswith("req_scrubbed"), "request id keeps its prefix")
    expect(set(meta["current_branches"]) == {""}, "the current_branches key is kept")
    expect(meta["current_branches"][""].startswith("claude/scrubbed-"), "branch replaced as a branch")
    expect(first["session_url"].startswith("https://example.invalid/"), "URL replaced as a URL")
    expect("secret-repo" not in json.dumps(out) and "acme" not in json.dumps(out), "repository replaced")
    expect(first["title"].startswith("scrubbed-"), "title replaced")
    expect(first["status_line"].startswith("scrubbed-"), "free text replaced")
    expect(out["next_cursor"].startswith("scrubbed-"), "cursor replaced")
    expect(UUID_RE.match(out["uuid"]) is not None and out["uuid"] != sample["uuid"], "uuid replaced as a uuid")
    expect(first["status_novel"] != "brand_new_value", "an unlisted key's value is replaced")
    expect(first["type"].startswith("scrubbed-"), "a non-identifier value of a kept key is replaced")
    expect(second["status"].startswith("scrubbed-"), "an e-mail under a kept key is replaced")
    # Positions: digit-only sequence numbers and cursors are kept.
    expect(first["sequence_num"] == "42", "a digit-string sequence_num is kept")
    expect(out["events"]["data"] == [{"sequence_num": "16108"}, {"sequence_num": 7}], "sequence numbers kept")
    expect(out["events"]["next_cursor"] == "16099", "a digit-only next_cursor is kept")
    expect(second["sequence_num"].startswith("scrubbed-"), "a non-digit sequence_num is replaced")

    # Id-shaped keys are replaced by the placeholder of the same string as a
    # value; other keys are kept.
    inputs = first["tool_inputs"]
    expect("toolu_01AbCdEfGh2345" not in json.dumps(out), "a tool-use id key is replaced")
    expect(first["tool_use_id"].startswith("toolu_scrubbed"), "a tool-use id value keeps its prefix")
    expect(first["tool_use_id"] in inputs, "a key gets the same placeholder as the same id as a value")
    uuid_keys = [k for k in inputs if UUID_RE.match(k)]
    expect(len(uuid_keys) == 1 and uuid_keys[0] != "6a1f0c3e-1b2c-4d5e-8f90-abcdefabcdef", "a uuid key is replaced as a uuid")
    probe = Scrubber()
    for kept in ("session_id", "status_category", "rate_limit_info", "tool_use_id", "worker_status", "parent_tool_use_id"):
        expect(probe.scrub_key(kept) == kept, f"the field name {kept} is kept as a key")
    for replaced in ("session_01HandMadeAbc", "cse_01ABCDEFGH", "msg_01XyZ12345", "toolu_vrtx_01AbCdEf"):
        expect(probe.scrub_key(replaced) != replaced, f"the id key {replaced} is replaced")

    text = json.dumps(out)
    expect("sk-ant-" not in text and "eyJ" not in text and "@" not in text, "no token, JWT or e-mail remains")

    # The refusal check: keys are kept, so a secret in a key must refuse.
    for bad, kind in (
        ({"alice@example.com": 1}, "e-mail"),
        ({"sk-ant-oat01-xyz": 1}, "sk-ant-"),
        ({"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig": 1}, "JWT"),
    ):
        try:
            scrub_document(bad)
            failures.append(f"a {kind} in a key is refused")
        except Refused as e:
            expect(kind in str(e), f"the refusal names the {kind}")
            expect("alice" not in str(e) and "oat01" not in str(e), "the refusal does not print the value")

    for f in failures:
        print(f"FAIL: {f}", file=sys.stderr)
    if failures:
        return 1
    print("scrub-cloud-fixture self-test: ok")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("capture", nargs="?", help="captured JSON answer, or - for stdin")
    parser.add_argument("-o", "--output", help="where to write the fixture (default: stdout)")
    parser.add_argument("--self-test", action="store_true", help="check the scrubber rules and exit")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    if not args.capture:
        parser.print_usage(sys.stderr)
        return 2
    try:
        if args.capture == "-":
            doc = json.load(sys.stdin)
        else:
            with open(args.capture, encoding="utf-8") as f:
                doc = json.load(f)
    except (OSError, ValueError) as e:
        # json's message is positional; it does not echo the capture.
        print(f"cannot read the capture: {type(e).__name__}: {e}", file=sys.stderr)
        return 2
    try:
        text = scrub_document(doc)
    except Refused as e:
        print(f"refused: {e}; nothing was written", file=sys.stderr)
        return 3
    if args.output:
        with open(args.output, "w", encoding="utf-8") as f:
            f.write(text)
    else:
        sys.stdout.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
