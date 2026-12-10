#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Docs check for the proposed AMPA amendment "Handoff URLs are bearer secrets".

An AMPA ``inbound/human_attention`` request carries the adapter's
``visual_handoff_url``: the live view of the bot's signed-in browser or desktop
session, so whoever opens it drives the bot's account. The proposed amendment,
``specs/Agent-Messaging-and-Presence-Adapters.md`` section 10.7, makes that URL
a bearer secret. It is delivered only to the addressed person, over an
authenticated channel. It is single-use, refused 60 seconds after it is minted,
and bound to that person's identity, which is checked at redemption. Every sink
gets a placeholder, and no log line carries it. The section carries a threat
model row and acceptance criteria to match. The specs that hand the URL on
(Notification Routing, the UI-automation adapter guide, Computer Use) point at
that section.

This script checks that the specs say so. It is a grep over the spec text, with
whitespace collapsed so that a rewrap or a re-padded table is not a failure.

Like every scanner, it is wrong by default, so ``main`` calibrates it before it
believes any result (the control). In each spec, a sentence that stands before
and after the amendment must match, and a sentinel that is in no spec must not.
The section reader must find a known sentence inside a known section and must
not find the next section's text there. Each rule is then searched for in its
own section only, so the same words elsewhere in the file cannot satisfy it.

``--mutations`` proves the check. It applies each mutation in ``MUTATIONS`` to
an in-memory copy of the specs and requires the contract to fail on every one.
The unmutated copy must pass first, so each failure is attributable to its
mutation. The first mutation is the reverting one: section 10.7 taken out of
the AMPA spec. ``--root <checkout>`` points the check at another tree, such as
the commit before the amendment, where it must fail.

Run: ``python3 tests/ampa_handoff_secret_doc_contract.py [--root DIR] [--mutations]``.
The full report goes to a log file of its own. On success one line is printed;
on failure the failed rules are printed, with the log's path and size.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from pathlib import Path
import re
import sys
import tempfile

DEFAULT_ROOT = Path(__file__).resolve().parents[1]

AMPA = "specs/Agent-Messaging-and-Presence-Adapters.md"
NR = "specs/Notification-Routing.md"
UIA = "specs/UI-Automation-Adapter-Authoring.md"
CU = "specs/Computer-Use/Computer-Use.md"
FILES = (AMPA, NR, UIA, CU)

SECTION_10_7 = "### 10.7 Handoff URLs are bearer secrets `[status:proposed]`"
# The GitHub anchor of SECTION_10_7, which every pointer to it must use.
ANCHOR_10_7 = "107-handoff-urls-are-bearer-secrets-statusproposed"
PLACEHOLDER = "<redacted: sign in to the inbox to open the live page>"

# Calibration: a sentence of each spec that stands with and without the
# amendment (so it matches at the base as well), and a sentinel in no spec.
KNOWN_PRESENT = {
    AMPA: "#### `inbound/human_attention` payload (v1.1)",
    NR: "## requestHumanAttention JS API (Automation Sources)",
    UIA: "The SDK is the same shape for browser and desktop; only the action verbs differ.",
    CU: "#### Human-attention handoff API",
}
KNOWN_ABSENT = "ampa-handoff-doc-contract-calibration-sentinel"


class ContractError(RuntimeError):
    """The specs stopped stating a rule of the amendment."""


@dataclass(frozen=True)
class Rule:
    """One statement the amended specs must make (or must no longer make).

    ``section`` is a heading line of ``path``; the rule is searched for from
    that heading to the next heading of the same or a higher level. ``None``
    means the whole file. ``pattern`` is a regular expression over the
    whitespace-collapsed text; ``present=False`` requires it to be absent.
    """

    name: str
    path: str
    section: str | None
    pattern: str
    present: bool = True


def lit(text: str) -> str:
    """A pattern matching ``text`` literally, with its whitespace collapsed."""
    return re.escape(collapse(text))


def collapse(text: str) -> str:
    return re.sub(r"\s+", " ", text).strip()


