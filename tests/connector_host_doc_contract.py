#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract for the public connector-host registration rule.

TPWI M28, closing M15 residual 3. The ASCII-only connector-host repertoire is a
v0 launch **decision** rather than an implementation gap, and the cost it imposes
lands on whoever registers a connector: a site whose backend lives at an
internationalized hostname has to give the endpoint an ASCII name. So the rule is
documented where a registrant reads it — this repository's public
``docs/Third-Party-Connector-Registration.md`` — and the platform's refusal
message names that anchor.

Why this check lives on THIS side of the submodule boundary
-----------------------------------------------------------
The rule's text and its anchor are constants in the platform crate, and the
public guide is a file in this repository. No single repository is guaranteed to
hold both trees, which is the structural blind spot
``just check-cross-tree-generated-artifacts`` exists for:

* a Rust test in ``platform`` reading this repository's ``docs/`` breaks a
  standalone ``platform`` checkout;
* a check here that *skips* when ``platform/`` is absent is a false green.

So the split is: the platform test
``t_connector_host_repertoire_is_documented_or_allow_listed`` asserts the refusal
message, the rule constant and ``platform``'s own registration-surface spec; this
script asserts the **public guide** against the platform constants, and
**errors** rather than skipping when ``platform/`` is absent.

Nothing here transcribes the rule. The sentence is read out of the platform
source, which is the same string the refusal message interpolates, so a change to
the wording that reaches only the code fails here and a change that reaches only
the guide fails too.

The second rule, and why it is in this script
---------------------------------------------
TPWI M28, closing M27 residual 2, records a decision of the opposite shape: two
tool names in one manifest that differ only by an accent are **both**
registrable, so there is no refusal message for the rule to live in and the only
place a registrant can learn it is the guide. The rule's words and its anchor are
constants in ``platform/.../connector/registration_surface.rs``; the behaviour
behind them is asserted in Rust by
``t_tool_name_typo_squatting_is_decided_either_way``; and the **public guide** is
asserted here, by the same split and for the same reason as the host rule.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
NAME_RS = ROOT / "platform/crates/ah-platform-api/src/third_party/connector/name.rs"
SURFACE_RS = ROOT / "platform/crates/ah-platform-api/src/third_party/connector/registration_surface.rs"
PLATFORM_SPEC = ROOT / "platform/specs/Third-Party-Web-Integration.md"


class ContractError(RuntimeError):
    """The public connector-host rule stopped satisfying its contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def rust_str_const(source: str, name: str) -> str | None:
    """The value of a ``pub const NAME: &str = "...";`` item, or ``None``.

    A scanner, so it is wrong by default: the pattern tolerates the line break
    rustfmt inserts after ``=`` for a long literal, and refuses to match a
    *doc-comment mention* of the name — which is why the ``pub const`` prefix is
    in the pattern rather than just the name. ``main`` calibrates it against a
    known-present positive and a known-absent negative before any value below is
    believed.
    """
    pattern = re.compile(
        r"pub\s+const\s+" + re.escape(name) + r"\s*:\s*&str\s*=\s*\n?\s*\"([^\"]*)\"\s*;"
    )
    match = pattern.search(source)
    return None if match is None else match.group(1)


def github_slug(heading: str) -> str:
    """GitHub's heading slug: lowercase, spaces to hyphens, punctuation dropped."""
    lowered = heading.strip().lower()
    kept = "".join(c for c in lowered if c.isalnum() or c in {" ", "-", "_"})
    return kept.replace(" ", "-")


def headings_of(markdown: str) -> list[str]:
    return [
        line.lstrip("#").strip()
        for line in markdown.splitlines()
        if re.match(r"^#{1,6}\s+\S", line)
    ]


def normalized(text: str) -> str:
    """Whitespace-collapsed text, because markdown reflows and a rule may wrap."""
    return " ".join(text.split())


