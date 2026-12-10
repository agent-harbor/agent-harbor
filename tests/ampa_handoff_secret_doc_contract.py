#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Docs check for the proposed AMPA amendment "Handoff URLs are bearer secrets".

An AMPA ``inbound/human_attention`` request carries the adapter's
``visual_handoff_url``: the live view of the bot's signed-in browser or desktop
session, so whoever opens it drives the bot's account. The proposed amendment,
``specs/Agent-Messaging-and-Presence-Adapters.md`` section 10.7, makes that URL
a bearer secret, for both kinds the router publishes such a request as
(``AmpaAttention`` and ``AmpaAccountFlagged``). It is delivered only to the
addressed person, over an authenticated channel. It is single-use, refused 60
seconds after it is minted, and bound to that person's identity, which is
checked at redemption, in constant time. A link is redeemed by a ``POST`` with
the ticket in the body, never through a URL. Every sink (every variant of the
router's ``SinkKind``) gets a placeholder, and no log line carries it. Until the
host can attest an adapter's view it keeps none, and says so (HS10). The section
carries a threat model and acceptance criteria to match, and names the code
that still publishes the URL and the issue record that tracks it. The specs that
hand the URL on (Notification Routing, the UI-automation adapter guide,
Computer Use) point at that section.

This script checks that the specs say so. It is a grep over the spec text, with
whitespace collapsed so that a rewrap or a re-padded table is not a failure. Two
checks go beyond the text of one rule: HS7's list of sink kinds must name every
variant of ``SinkKind`` in ``crates/ah-notification-routing/src/model.rs``, and
every link in the amended sections must reach an existing file and, for a
Markdown target, an existing heading.

Like every scanner, it is wrong by default, so ``main`` calibrates it before it
believes any result (the control). In each spec, a sentence that stands before
and after the amendment must match, and a sentinel that is in no spec must not.
The section reader must find a known sentence inside a known section and must
not find the next section's text there, and the ``SinkKind`` reader must find
known variants and no doc-comment words. Each rule is then searched for in its
own section only, so the same words elsewhere in the file cannot satisfy it.

``--mutations`` proves the check. It applies each mutation in ``MUTATIONS`` to
an in-memory copy of the files and requires the contract to fail on every one.
The unmutated copy must pass first, so each failure is attributable to its
mutation. The first mutation is the reverting one: section 10.7 taken out of
the AMPA spec. ``--root <checkout>`` points the check at another tree, such as
the commit before the amendment, where it must fail.

The rules quote the proposed text. Approving the section, or rewording it,
means editing the rules that quote it in the same change. So does closing the
issue record that section 10.7 links: the fix that closes it also removes the
sentence saying the bridge still publishes the URL, and that sentence's rules.

Run: ``python3 tests/ampa_handoff_secret_doc_contract.py [--root DIR] [--mutations]``,
or ``just check-ampa-handoff-doc``, which runs both. The full report goes to a
log file of its own. On success one line is printed; on failure the failed
rules are printed, with the log's path and size.
"""

from __future__ import annotations

import argparse
from collections.abc import Callable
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
SPECS = (AMPA, NR, UIA, CU)
# The router's sink kinds. HS7 must list every one: a list that leaves some
# out reads as exhaustive to whoever writes the conformance test from it.
SINK_KIND_SOURCE = "crates/ah-notification-routing/src/model.rs"
FILES = SPECS + (SINK_KIND_SOURCE,)

SECTION_10_7 = "### 10.7 Handoff URLs are bearer secrets `[status:proposed]`"
# The GitHub anchor of SECTION_10_7, which every pointer to it must use.
ANCHOR_10_7 = "107-handoff-urls-are-bearer-secrets-statusproposed"
PAYLOAD = "#### `inbound/human_attention` payload (v1.1)"
CONFORMANCE = "## 15. Conformance"
NR_JS_API = "## requestHumanAttention JS API (Automation Sources)"
NR_SUBSECTION = "### Handoff URLs of AMPA requests `[status:proposed]`"
NR_VERIFICATION = "## Verification Points"
UIA_SURFACE = "### Surface"
UIA_BOOTSTRAP = "### 2. First-time login (human bootstrap)"
UIA_LOGIN_EXPIRED = "### 6. Login-expired handoff"
UIA_HANDOFF_TEST = "### Login-handoff test"
UIA_CHECKLIST = "## Conformance checklist"
CU_HANDOFF = "#### Human-attention handoff API"

PLACEHOLDER = "<redacted: sign in to the inbox to open the live page>"
# HS10's notice, which AMPA and Notification Routing must spell alike.
UNAVAILABLE = "<take-over unavailable: the host cannot yet verify this adapter's live view>"
ISSUE_LINK = r"\[The issue record\]\(\.\./issues/2026-12-10-[a-z0-9-]+\.org\) tracks that leak"

# Calibration: a sentence of each spec that stands with and without the
# amendment (so it matches at the base as well), and a sentinel in no spec.
KNOWN_PRESENT = {
    AMPA: "#### `inbound/human_attention` payload (v1.1)",
    NR: "## requestHumanAttention JS API (Automation Sources)",
    UIA: "The SDK is the same shape for browser and desktop; only the action verbs differ.",
    CU: "#### Human-attention handoff API",
}
KNOWN_ABSENT = "ampa-handoff-doc-contract-calibration-sentinel"

# The sections whose links must resolve: the amendment and its pointers.
# NR_JS_API holds NR_SUBSECTION and the person-answered pointer before it.
LINKED_SECTIONS = (
    (AMPA, SECTION_10_7),
    (AMPA, PAYLOAD),
    (NR, NR_JS_API),
    (UIA, UIA_SURFACE),
    (UIA, UIA_BOOTSTRAP),
    (UIA, UIA_LOGIN_EXPIRED),
    (UIA, UIA_HANDOFF_TEST),
    (CU, CU_HANDOFF),
)


class ContractError(RuntimeError):
    """The check cannot run: a file it reads is absent or unreadable."""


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


def collapse(text: str) -> str:
    return re.sub(r"\s+", " ", text).strip()


def lit(text: str) -> str:
    """A pattern matching ``text`` literally, with its whitespace collapsed."""
    return re.escape(collapse(text))


def proposed_vp(number: int, text: str) -> str:
    """A verification point of Notification Routing's proposed AMPA subsection."""
    return rf"{number}\. " + lit(f"_Proposed (§ Handoff URLs of AMPA requests):_ {text}")


RULES: tuple[Rule, ...] = (
    # ---- AMPA section 10.7: the amendment itself, marked proposed ----------
    Rule("status-proposed", AMPA, SECTION_10_7, lit("**Status: proposed, not approved.** Nothing in this section is implemented.")),
    # Review finding 1: the code publishes the URL today, and a record tracks it.
    Rule(
        "current-bridge-leak-stated",
        AMPA,
        SECTION_10_7,
        lit(
            "Until it is implemented, the notification bridge publishes that URL as the adapter sent it: "
            "`build_ampa_new_notification` (`ah-notification-routing`) copies it into `payload.extras.visual_handoff_url` "
            "of a notification that is not person-answered, so every sink and every read shows it."
        ),
    ),
    Rule("issue-record-linked", AMPA, SECTION_10_7, ISSUE_LINK),
    # Review finding 2: both kinds an AMPA request is published as.
    Rule("every-kind", AMPA, SECTION_10_7, lit("The `visual_handoff_url` of an `inbound/human_attention` request, of any `kind`, is the adapter's **view URL**")),
    Rule(
        "account-flagged-alike",
        AMPA,
        SECTION_10_7,
        lit(
            "Notification Routing publishes an `account_flagged` request as `AmpaAccountFlagged`, a kind operators route to "
            "escalated sinks (a pager, an SMS), and every other kind as `AmpaAttention`; this section treats the two alike."
        ),
    ),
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
    # Review finding 7b: the mint route's refusals, in order.
    Rule(
        "mint-refusal-order",
        AMPA,
        SECTION_10_7,
        lit(
            "The route decides in this order: a call without the person's credential, with an agent's session or SDK token, "
            "or over a channel that is neither TLS nor loopback is refused (`403`, audited as `handoff_link_refused`); "
            "an unknown notification answers `404`; a request that has ended answers `409`, although HS9 has deleted its view by then; "
            "a request whose view the host does not keep answers `404`."
        ),
    ),
    Rule("single-use", AMPA, SECTION_10_7, lit("**HS4 — Single-use, and the only way to the view.**")),
    # Review finding 5: redemption is a POST with the ticket in its body, on
    # an authenticated channel, and no URL carries a ticket.
    Rule(
        "redeem-by-post",
        AMPA,
        SECTION_10_7,
        lit("`POST /api/v1/handoff-links/redeem` on the origin that minted it, with the ticket in the request body."),
    ),
    Rule(
        "no-url-carries-a-ticket",
        AMPA,
        SECTION_10_7,
        lit(
            "No URL ever carries a ticket, so no browser history, prefetch, speculative page load, `Referer` header or access-log line holds one; "
            "the route answers every other method with `405` and never reads a ticket from a path or a query string."
        ),
    ),
    Rule("second-use-refused", AMPA, SECTION_10_7, lit("refuses: a ticket already spent or revoked (`410`, audited as `handoff_link_spent`);")),
    Rule(
        "redemption-on-an-authenticated-channel",
        AMPA,
        SECTION_10_7,
        lit("a redemption over a channel that is neither TLS nor loopback, or with an `Origin` other than the host's (`403`, `handoff_link_refused`);"),
    ),
    Rule(
        "socket-on-the-same-channel",
        AMPA,
        SECTION_10_7,
        lit("The served page opens its one socket on the same origin and over the same kind of channel, TLS or loopback, as the redemption."),
    ),
    Rule("no-ticket-in-a-path", AMPA, None, lit("/api/v1/handoff-links/{ticket}"), present=False),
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
    # Review finding 7a: the comparison is constant-time.
    Rule(
        "constant-time-comparison",
        AMPA,
        SECTION_10_7,
        lit("The host compares the two digests in constant time, as `constant_time_eq` in the `person_answer` module of `ah-notification-routing` compares an answer proof."),
    ),
    Rule(
        "other-identity-refused",
        AMPA,
        SECTION_10_7,
        lit("Any other credential (the person's other UI credential included), an agent's session or SDK token, or none is refused (`403`, audited as `handoff_link_identity_refused`)."),
    ),
    Rule("no-sink-gets-the-url", AMPA, SECTION_10_7, lit("**HS7 — Every sink gets a placeholder.** No sink ever receives the view URL, its token or a link.")),
    Rule("placeholder-everywhere", AMPA, SECTION_10_7, lit(f"Every delivery, the WebUI inbox's included, carries the placeholder `{PLACEHOLDER}` in the URL's place")),
    # Review finding 3: every sink kind, by name, the chat-session and email
    # sinks included (the SinkKind cross-check in `check` keeps it complete).
    Rule(
        "every-sink-kind",
        AMPA,
        SECTION_10_7,
        lit(
            "This holds for every sink kind, which is every variant of `SinkKind`: `CommunicationChannel(*)`, `WebUiInbox`, "
            "`ChatSession`, `Email`, `AgentSession`, `Webhook`, `Mqtt`, `Push`, `Screen`, `Sms` and `Custom(*)`, whichever of them "
            "the `PresenceAware` resolver picks, and any variant added later."
        ),
    ),
    Rule(
        "escalated-account-flagged",
        AMPA,
        SECTION_10_7,
        lit("and for an `account_flagged` request that its routes escalate to a pager or an SMS as for any other."),
    ),
    Rule("no-read-returns-it", AMPA, SECTION_10_7, lit("returns the view URL, its token or a link, to any caller, the addressed person included.")),
    Rule("logs-never-contain-it", AMPA, SECTION_10_7, lit("**HS8 — Logs never contain it.**")),
    Rule("no-log-at-any-level", AMPA, SECTION_10_7, lit("carries the view URL, its token or a link, at any level, `trace` included.")),
    Rule(
        "no-ticket-in-an-access-log",
        AMPA,
        SECTION_10_7,
        lit("the host never logs the bodies of the mint and redemption routes, and a reverse proxy that a deployment puts in front of the host must not log them either."),
    ),
    Rule("view-url-kept-by-host", AMPA, SECTION_10_7, lit("**HS1 — The host keeps the view URL.** The host takes the view URL out of the request before it publishes it")),
    Rule("attested-view-only", AMPA, SECTION_10_7, lit("It keeps only a view it can gate: the remote view of the primitive session bound to the install")),
    Rule(
        "no-attestation-yet",
        AMPA,
        SECTION_10_7,
        lit("No such attestation exists yet for an AMPA adapter's primitive, so until one does the host keeps no view at all (HS10)."),
    ),
    Rule("person-answered", AMPA, SECTION_10_7, lit("**HS2 — Person-answered.**")),
    Rule(
        "answer-bound-to-host-copy",
        AMPA,
        SECTION_10_7,
        lit("The person's answer is bound to the host's own copy of the view URL, not to a field of the notification"),
    ),
    Rule("sink-answers-refused", AMPA, SECTION_10_7, lit("an answer from a sink (a chat reply or an email reply, a 2FA code typed into either included) is refused")),
    Rule("request-end", AMPA, SECTION_10_7, lit("**HS9 — The request's end.**")),
    # Review finding 4: the interim, stated as a rule, never silent.
    Rule("interim-rule", AMPA, SECTION_10_7, lit("**HS10 — Until a view can be attested, the host keeps none.**")),
    Rule(
        "interim-drops-and-audits",
        AMPA,
        SECTION_10_7,
        lit(
            "It drops every `visual_handoff_url` as HS1 drops an unattested one (never stored or forwarded, audited as "
            "`ampa_handoff_url_refused` with the reason `unattested`) and publishes the request without a handoff"
        ),
    ),
    Rule(
        "interim-never-silent",
        AMPA,
        SECTION_10_7,
        lit(
            f"The drop is never silent: every delivery and every read of such a request carries the **unavailable notice** `{UNAVAILABLE}` "
            "where HS7 puts the placeholder, and `ah adapter list` and `ah adapter inspect` (§13.3) show the install's take-over "
            "as unavailable, with that reason."
        ),
    ),
    Rule("interim-no-legacy-setting", AMPA, SECTION_10_7, lit("No setting publishes the view URL instead.")),
    Rule("interim-not-person-answered", AMPA, SECTION_10_7, lit("Such a request has no view, so it is not person-answered (HS2).")),
    Rule(
        "interim-bootstrap-path",
        AMPA,
        SECTION_10_7,
        lit(
            "Before the bootstrap, the operator signs the install's browser profile in at the host's own desktop, in a `--headed` "
            "instance of that profile"
        ),
    ),
    # The threat model rows: table rows, not prose.
    Rule(
        "threat-row-sink-reader",
        AMPA,
        SECTION_10_7,
        r"\| A reader of any notification sink takes over the bot's signed-in session with the handoff URL[^|]*\| "
        r"The delivery carries the placeholder and a pointer to the signed-in inbox, never the view URL, its token or a link \(HS7\) \|",
    ),
    Rule(
        "threat-row-names-the-escalated-sinks",
        AMPA,
        SECTION_10_7,
        r"\| A reader of any notification sink[^|]*an agent's chat session, an email inbox[^|]*"
        r"a push, paging or SMS provider an `account_flagged` request is escalated to",
    ),
    Rule("threat-row-log-reader", AMPA, SECTION_10_7, r"\| A reader of a log:[^|]*\| No line carries the view URL, its token or a link, at any level"),
    Rule("threat-row-used-link", AMPA, SECTION_10_7, r"\| A holder of a used or revoked link[^|]*\| Refused \(`410`\) and audited; nothing is served \(HS4\) \|"),
    Rule(
        "threat-row-other-identity",
        AMPA,
        SECTION_10_7,
        r"\| A holder of an unused link without the credential it was minted with[^|]*\| Refused \(`403`\) and audited; the attempt spends the link \(HS6\) \|",
    ),
    Rule(
        "threat-row-network-observer",
        AMPA,
        SECTION_10_7,
        r"\| A network observer between the person's client and the host[^|]*\| The mint, the redemption, the served page and its socket go over TLS or loopback, on one origin",
    ),
    Rule("threat-row-timing", AMPA, SECTION_10_7, r"\| A timing probe of the redemption's credential check \| The credential digests are compared in constant time"),
    Rule("threat-row-other-way-in", AMPA, SECTION_10_7, r"\| A way to the view other than a link[^|]*\| `/remote-view` answers `404` for a kept view"),
    Rule(
        "threat-row-unattested",
        AMPA,
        SECTION_10_7,
        r"\| A view URL the host cannot attest, while no attestation mechanism exists \| Dropped and audited; every delivery and read carries the unavailable notice",
    ),
    # The acceptance criteria the task names, and the rest of the set.
    Rule("ac-sink-message", AMPA, SECTION_10_7, lit("**HS-AC1 — A sink message holds no usable URL.**")),
    Rule(
        "ac-sink-message-both-kinds-every-sink",
        AMPA,
        SECTION_10_7,
        lit(
            "once with `kind = account_flagged` (`AmpaAccountFlagged`) and once with another kind (`AmpaAttention`), is routed to "
            "every `SinkKind`, `ChatSession` and `Email` included"
        ),
    ),
    Rule("ac-log-line", AMPA, SECTION_10_7, lit("**HS-AC2 — A log line holds no usable URL.**")),
    Rule("ac-second-use", AMPA, SECTION_10_7, lit("**HS-AC3 — A second use is refused.**")),
    Rule("ac-other-identity", AMPA, SECTION_10_7, lit("**HS-AC4 — Another identity is refused.**")),
    Rule("ac-ttl", AMPA, SECTION_10_7, lit("**HS-AC5 — The TTL holds.**")),
    Rule("ac-store", AMPA, SECTION_10_7, lit("**HS-AC8 — The store holds no usable URL.**")),
    Rule("ac-one-way-in", AMPA, SECTION_10_7, lit("**HS-AC9 — Only the addressed person mints, and a link is the only way in.**")),
    Rule("ac-redeem-get-refused", AMPA, SECTION_10_7, lit("the redemption route answers `405` to a `GET`")),
    Rule("ac-authenticated-channel", AMPA, SECTION_10_7, lit("**HS-AC10 — Every step is on an authenticated channel.**")),
    Rule("ac-interim", AMPA, SECTION_10_7, lit("**HS-AC11 — Until a view can be attested, none is kept.**")),
    Rule(
        "ac-which-apply-meanwhile",
        AMPA,
        SECTION_10_7,
        lit(
            "While HS10 holds, the host keeps no view and mints no link, so what needs one waits for an approved attestation "
            "mechanism: HS-AC3, HS-AC4 and HS-AC5, the minting and redemption in HS-AC2, the clauses of HS-AC9 on `/remote-view` "
            "and on an answer from a sink, and the redemption half of HS-AC10. Every other criterion applies from the start."
        ),
    ),
    # ---- Elsewhere in the AMPA spec: the payload and conformance pointers ---
    Rule("ampa-payload-pointer", AMPA, PAYLOAD, lit("_Proposed (§10.7):_ it is a bearer secret; the host keeps it from every sink, read and log")),
    Rule(
        "ampa-payload-every-kind-and-interim",
        AMPA,
        PAYLOAD,
        lit("This holds for every `kind`, `account_flagged` included. Until the host can attest an adapter's view it keeps none"),
    ),
    Rule(
        "ampa-conformance-item",
        AMPA,
        CONFORMANCE,
        lit("_Proposed (§10.7):_ for a host that accepts `inbound/human_attention`, meets acceptance criteria HS-AC1 to HS-AC11 of §10.7"),
    ),
    # ---- Notification Routing: no sink embeds an AMPA request's URL -------
    Rule("nr-sink-hint-rule-gone", NR, None, lit("Sinks that support interactive viewports embed the URL."), present=False),
    Rule("nr-no-ticket-in-a-path", NR, None, lit("/api/v1/handoff-links/{ticket}"), present=False),
    Rule(
        "nr-ampa-exception",
        NR,
        NR_JS_API,
        lit(
            "An AMPA request, which the proposal below publishes person-answered, would show its URL nowhere, "
            "the signed-in inbox and the person's own reads included."
        ),
    ),
    Rule("nr-person-answered-pointer", NR, NR_JS_API, lit("An AMPA request is stricter: its URL never enters the notification")),
    Rule("nr-subsection-points-at-10-7", NR, NR_SUBSECTION, lit(f"follows [AMPA § 10.7](Agent-Messaging-and-Presence-Adapters.md#{ANCHOR_10_7}).")),
    Rule(
        "nr-both-ampa-kinds",
        NR,
        NR_SUBSECTION,
        lit("An `AmpaAttention` or `AmpaAccountFlagged` notification, the two kinds an AMPA `inbound/human_attention` request is published as"),
    ),
    Rule(
        "nr-every-sink-and-read-placeholder",
        NR,
        NR_SUBSECTION,
        lit("so every sink, `webui_inbox`, `chat_session`, `email` and an escalated `sms` included, and every read of the notification carry the placeholder"),
    ),
    Rule("nr-single-use-ttl-identity", NR, NR_SUBSECTION, lit("The link is single-use, is refused 60 seconds after it is minted, and is redeemed")),
    Rule(
        "nr-redeem-by-post",
        NR,
        NR_SUBSECTION,
        lit("is redeemed by a `POST` of its ticket to `/api/v1/handoff-links/redeem` on the same origin, over TLS or on loopback, only with the credential it was minted with"),
    ),
    Rule(
        "nr-interim",
        NR,
        NR_SUBSECTION,
        lit(f"Until the host can attest an adapter's view (AMPA § 10.7, HS10), it keeps none: it drops the URL, and every sink and read carries the notice `{UNAVAILABLE}` in its place."),
    ),
    Rule("nr-interim-not-person-answered", NR, NR_SUBSECTION, lit("Such a request has no view, so it is not person-answered.")),
    Rule(
        "nr-verification-sinks",
        NR,
        NR_VERIFICATION,
        proposed_vp(26, "an `AmpaAttention` or `AmpaAccountFlagged` notification whose adapter reported a view URL reaches every sink, `webui_inbox`, `chat_session` and `email` included"),
    ),
    Rule("nr-verification-logs", NR, NR_VERIFICATION, proposed_vp(27, "no log line")),
    Rule(
        "nr-verification-redemption",
        NR,
        NR_VERIFICATION,
        proposed_vp(28, "a handoff link opens the view once, for the identity it was minted for, redeemed by a `POST` of its ticket over TLS or on loopback"),
    ),
    Rule("nr-verification-plain-http", NR, NR_VERIFICATION, lit("a redemption over plain HTTP from an address that is not loopback")),
    Rule("nr-verification-interim", NR, NR_VERIFICATION, proposed_vp(29, "until an adapter's view can be attested")),
    # ---- The UI-automation adapter guide and Computer Use -----------------
    Rule(
        "uia-sdk-never-logs-it",
        UIA,
        UIA_SURFACE,
        lit("The SDK sends it only in `visual_handoff_url`, never logs or persists it, and never puts it into a title, a body or `extras`"),
    ),
    Rule("uia-bootstrap-no-url-to-sinks", UIA, UIA_BOOTSTRAP, lit("in steps 3 and 4 the URL does not travel through Notification Routing.")),
    Rule(
        "uia-bootstrap-interim",
        UIA,
        UIA_BOOTSTRAP,
        lit("Until the host can attest the adapter's view (AMPA § 10.7, HS10), it keeps none, so steps 3 and 4 cannot hand the view over"),
    ),
    Rule(
        "uia-bootstrap-headed-path",
        UIA,
        UIA_BOOTSTRAP,
        lit("in a `--headed` instance of that profile"),
    ),
    Rule(
        "uia-bootstrap-skips-steps",
        UIA,
        UIA_BOOTSTRAP,
        lit("The adapter checks step 5's \"logged in\" indicators before step 3, finds them, and skips steps 3 and 4."),
    ),
    Rule("uia-sink-answers-refused", UIA, UIA_LOGIN_EXPIRED, lit("a request with a view is answered only in the signed-in inbox or in the view.")),
    Rule(
        "uia-login-expired-interim",
        UIA,
        UIA_LOGIN_EXPIRED,
        lit("the operator disables the install, signs its profile in as for the bootstrap (§2), and enables the install again."),
    ),
    Rule("uia-handoff-test-checks-criteria", UIA, UIA_HANDOFF_TEST, lit("it mints a handoff link with that person's test credential and redeems it once.")),
    Rule("uia-handoff-test-interim", UIA, UIA_HANDOFF_TEST, lit("the harness checks HS-AC11 instead")),
    Rule("uia-checklist-item", UIA, UIA_CHECKLIST, lit("_Proposed (AMPA § 10.7):_ never logs or persists its view URL")),
    Rule(
        "cu-no-sink-gets-the-desktop-url",
        CU,
        CU_HANDOFF,
        lit("for a request an AMPA UI-automation adapter raises, no sink gets the RustDesk or VNC URL. The Slack message gets no button to the session;"),
    ),
    Rule(
        "cu-interim",
        CU,
        CU_HANDOFF,
        lit("Until the host can attest the adapter's view (HS10 of that section), it keeps none, and every message says instead that take-over is unavailable."),
    ),
)


def heading_level(line: str) -> int:
    match = re.match(r"^(#{1,6})\s", line)
    return len(match.group(1)) if match else 0


def headings(text: str) -> list[str]:
    """The heading lines of a Markdown text, skipping fenced code blocks."""
    out = []
    fenced = False
    for line in text.splitlines():
        if line.lstrip().startswith("```"):
            fenced = not fenced
        elif not fenced and heading_level(line):
            out.append(line)
    return out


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


def anchors(text: str) -> set[str]:
    """Every heading anchor of a Markdown text, with GitHub's -1, -2 for repeats."""
    seen: dict[str, int] = {}
    out = set()
    for line in headings(text):
        slug = github_slug(line)
        count = seen.get(slug, 0)
        out.add(slug if count == 0 else f"{slug}-{count}")
        seen[slug] = count + 1
    return out


def sink_kinds(source: str) -> list[str]:
    """The variant names of ``pub enum SinkKind`` in the router's model."""
    match = re.search(r"pub enum SinkKind \{\n(.*?)\n\}", source, re.S)
    if match is None:
        return []
    return re.findall(r"(?m)^    ([A-Z][A-Za-z0-9]*)\b", match.group(1))


def found(pattern: str, text: str) -> bool:
    return re.search(pattern, collapse(text)) is not None


def calibrate(docs: dict[str, str]) -> list[str]:
    """The control: the matchers must say yes and no correctly on these files."""
    problems = []
    for path, sentence in KNOWN_PRESENT.items():
        if not found(lit(sentence), docs[path]):
            problems.append(f"calibration: the known-present sentence of {path} did not match: {sentence!r}")
        if found(lit(KNOWN_ABSENT), docs[path]):
            problems.append(f"calibration: the known-absent sentinel matched in {path}")
    conformance = section(docs[AMPA], CONFORMANCE)
    if conformance is None or not found(lit("Implements at least the JSON-RPC over stdio binding"), conformance):
        problems.append("calibration: the section reader did not find a known sentence of AMPA section 15")
    elif found(lit("## 16. Reference SDKs"), conformance):
        problems.append("calibration: the section reader ran past the end of AMPA section 15")
    if github_slug("### 23.1 A Docker-compatible API in a static-mode sandbox `[status:proposed]`") != (
        "231-a-docker-compatible-api-in-a-static-mode-sandbox-statusproposed"
    ):
        problems.append("calibration: the slug function disagrees with an anchor the specs already use")
    if "requesthumanattention-js-api-automation-sources" not in anchors(docs[NR]):
        problems.append("calibration: the anchor reader did not find a known anchor of Notification Routing")
    kinds = sink_kinds(docs[SINK_KIND_SOURCE])
    if not {"WebUiInbox", "PresenceAware", "CommunicationChannel"} <= set(kinds) or len(kinds) < 10:
        problems.append(f"calibration: the SinkKind reader did not find known variants in {SINK_KIND_SOURCE}: {kinds}")
    elif {"Renamed", "Meta", "A"} & set(kinds):
        problems.append(f"calibration: the SinkKind reader took doc-comment words for variants: {kinds}")
    return problems


def link_problems(docs: dict[str, str], root: Path) -> list[str]:
    """Every link of the amended sections must reach a file, and a heading."""
    problems = []
    by_file = {(root / path).resolve(): path for path in SPECS}
    for path, heading in LINKED_SECTIONS:
        text = section(docs[path], heading)
        if text is None:
            continue  # the rules report the missing section
        for target in re.findall(r"\]\(([^)\s]+)\)", text):
            if re.match(r"[a-z][a-z0-9+.-]*:", target):
                continue  # https:, mailto:: not this check's business
            file_part, _, fragment = target.partition("#")
            dest = ((root / path).parent / file_part).resolve() if file_part else (root / path).resolve()
            if not dest.is_file():
                problems.append(f"link: {path} § {heading!r} links {target}, and no such file exists")
                continue
            if fragment and dest.suffix == ".md":
                target_text = docs[by_file[dest]] if dest in by_file else dest.read_text(encoding="utf-8")
                if fragment not in anchors(target_text):
                    problems.append(f"link: {path} § {heading!r} links {target}, and no heading has that anchor")
    return problems


def check(docs: dict[str, str], root: Path) -> list[str]:
    """Every rule that the files in ``docs`` break, as one message each."""
    failures = []
    for rule in RULES:
        text = docs[rule.path] if rule.section is None else section(docs[rule.path], rule.section)
        if text is None:
            failures.append(f"{rule.name}: {rule.path} has no section {rule.section!r}")
        elif found(rule.pattern, text) != rule.present:
            where = rule.path if rule.section is None else f"{rule.path} § {rule.section}"
            verb = "must state" if rule.present else "must not state"
            failures.append(f"{rule.name}: {where} {verb} /{rule.pattern}/")
    # HS7 names every sink kind the router has, by its variant name.
    hs7 = re.search(r"\*\*HS7 — (.*?)- \*\*HS8 — ", collapse(section(docs[AMPA], SECTION_10_7) or ""))
    for kind in sink_kinds(docs[SINK_KIND_SOURCE]):
        if hs7 is None or not re.search(rf"`{kind}[`(]", hs7.group(1)):
            failures.append(f"sink-kinds: HS7 does not name `{kind}`, a variant of SinkKind in {SINK_KIND_SOURCE}")
    # Every pointer to section 10.7 must resolve to its heading.
    if SECTION_10_7 in docs[AMPA].splitlines() and github_slug(SECTION_10_7) != ANCHOR_10_7:
        failures.append(f"anchor: section 10.7's anchor is {github_slug(SECTION_10_7)!r}, not {ANCHOR_10_7!r}")
    for path in SPECS:
        for fragment in re.findall(r"Agent-Messaging-and-Presence-Adapters\.md#(107-[a-z0-9-]*)", docs[path]):
            if fragment != ANCHOR_10_7:
                failures.append(f"anchor: {path} links #{fragment}, which is not section 10.7's anchor")
    failures.extend(link_problems(docs, root))
    return failures


def run(docs: dict[str, str], root: Path) -> list[str]:
    """Calibration first; a check whose matchers fail calibration proves nothing."""
    return calibrate(docs) or check(docs, root)


def flexible(old: str) -> re.Pattern[str]:
    """``old`` as a pattern in which every run of whitespace matches any run."""
    return re.compile(r"\s+".join(re.escape(word) for word in old.split()))


def replace_once(old: str, new: str) -> Callable[[str], str]:
    pattern = flexible(old)

    def apply(text: str) -> str:
        count = len(pattern.findall(text))
        if count != 1:
            raise ValueError(f"the mutation's text occurs {count} times, not once: {old[:60]!r}")
        return pattern.sub(lambda _match: new, text, count=1)

    return apply


def replace_first(old: str, new: str) -> Callable[[str], str]:
    pattern = flexible(old)

    def apply(text: str) -> str:
        if pattern.search(text) is None:
            raise ValueError(f"the mutation's text does not occur: {old[:60]!r}")
        return pattern.sub(lambda _match: new, text, count=1)

    return apply


def drop_line(pattern: str) -> Callable[[str], str]:
    def apply(text: str) -> str:
        mutated, count = re.subn(pattern, "", text, count=1)
        if count != 1:
            raise ValueError(f"the mutation's line does not occur: {pattern!r}")
        return mutated

    return apply


def drop_section_10_7(text: str) -> str:
    body = section(text, SECTION_10_7)
    if body is None:
        raise ValueError("section 10.7 is absent, so the reverting mutation cannot apply")
    return text.replace(body + "\n", "", 1)


# name -> (file, mutation). Each is an edit the check exists to reject; the
# first takes the amendment's core out again.
MUTATIONS: dict[str, tuple[str, Callable[[str], str]]] = {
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
    "threat-row-dropped": (AMPA, drop_line(r"(?m)^\| A reader of any notification sink takes over.*\n")),
    "log-criterion-dropped": (AMPA, drop_line(r"(?m)^2\. \*\*HS-AC2 — .*\n")),
    # Review finding 1: the leak in the code, and its record.
    "bridge-leak-unstated": (AMPA, replace_once("Until it is implemented, the notification bridge publishes that URL as the adapter sent it:", "")),
    "issue-record-moved": (AMPA, replace_once("every-sink-security.org) tracks that leak", "every-sink.org) tracks that leak")),
    # Review finding 2: the account-flagged kind.
    "account-flagged-out-of-nr": (
        NR,
        replace_once(
            "An `AmpaAttention` or `AmpaAccountFlagged` notification, the two kinds an AMPA `inbound/human_attention` request is published as,",
            "An `AmpaAttention` notification,",
        ),
    ),
    "account-flagged-out-of-10-7": (AMPA, replace_once("this section treats the two alike.", "this section covers `AmpaAttention`.")),
    # Review finding 3: the chat-session and email sinks, and a later kind.
    "chat-session-and-email-unlisted": (AMPA, replace_once("`WebUiInbox`, `ChatSession`, `Email`, `AgentSession`", "`WebUiInbox`, `AgentSession`")),
    "a-new-sink-kind-unlisted": (SINK_KIND_SOURCE, replace_once("Custom(String),\n}", "Custom(String),\n    Pager,\n}")),
    # Review finding 4: the interim.
    "interim-dropped": (AMPA, drop_line(r"(?m)^- \*\*HS10 — .*\n")),
    "interim-legacy-flag": (
        AMPA,
        replace_once("No setting publishes the view URL instead.", "Setting `ampa.publish_unattested_views` publishes the view URL instead."),
    ),
    "interim-silent-in-nr": (NR, replace_once("cannot yet verify this adapter's live view>` in its place.", "cannot verify this adapter's live view>` in its place.")),
    "interim-out-of-uia": (UIA, replace_once("it keeps none, so steps 3 and 4 cannot hand the view over:", "steps 3 and 4 hand the view over:")),
    # Review finding 5: the redemption.
    "redeem-by-get": (
        AMPA,
        replace_once(
            "`POST /api/v1/handoff-links/redeem` on the origin that minted it, with the ticket in the request body.",
            "`GET /api/v1/handoff-links/{ticket}` on the origin that minted it.",
        ),
    ),
    "redemption-on-any-channel": (
        AMPA,
        replace_once("a redemption over a channel that is neither TLS nor loopback, or with an `Origin` other than the host's (`403`, `handoff_link_refused`); ", ""),
    ),
    "nr-redeem-by-get": (NR, replace_once("a `POST` of its ticket to `/api/v1/handoff-links/redeem`", "`GET /api/v1/handoff-links/{ticket}`")),
    # Review finding 7.
    "comparison-not-constant-time": (
        AMPA,
        replace_once("The host compares the two digests in constant time, as `constant_time_eq` in the `person_answer` module of `ah-notification-routing` compares an answer proof.", ""),
    ),
    "mint-refusal-order-unstated": (AMPA, replace_once("a request that has ended answers `409`, although HS9 has deleted its view by then; ", "")),
    "sinks-embed-the-url-again": (
        NR,
        replace_once(
            "/// The host's screencast/VNC URL for visual handoff. A bearer secret:",
            "/// The host's screencast/VNC URL for visual handoff.\n  /// Sinks that support interactive viewports embed the URL.\n  ///",
        ),
    ),
    "nr-pointer-dropped": (NR, replace_once("### Handoff URLs of AMPA requests `[status:proposed]`", "")),
    "anchor-drifted": (UIA, replace_first(f"#{ANCHOR_10_7})", "#107-handoff-urls)")),
    "bootstrap-anchor-drifted": (AMPA, replace_once("#2-first-time-login-human-bootstrap)", "#2-first-time-login)")),
}


def load(root: Path) -> dict[str, str]:
    docs = {}
    for path in FILES:
        file = root / path
        if not file.is_file():
            raise ContractError(f"{file} is absent; the check cannot run without it (absent is an error, never a pass)")
        docs[path] = file.read_text(encoding="utf-8")
    return docs


def prove_by_mutation(docs: dict[str, str], root: Path) -> list[str]:
    """Each mutation must fail the check; the unmutated copy must pass first."""
    baseline = run(docs, root)
    if baseline:
        return ["the unmutated files fail, so no mutation result is attributable:"] + baseline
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
        elif not run(mutated, root):
            problems.append(f"mutation {name}: the check still passes, so it does not guard this rule")
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="the checkout to check (default: this one)")
    parser.add_argument("--mutations", action="store_true", help="prove the check: every mutation must fail it")
    args = parser.parse_args()
    root = args.root.resolve()

    log = tempfile.NamedTemporaryFile(
        "w", prefix="ampa-handoff-doc-contract-", suffix=".log", delete=False, encoding="utf-8"
    )
    with log:
        log.write(f"root: {root}\nmode: {'mutations' if args.mutations else 'contract'}\n")
        try:
            docs = load(root)
            problems = prove_by_mutation(docs, root) if args.mutations else run(docs, root)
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