RULES: tuple[Rule, ...] = (
    # ---- AMPA section 10.7: the amendment itself, marked proposed ----------
    Rule("status-proposed", AMPA, SECTION_10_7, lit("**Status: proposed, not approved.** Nothing in this section is implemented.")),
    Rule(
        "only-to-addressed-person-over-authenticated-channel",
        AMPA,
        SECTION_10_7,
        lit("**HS3 — Delivered only to the addressed person, over an authenticated channel.** A handoff link exists only in the response to the addressed person's own request"),
    ),
    Rule(
        "minted-only-over-an-authenticated-channel",
        AMPA,
        SECTION_10_7,
        lit("which the inbox's take-over action makes with the person's credential, over TLS or on loopback; the host mints over no other channel."),
    ),
    Rule("nothing-else-carries-a-link", AMPA, SECTION_10_7, lit("Nothing else ever carries a link: no sink, no read, no stream event, no message to the adapter.")),
    Rule("single-use", AMPA, SECTION_10_7, lit("**HS4 — Single-use, and the only way to the view.**")),
    Rule("second-use-refused", AMPA, SECTION_10_7, lit("refuses: a ticket already spent or revoked (`410`, audited as `handoff_link_spent`);")),
    Rule(
        "only-way-to-the-view",
        AMPA,
        SECTION_10_7,
        lit("`GET /api/v1/notifications/{id}/remote-view` and its socket answer `404` for such a request"),
    ),
    Rule("ttl-stated", AMPA, SECTION_10_7, lit("**HS5 — Short-lived: the TTL is 60 seconds.** A link is refused (`410`, audited as `handoff_link_expired`) once 60 seconds have passed since it was minted")),
    Rule("identity-bound", AMPA, SECTION_10_7, lit("**HS6 — Bound to the person's identity, checked at redemption.**")),
    Rule(
        "identity-checked-at-redemption",
        AMPA,
        SECTION_10_7,
        lit("the host records that credential's digest with the ticket, and the redemption must present the same credential."),
    ),
    Rule(
        "other-identity-refused",
        AMPA,
        SECTION_10_7,
        lit("Any other credential (the person's other UI credential included), an agent's session or SDK token, or none is refused (`403`, audited as `handoff_link_identity_refused`)."),
    ),
    Rule("no-sink-gets-the-url", AMPA, SECTION_10_7, lit("**HS7 — Every sink gets a placeholder.** No sink ever receives the view URL, its token or a link.")),
    Rule("placeholder-everywhere", AMPA, SECTION_10_7, lit(f"Every delivery, the WebUI inbox's included, carries the placeholder `{PLACEHOLDER}` in the URL's place")),
    Rule("no-read-returns-it", AMPA, SECTION_10_7, lit("returns the view URL, its token or a link, to any caller, the addressed person included.")),
    Rule("logs-never-contain-it", AMPA, SECTION_10_7, lit("**HS8 — Logs never contain it.**")),
    Rule("no-log-at-any-level", AMPA, SECTION_10_7, lit("carries the view URL, its token or a link, at any level, `trace` included.")),
    Rule("view-url-kept-by-host", AMPA, SECTION_10_7, lit("**HS1 — The host keeps the view URL.** The host takes the view URL out of the request before it publishes it")),
    Rule("attested-view-only", AMPA, SECTION_10_7, lit("It keeps only a view it can gate: the remote view of the primitive session bound to the install")),
    Rule("person-answered", AMPA, SECTION_10_7, lit("**HS2 — Person-answered.**")),
    Rule(
        "answer-bound-to-host-copy",
        AMPA,
        SECTION_10_7,
        lit("The person's answer is bound to the host's own copy of the view URL, not to a field of the notification"),
    ),
    Rule("sink-answers-refused", AMPA, SECTION_10_7, lit("an answer from a sink (a chat reply or an email reply, a 2FA code typed into either included) is refused")),
    Rule("request-end", AMPA, SECTION_10_7, lit("**HS9 — The request's end.**")),
    # The threat model row for the finding: a table row, not prose.
    Rule(
        "threat-row-sink-reader",
        AMPA,
        SECTION_10_7,
        r"\| A reader of any notification sink takes over the bot's signed-in session with the handoff URL[^|]*\| "
        r"The delivery carries the placeholder and a pointer to the signed-in inbox, never the view URL, its token or a link \(HS7\) \|",
    ),
    Rule("threat-row-log-reader", AMPA, SECTION_10_7, r"\| A reader of a log:[^|]*\| No line carries the view URL, its token or a link, at any level"),
    Rule("threat-row-used-link", AMPA, SECTION_10_7, r"\| A holder of a used or revoked link[^|]*\| Refused \(`410`\) and audited; nothing is served \(HS4\) \|"),
    Rule(
        "threat-row-other-identity",
        AMPA,
        SECTION_10_7,
        r"\| A holder of an unused link without the credential it was minted with[^|]*\| Refused \(`403`\) and audited; the attempt spends the link \(HS6\) \|",
    ),
    Rule("threat-row-other-way-in", AMPA, SECTION_10_7, r"\| A way to the view other than a link[^|]*\| `/remote-view` answers `404` for a kept view"),
    # The acceptance criteria the task names, and the rest of the set.
    Rule("ac-sink-message", AMPA, SECTION_10_7, lit("**HS-AC1 — A sink message holds no usable URL.**")),
    Rule("ac-log-line", AMPA, SECTION_10_7, lit("**HS-AC2 — A log line holds no usable URL.**")),
    Rule("ac-second-use", AMPA, SECTION_10_7, lit("**HS-AC3 — A second use is refused.**")),
    Rule("ac-other-identity", AMPA, SECTION_10_7, lit("**HS-AC4 — Another identity is refused.**")),
    Rule("ac-ttl", AMPA, SECTION_10_7, lit("**HS-AC5 — The TTL holds.**")),
    Rule("ac-store", AMPA, SECTION_10_7, lit("**HS-AC8 — The store holds no usable URL.**")),
    Rule("ac-one-way-in", AMPA, SECTION_10_7, lit("**HS-AC9 — Only the addressed person mints, and a link is the only way in.**")),
    # ---- Elsewhere in the AMPA spec: the payload and conformance pointers ---
    Rule(
        "ampa-payload-pointer",
        AMPA,
        "#### `inbound/human_attention` payload (v1.1)",
        lit("_Proposed (§10.7):_ it is a bearer secret; the host keeps it from every sink, read and log"),
    ),
    Rule(
        "ampa-conformance-item",
        AMPA,
        "## 15. Conformance",
        lit("_Proposed (§10.7):_ for a host that accepts `inbound/human_attention`, meets acceptance criteria HS-AC1 to HS-AC9 of §10.7"),
    ),
    # ---- Notification Routing: no sink embeds an AMPA request's URL -------
    Rule(
        "nr-sink-hint-rule-gone",
        NR,
        None,
        lit("Sinks that support interactive viewports embed the URL."),
        present=False,
    ),
    Rule(
        "nr-ampa-exception",
        NR,
        "## requestHumanAttention JS API (Automation Sources)",
        lit("An AMPA request, though person-answered, shows its URL nowhere, the signed-in inbox and the person's own reads included (proposed, below)."),
    ),
    Rule(
        "nr-person-answered-pointer",
        NR,
        "## requestHumanAttention JS API (Automation Sources)",
        lit("An AMPA request is stricter: its URL never enters the notification"),
    ),
    Rule(
        "nr-subsection-points-at-10-7",
        NR,
        "### Handoff URLs of AMPA requests `[status:proposed]`",
        lit(f"follows [AMPA § 10.7](Agent-Messaging-and-Presence-Adapters.md#{ANCHOR_10_7})."),
    ),
    Rule(
        "nr-every-sink-and-read-placeholder",
        NR,
        "### Handoff URLs of AMPA requests `[status:proposed]`",
        lit("so every sink, `webui_inbox` included, and every read of the notification carry the placeholder"),
    ),
    Rule(
        "nr-single-use-ttl-identity",
        NR,
        "### Handoff URLs of AMPA requests `[status:proposed]`",
        lit("The link is single-use, is refused 60 seconds after it is minted, and is redeemed"),
    ),
    Rule("nr-verification-sinks", NR, "## Verification Points", r"26\. _Proposed \(§ Handoff URLs of AMPA requests\):_ an `AmpaAttention` notification"),
    Rule("nr-verification-logs", NR, "## Verification Points", r"27\. _Proposed \(§ Handoff URLs of AMPA requests\):_ no log line"),
    Rule("nr-verification-redemption", NR, "## Verification Points", r"28\. _Proposed \(§ Handoff URLs of AMPA requests\):_ a handoff link opens the view once"),
    # ---- The UI-automation adapter guide and Computer Use -----------------
    Rule(
        "uia-sdk-never-logs-it",
        UIA,
        "### Surface",
        lit("The SDK sends it only in `visual_handoff_url`, never logs or persists it, and never puts it into a title, a body or `extras`"),
    ),
    Rule(
        "uia-bootstrap-no-url-to-sinks",
        UIA,
        "### 2. First-time login (human bootstrap)",
        lit("in steps 3 and 4 the URL does not travel through Notification Routing."),
    ),
    Rule("uia-sink-answers-refused", UIA, "### 6. Login-expired handoff", lit("a request with a view is answered only in the signed-in inbox or in the view.")),
    Rule("uia-handoff-test-checks-criteria", UIA, "### Login-handoff test", lit("it mints a handoff link with that person's test credential and redeems it once.")),
    Rule("uia-checklist-item", UIA, "## Conformance checklist", lit("_Proposed (AMPA § 10.7):_ never logs or persists its view URL")),
    Rule(
        "cu-no-sink-gets-the-desktop-url",
        CU,
        "#### Human-attention handoff API",
        lit("for a request an AMPA UI-automation adapter raises, no sink gets the RustDesk or VNC URL. The Slack message gets no button to the session;"),
    ),
)