def check_tool_name_accent_rule() -> None:
    """The M27-residual-2 decision, in the public guide, against the crate's constants.

    Same split and same reason as the host rule above: the constants live in the
    platform crate, the guide lives here, and no repository holds both for sure.
    An absent ``platform/`` is an ERROR, never a pass.
    """
    require(
        SURFACE_RS.is_file(),
        f"{SURFACE_RS} is absent, so the public guide cannot be compared against the decision "
        "it documents. Skipping would be a false green.\n"
        "       run: git submodule update --init platform",
    )
    source = SURFACE_RS.read_text(encoding="utf-8")

    # Calibrate the scanner on THIS file before believing any value out of it.
    require(
        rust_str_const(source, "TOOL_NAME_ACCENT_RULE") is not None,
        "the scanner's known-present positive failed on the registration-surface module",
    )
    require(
        rust_str_const(source, "NO_SUCH_RULE_CONSTANT") is None,
        "the scanner's known-absent negative failed: it matched a constant that is not there",
    )

    rule = rust_str_const(source, "TOOL_NAME_ACCENT_RULE")
    anchor = rust_str_const(source, "TOOL_NAME_ACCENT_RULE_DOC")
    require(
        rule is not None and anchor is not None,
        "the platform crate must declare TOOL_NAME_ACCENT_RULE and TOOL_NAME_ACCENT_RULE_DOC",
    )
    assert rule is not None and anchor is not None  # narrowed by `require`

    # The decision must be RECORDED, and the recorded value must be the one the
    # documentation arm describes. `Shipped` here would mean the guide is lying.
    require(
        re.search(
            r"pub\s+const\s+TOOL_NAME_SIMILARITY\s*:\s*ToolNameSimilarityDecision\s*=\s*\n?\s*"
            r"ToolNameSimilarityDecision::DocumentedAsNotShipped",
            source,
        )
        is not None,
        "TOOL_NAME_SIMILARITY must record `DocumentedAsNotShipped` for this guide section to be "
        "true; if an advisory check shipped, the guide has to be rewritten rather than left",
    )

    require("#" in anchor, f"the anchor must be `path#fragment`, got {anchor!r}")
    doc_relative, fragment = anchor.split("#", 1)
    doc_path = ROOT / doc_relative
    require(
        doc_path.is_file(),
        f"the decision names {doc_relative}, which does not exist in this repository",
    )
    guide = doc_path.read_text(encoding="utf-8")
    require(
        normalized(rule) in normalized(guide),
        f"{doc_relative} must contain the rule exactly as the crate records it:\n"
        f"       {rule!r}",
    )
    slugs = [github_slug(h) for h in headings_of(guide)]
    require(
        slugs.count(fragment) == 1,
        f"the fragment `{fragment}` must resolve to exactly one heading in {doc_relative}; found "
        f"{slugs.count(fragment)} of {len(slugs)} headings: {slugs}",
    )
    # And the platform spec states the same rule and cites the same anchor, so
    # the private spec and the public guide are one decision.
    spec = PLATFORM_SPEC.read_text(encoding="utf-8")
    require(
        anchor in spec,
        "platform/specs/Third-Party-Web-Integration.md must cite the public guide's anchor for "
        "the tool-name accent rule",
    )
    require(
        normalized(rule) in normalized(spec),
        "platform/specs/Third-Party-Web-Integration.md must state the tool-name accent rule in "
        "the same words",
    )
    print(
        f"validated the tool-name accent decision in {doc_relative} and the platform spec: "
        f"rule {rule!r}, anchor fragment `{fragment}`"
    )