def heading_level(line: str) -> int:
    match = re.match(r"^(#{1,6})\s", line)
    return len(match.group(1)) if match else 0


def section(text: str, heading: str) -> str | None:
    """The text from the line ``heading`` to the next heading of its level or above.

    Lines inside fenced code blocks are never taken for headings. ``None``
    when ``heading`` is not a line of ``text``.
    """
    lines = text.splitlines()
    try:
        start = lines.index(heading)
    except ValueError:
        return None
    level = heading_level(heading)
    out = [lines[start]]
    fenced = False
    for line in lines[start + 1 :]:
        if line.lstrip().startswith("```"):
            fenced = not fenced
        elif not fenced and 0 < heading_level(line) <= level:
            break
        out.append(line)
    return "\n".join(out)


def github_slug(heading: str) -> str:
    """GitHub's anchor for a heading line: lowercased, punctuation dropped."""
    text = re.sub(r"^#{1,6}\s+", "", heading).strip().lower()
    return re.sub(r"[^\w\- ]", "", text).replace(" ", "-")


def found(pattern: str, text: str) -> bool:
    return re.search(pattern, collapse(text)) is not None


def calibrate(docs: dict[str, str]) -> list[str]:
    """The control: the matcher must say yes and no correctly on these files."""
    problems = []
    for path, sentence in KNOWN_PRESENT.items():
        if not found(lit(sentence), docs[path]):
            problems.append(f"calibration: the known-present sentence of {path} did not match: {sentence!r}")
        if found(lit(KNOWN_ABSENT), docs[path]):
            problems.append(f"calibration: the known-absent sentinel matched in {path}")
    conformance = section(docs[AMPA], "## 15. Conformance")
    if conformance is None or not found(lit("Implements at least the JSON-RPC over stdio binding"), conformance):
        problems.append("calibration: the section reader did not find a known sentence of AMPA section 15")
    elif found(lit("## 16. Reference SDKs"), conformance):
        problems.append("calibration: the section reader ran past the end of AMPA section 15")
    if github_slug("### 23.1 A Docker-compatible API in a static-mode sandbox `[status:proposed]`") != (
        "231-a-docker-compatible-api-in-a-static-mode-sandbox-statusproposed"
    ):
        problems.append("calibration: the slug function disagrees with an anchor the specs already use")
    return problems


def check(docs: dict[str, str]) -> list[str]:
    """Every rule that the specs in ``docs`` break, as one message each."""
    failures = []
    for rule in RULES:
        text = docs[rule.path] if rule.section is None else section(docs[rule.path], rule.section)
        if text is None:
            failures.append(f"{rule.name}: {rule.path} has no section {rule.section!r}")
        elif found(rule.pattern, text) != rule.present:
            where = rule.path if rule.section is None else f"{rule.path} § {rule.section}"
            verb = "must state" if rule.present else "must not state"
            failures.append(f"{rule.name}: {where} {verb} /{rule.pattern}/")
    # Every pointer to section 10.7 must resolve to its heading.
    if SECTION_10_7 in docs[AMPA].splitlines() and github_slug(SECTION_10_7) != ANCHOR_10_7:
        failures.append(f"anchor: section 10.7's anchor is {github_slug(SECTION_10_7)!r}, not {ANCHOR_10_7!r}")
    for path, text in docs.items():
        for fragment in re.findall(r"Agent-Messaging-and-Presence-Adapters\.md#(107-[a-z0-9-]*)", text):
            if fragment != ANCHOR_10_7:
                failures.append(f"anchor: {path} links #{fragment}, which is not section 10.7's anchor")
    return failures


def run(docs: dict[str, str]) -> list[str]:
    """Calibration first; a check whose matcher fails calibration proves nothing."""
    return calibrate(docs) or check(docs)


def drop_section_10_7(text: str) -> str:
    body = section(text, SECTION_10_7)
    if body is None:
        raise ValueError("section 10.7 is absent, so the reverting mutation cannot apply")
    return text.replace(body + "\n", "", 1)


def replace_once(old: str, new: str):
    def apply(text: str) -> str:
        if text.count(old) != 1:
            raise ValueError(f"the mutation's text occurs {text.count(old)} times, not once: {old[:60]!r}")
        return text.replace(old, new, 1)

    return apply