def main() -> None:
    # ---- The tree must be present. Absent is an ERROR, never a pass. -------
    require(
        NAME_RS.is_file(),
        f"{NAME_RS} is absent, so the public guide cannot be compared against the rule it "
        "documents. This check exists to compare them; skipping would be a false green.\n"
        "       run: git submodule update --init platform",
    )
    source = NAME_RS.read_text(encoding="utf-8")

    # ---- Calibrate the source scanner BEFORE believing any value ----------
    #
    # A reader that found nothing would make the comparisons below unreachable
    # and this script would error loudly; a reader that found the WRONG thing
    # would make them pass. So: a known-present positive and a known-absent
    # negative, over the same file.
    require(
        rust_str_const(source, "ACE_PREFIX") == "xn--",
        "the scanner's known-present positive failed: ACE_PREFIX must read `xn--`",
    )
    require(
        rust_str_const(source, "THIS_CONSTANT_DOES_NOT_EXIST") is None,
        "the scanner's known-absent negative failed: it matched a constant that is not there",
    )

    rule = rust_str_const(source, "CONNECTOR_HOST_ASCII_RULE")
    anchor = rust_str_const(source, "CONNECTOR_HOST_ASCII_RULE_DOC")
    require(
        rule is not None and anchor is not None,
        "the platform crate must declare CONNECTOR_HOST_ASCII_RULE and "
        "CONNECTOR_HOST_ASCII_RULE_DOC; the public guide is asserted against them rather than "
        "against a sentence transcribed here",
    )
    assert rule is not None and anchor is not None  # narrowed by `require`

    # ---- The anchor must be `path#fragment`, and the path must exist here --
    require("#" in anchor, f"the anchor must be `path#fragment`, got {anchor!r}")
    doc_relative, fragment = anchor.split("#", 1)
    require(
        doc_relative.endswith(".md") and not doc_relative.startswith("/"),
        f"the anchor's path must be a repository-relative markdown file, got {doc_relative!r}",
    )
    doc_path = ROOT / doc_relative
    require(
        doc_path.is_file(),
        f"the refusal message names {doc_relative}, which does not exist in this repository. A "
        "refusal that names a documentation anchor nobody can open is worse than one that names "
        "nothing.",
    )
    guide = doc_path.read_text(encoding="utf-8")

    # ---- The guide states the rule, in the refusal's own words ------------
    require(
        normalized(rule) in normalized(guide),
        f"{doc_relative} must contain the rule exactly as the refusal states it:\n"
        f"       {rule!r}\n"
        "       The message and the guide are one decision; if they can be worded differently "
        "they will drift.",
    )

    # ---- The fragment resolves to exactly one heading ---------------------
    slugs = [github_slug(h) for h in headings_of(guide)]
    require(len(slugs) > 0, f"{doc_relative} has no headings, so no anchor can resolve into it")
    # Calibration on this scanner too: the document's own first heading must
    # slug to something present, and a fabricated slug must be absent.
    require(
        slugs.count(github_slug(headings_of(guide)[0])) >= 1,
        "the heading scanner's known-present positive failed",
    )
    require(
        "this-fragment-is-deliberately-not-a-heading" not in slugs,
        "the heading scanner's known-absent negative failed",
    )
    require(
        slugs.count(fragment) == 1,
        f"the fragment `{fragment}` must resolve to exactly one heading in {doc_relative}; found "
        f"{slugs.count(fragment)} of {len(slugs)} headings: {slugs}",
    )

    # ---- And the platform spec cites the same anchor ---------------------
    #
    # So the private registration-surface spec and the public guide are the same
    # decision rather than two statements that happen to agree today.
    require(
        PLATFORM_SPEC.is_file(),
        f"{PLATFORM_SPEC} must be present alongside the crate it documents",
    )
    spec = PLATFORM_SPEC.read_text(encoding="utf-8")
    require(
        anchor in spec,
        "platform/specs/Third-Party-Web-Integration.md must cite the public guide's anchor",
    )
    require(
        normalized(rule) in normalized(spec),
        "platform/specs/Third-Party-Web-Integration.md must state the rule in the same words",
    )

    print(
        f"validated the connector-host rule in {doc_relative} and the platform spec: "
        f"rule {rule!r}, anchor fragment `{fragment}` over {len(slugs)} headings"
    )

    check_tool_name_accent_rule()


if __name__ == "__main__":
    try:
        main()
    except ContractError as error:
        print(f"ERROR: {error}", file=sys.stderr)
        sys.exit(1)