def replace_first(old: str, new: str):
    def apply(text: str) -> str:
        if old not in text:
            raise ValueError(f"the mutation's text does not occur: {old[:60]!r}")
        return text.replace(old, new, 1)

    return apply


# name -> (file, mutation). Each is an edit the check exists to reject; the
# first takes the amendment's core out again.
MUTATIONS = {
    "revert-section-10-7": (AMPA, drop_section_10_7),
    "ttl-unstated": (AMPA, replace_once("Short-lived: the TTL is 60 seconds.", "Short-lived.")),
    "second-use-allowed": (AMPA, replace_once("a ticket already spent or revoked (`410`, audited as `handoff_link_spent`); ", "")),
    "identity-unchecked": (AMPA, replace_once(", and the redemption must present the same credential", "")),
    "a-sink-gets-the-url": (AMPA, replace_once("No sink ever receives the view URL, its token or a link.", "Sinks that can open the view receive the view URL.")),
    "logs-may-carry-it": (AMPA, replace_once("at any level, `trace` included.", "except at `trace` level.")),
    "remote-view-still-open": (
        AMPA,
        replace_once("`GET /api/v1/notifications/{id}/remote-view` and its socket answer `404` for such a request, and ", ""),
    ),
    "answer-bound-to-a-notification-field": (
        AMPA,
        replace_once("not to a field of the notification", "as `payload.extras.visual_handoff_url` holds it"),
    ),
    "threat-row-dropped": (AMPA, lambda text: re.sub(r"(?m)^\| A reader of any notification sink takes over.*\n", "", text, count=1)),
    "log-criterion-dropped": (AMPA, lambda text: re.sub(r"(?m)^2\. \*\*HS-AC2 — .*\n", "", text, count=1)),
    "sinks-embed-the-url-again": (
        NR,
        replace_once(
            "  /// The host's screencast/VNC URL for visual handoff. A bearer secret:\n",
            "  /// The host's screencast/VNC URL for visual handoff.\n  /// Sinks that support interactive viewports embed the URL.\n",
        ),
    ),
    "nr-pointer-dropped": (NR, replace_once("### Handoff URLs of AMPA requests `[status:proposed]`\n", "")),
    "anchor-drifted": (UIA, replace_first(f"#{ANCHOR_10_7})", "#107-handoff-urls)")),
}


def load(root: Path) -> dict[str, str]:
    docs = {}
    for path in FILES:
        file = root / path
        if not file.is_file():
            raise ContractError(f"{file} is absent; the check cannot run without it (absent is an error, never a pass)")
        docs[path] = file.read_text(encoding="utf-8")
    return docs


def prove_by_mutation(docs: dict[str, str]) -> list[str]:
    """Each mutation must fail the check; the unmutated copy must pass first."""
    baseline = run(docs)
    if baseline:
        return ["the unmutated specs fail, so no mutation result is attributable:"] + baseline
    problems = []
    for name, (path, mutate) in MUTATIONS.items():
        mutated = dict(docs)
        try:
            mutated[path] = mutate(docs[path])
        except ValueError as error:
            problems.append(f"mutation {name}: does not apply: {error}")
            continue
        if mutated[path] == docs[path]:
            problems.append(f"mutation {name}: changed nothing")
        elif not run(mutated):
            problems.append(f"mutation {name}: the check still passes, so it does not guard this rule")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="the checkout to check (default: this one)")
    parser.add_argument("--mutations", action="store_true", help="prove the check: every mutation must fail it")
    args = parser.parse_args()

    log = tempfile.NamedTemporaryFile(
        "w", prefix="ampa-handoff-doc-contract-", suffix=".log", delete=False, encoding="utf-8"
    )
    with log:
        log.write(f"root: {args.root.resolve()}\nmode: {'mutations' if args.mutations else 'contract'}\n")
        try:
            docs = load(args.root)
            problems = prove_by_mutation(docs) if args.mutations else run(docs)
        except ContractError as error:
            problems = [str(error)]
        for problem in problems:
            log.write(f"FAIL {problem}\n")
        log.write(f"rules: {len(RULES)}, mutations: {len(MUTATIONS)}, problems: {len(problems)}\n")

    log_path = Path(log.name)
    if problems:
        for problem in problems:
            print(f"FAIL {problem}", file=sys.stderr)
        print(f"log: {log_path} ({log_path.stat().st_size} bytes)", file=sys.stderr)
        return 1
    what = f"{len(MUTATIONS)} mutations each fail it" if args.mutations else f"{len(RULES)} rules hold"
    print(f"ok: AMPA handoff-URL amendment, {what} (log: {log_path})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
