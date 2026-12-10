#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract: RTX's insecure defaults stay gone.

``specs/Remote-Test-Execution.md`` (RTX) once let two defaults stand that do not
hold for agent-written code. The numbers are those of the 2026-12-10 security
review that raised them; each message this check prints carries its number.

* **#132.** Remote tests went to the Reprobuild backend first, in whatever
  lease Reprobuild gives by default. Reprobuild's trusted-fleet profile does not
  isolate the code an action runs on macOS and Windows, and on Windows that code
  can read the worker's host key. Yet RTX promises a credential-free sandbox.
  The amendment requires an isolating backend profile per platform, never uses
  the trusted-fleet profile, and refuses macOS and Windows on Reprobuild until it
  has an isolating lease there.
* **#133.** ``reuse: "certified"`` was the default with nothing said about the
  key store a certificate is verified against. ``repro certify --verify`` reads
  the workspace's own store by default, which the agent's session can write, so
  a session could manufacture "passed, reused". The amendment verifies only
  against one named, pinned store outside every session's write reach, and with
  no such store nothing is reused.

The FES-M10 milestone (``milestones/2026-11-03-Front-End-Surfaces.milestones.org``)
carried the same defaults as acceptance criteria, so it is checked too, within
its own extent.

How the check avoids a false green
----------------------------------
An absence check passes vacuously when it reads the wrong file, when its matcher
cannot see the text it looks for (Markdown reflows a sentence across lines), or
when the paragraph holding the old text was deleted rather than amended. So:

* the files must exist and hold the headings this check reads (absent is an
  error, never a pass);
* the matcher is **calibrated** before any result is believed: each retired
  phrase, reflowed across lines the way an editor wraps Markdown, must be found
  (known-present positive), and must not be found in text that lacks it
  (known-absent negative);
* the amended requirements must be **present**, each within its own section,
  so that deleting a section is a failure rather than a pass.

``tests/rtx_security_doc_contract_mutations.py`` proves the check by reverting
the amendment, hunk by hunk and all at once, on a scratch copy.

Usage: ``rtx_security_doc_contract.py [--root DIR]``. ``--root`` names the tree
whose two documents are checked (the repository by default); the mutation
harness points it at its scratch copies. Exit status 0 when the contract holds,
1 when it does not, with a message naming the finding.
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path


DEFAULT_ROOT = Path(__file__).resolve().parents[1]
SPEC = "specs/Remote-Test-Execution.md"
MILESTONES = "milestones/2026-11-03-Front-End-Surfaces.milestones.org"
MILESTONE_HEADING = "** FES-M10:"


class ContractError(RuntimeError):
    """RTX or its dependent milestone stopped satisfying the contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def normalized(text: str) -> str:
    """Whitespace-collapsed text: Markdown and Org reflow a sentence freely."""
    return " ".join(text.split())


def contains(document: str, phrase: str) -> bool:
    """Whether ``phrase`` occurs in ``document``, whatever the line wrapping."""
    return normalized(phrase) in normalized(document)


@dataclass(frozen=True)
class Retired:
    """Old default text that must not come back."""

    finding: str
    what: str
    phrase: str


@dataclass(frozen=True)
class Required:
    """Amended text that must be present, within the named section."""

    finding: str
    what: str
    section: str
    phrase: str


# The exact text of the defaults the 2026-12-10 amendment retired, as RTX held
# it at e7c671020. Whitespace does not matter (see `contains`); words do.
SPEC_RETIRED: tuple[Retired, ...] = (
    Retired(
        "#132",
        "backend selection that asks nothing of the backend's profile",
        "whose capabilities cover the platform, the runners of the selected tests "
        "and the record mode.",
    ),
    Retired(
        "#132",
        "obligation 1 that covers the user's and the session's credentials but "
        "not the worker's",
        "Runs execute in a sandbox with no credentials of the user or the session: "
        "the code under test was written by an agent",
    ),
    Retired(
        "#132",
        "a Reprobuild lease of whatever profile Reprobuild defaults to",
        "Reprobuild runs the runner on its worker and emits the [Events](#events) schema.",
    ),
    Retired(
        "#133",
        "reuse answered by Reprobuild rather than verified by Agent Harbor",
        "let it answer a test as already passed on a platform without running it",
    ),
    Retired(
        "#133",
        "verification against whichever store the backend's verifier defaults to",
        "the backend verifies it before it reports reuse",
    ),
    Retired(
        "#133",
        "a certified default with no condition on the verification store",
        '"reuse": "certified", // "certified" | "never" (see Reuse)',
    ),
)

# FES-M10's acceptance criteria as they stood: reuse with no store condition,
# and selection by configured order alone.
MILESTONE_RETIRED: tuple[Retired, ...] = (
    Retired(
        "#133",
        "FES-M10 reuse with no verification store",
        "=reuse: certified= answers from Reprobuild test certificates without "
        "running; recorded runs are never reused.",
    ),
    Retired(
        "#133",
        "FES-M10 verification that reuses whatever certificate is attached",
        "a second identical run with reuse certified completes from certificates "
        "without executing.",
    ),
    Retired(
        "#132",
        "FES-M10 selection by configured order alone",
        "With both backends configured, selection follows the configured order.",
    ),
)

SELECTION = "**Selection.**"

SPEC_REQUIRED: tuple[Required, ...] = (
    Required(
        "#132",
        "selection asks for an isolating backend profile",
        SELECTION,
        "whose capabilities cover the platform with an isolating "
        "[backend profile](#backend-profile)",
    ),
    Required(
        "#132",
        "obligation 1 covers the worker's keys and credentials",
        "## Backend Contract",
        "from which the code under test reaches no key or credential of the worker "
        "that runs it",
    ),
    Required(
        "#132",
        "a platform is offered only under an isolating profile",
        "### Backend profile",
        "A backend's capabilities include a platform only where its profile there "
        "isolates",
    ),
    Required(
        "#132",
        "no fallback to a profile that does not isolate",
        "### Backend profile",
        "Agent Harbor never falls back to a profile that does not isolate",
    ),
    Required(
        "#132",
        "the refusal names the missing isolating profile",
        "### Backend profile",
        "is refused with `409`, naming the platform and the missing isolating profile",
    ),
    Required(
        "#132",
        "the Reprobuild backend never uses the trusted-fleet profile",
        "#### Lease profile",
        "uses no worker enrolled under the trusted-fleet profile",
    ),
    Required(
        "#132",
        "no macOS or Windows on Reprobuild until it isolates there",
        "#### Lease profile",
        "offers no macOS or Windows platform until Reprobuild provides an isolating "
        "lease there",
    ),
    Required(
        "#133",
        "the certified default stands, conditioned on the store",
        "## Reuse",
        'With `reuse: "certified"` (the default)',
    ),
    Required(
        "#133",
        "reuse needs Agent Harbor's own verification against the store",
        "## Reuse",
        "only once Agent Harbor has verified the certificate against the "
        "[verification store](#verification-store)",
    ),
    Required(
        "#133",
        "the store is named in the server's configuration",
        "### Verification store",
        "`[test-execution] certificate-store`",
    ),
    Required(
        "#133",
        "the store is pinned by its digest",
        "### Verification store",
        "`certificate-store-sha256`",
    ),
    Required(
        "#133",
        "Reprobuild's workspace default is never used",
        "### Verification store",
        "never uses `repro certify --verify`'s default",
    ),
    Required(
        "#133",
        "the store is outside every session's write reach",
        "### Verification store",
        "No sandbox profile grants a session write access to the store",
    ),
    Required(
        "#133",
        "no store, no reuse",
        "### Verification store",
        '**No store, no reuse.** When no store is configured, the file is missing or '
        'unreadable, or its digest does not match the pin, `reuse: "certified"` '
        "reuses nothing",
    ),
)

MILESTONE_REQUIRED: tuple[Required, ...] = (
    Required(
        "#132",
        "FES-M10 leases of an isolating profile only",
        MILESTONE_HEADING,
        "RTX § Lease profile",
    ),
    Required(
        "#133",
        "FES-M10 reuse only through the pinned verification store",
        MILESTONE_HEADING,
        "RTX § Verification store",
    ),
    Required(
        "#133",
        "FES-M10 verifies that nothing is reused without a pinned store",
        MILESTONE_HEADING,
        "test_name: test_reprobuild_backend_reuses_nothing_without_a_pinned_store",
    ),
    Required(
        "#132",
        "FES-M10 verifies that no platform is offered without an isolating lease",
        MILESTONE_HEADING,
        "test_name: test_reprobuild_backend_offers_no_platform_without_an_isolating_lease",
    ),
)

# Each threat row and the requirement anchor its row must cite.
THREAT_ROWS: dict[str, str] = {
    "RTX-T1": "#backend-profile",
    "RTX-T2": "#verification-store",
    "RTX-T3": "#verification-store",
    "RTX-T4": "#verification-store",
}


# --------------------------------------------------------------------------
# Document structure
# --------------------------------------------------------------------------


def heading_level(line: str) -> int:
    """The ATX heading level of ``line`` (0 when it is not a heading)."""
    match = re.match(r"^(#{1,6})\s+\S", line)
    return 0 if match is None else len(match.group(1))


def heading_levels(lines: list[str]) -> list[int]:
    """Each line's heading level, 0 inside fenced code blocks: a ``# comment``
    in a code sample is not a heading."""
    levels = []
    fence = None
    for line in lines:
        marker = re.match(r"^\s{0,3}(`{3,}|~{3,})", line)
        if fence is None and marker:
            fence = marker.group(1)[0]
            levels.append(0)
        elif fence is not None:
            if marker and marker.group(1)[0] == fence:
                fence = None
            levels.append(0)
        else:
            levels.append(heading_level(line))
    return levels


def section_bounds(lines: list[str], heading: str, file: str = SPEC) -> tuple[int, int]:
    """``[start, end)`` of the section ``heading`` opens (a whole heading line):
    up to the next heading of the same or a higher level. Exactly one such
    heading must exist."""
    levels = heading_levels(lines)
    starts = [i for i, line in enumerate(lines) if levels[i] and line.strip() == heading]
    require(
        len(starts) == 1,
        f"{file} must hold exactly one `{heading}` heading; found {len(starts)}",
    )
    start = starts[0]
    end = len(lines)
    for i in range(start + 1, len(lines)):
        if 0 < levels[i] <= levels[start]:
            end = i
            break
    return start, end


def markdown_section(document: str, heading: str) -> str:
    """The text of the section ``heading`` opens (see `section_bounds`)."""
    lines = document.splitlines()
    start, end = section_bounds(lines, heading)
    return "\n".join(lines[start:end])


def markdown_paragraph(document: str, opening: str) -> str:
    """The paragraph that starts with ``opening`` (up to the next blank line)."""
    lines = document.splitlines()
    starts = [i for i, line in enumerate(lines) if line.startswith(opening)]
    require(
        len(starts) == 1,
        f"{SPEC} must hold exactly one paragraph opening with `{opening}`; "
        f"found {len(starts)}",
    )
    paragraph = []
    for line in lines[starts[0]:]:
        if not line.strip():
            break
        paragraph.append(line)
    return "\n".join(paragraph)


def spec_extent(document: str, section: str) -> str:
    if section.startswith("#"):
        return markdown_section(document, section)
    return markdown_paragraph(document, section)


def org_extent(document: str, heading: str) -> str:
    """A level-2 Org heading's own extent: up to the next level-1 or level-2
    heading, so a phrase found in a neighbouring milestone does not count."""
    lines = document.splitlines()
    starts = [i for i, line in enumerate(lines) if line.startswith(heading)]
    require(
        len(starts) == 1,
        f"{MILESTONES} must hold exactly one `{heading}` heading; found {len(starts)}",
    )
    end = len(lines)
    for i in range(starts[0] + 1, len(lines)):
        if re.match(r"^\*{1,2} ", lines[i]):
            end = i
            break
    return "\n".join(lines[starts[0]:end])


def github_slug(heading: str) -> str:
    """GitHub's heading anchor: lowercase, spaces to hyphens, punctuation dropped."""
    lowered = heading.strip().lower()
    kept = "".join(c for c in lowered if c.isalnum() or c in {" ", "-", "_"})
    return kept.replace(" ", "-")


def anchors_of(document: str) -> set[str]:
    lines = document.splitlines()
    return {
        "#" + github_slug(line.lstrip("#"))
        for line, level in zip(lines, heading_levels(lines))
        if level
    }


# --------------------------------------------------------------------------
# Calibration: the control that keeps an absence check from passing vacuously
# --------------------------------------------------------------------------


def reflowed(phrase: str, every: int = 3) -> str:
    """``phrase`` wrapped onto a new, indented line after every ``every`` words,
    the way an editor reflows a Markdown paragraph or an Org list item."""
    words = phrase.split()
    lines = [" ".join(words[i:i + every]) for i in range(0, len(words), every)]
    return "\n    ".join(lines)


def calibrate() -> int:
    retired = SPEC_RETIRED + MILESTONE_RETIRED
    for item in retired:
        require(
            contains(f"Lead-in text.\n{reflowed(item.phrase)}\nTrailing text.\n", item.phrase),
            f"calibration: the matcher missed the retired phrase for {item.finding} "
            f"({item.what}) when it is reflowed across lines; an absence check built "
            "on it would pass vacuously",
        )
    absent = "This phrase is not in the calibration text."
    require(
        not contains("\n".join(reflowed(item.phrase) for item in retired), absent),
        "calibration: the matcher found a phrase that is not there",
    )
    return len(retired)


# --------------------------------------------------------------------------
# The contract
# --------------------------------------------------------------------------


def read(root: Path, relative: str) -> str:
    path = root / relative
    require(
        path.is_file(),
        f"{relative} is absent under {root}, so the contract cannot be checked; "
        "skipping would be a false green",
    )
    return path.read_text(encoding="utf-8")


def check_retired(document: str, file: str, retired: tuple[Retired, ...]) -> None:
    for item in retired:
        require(
            not contains(document, item.phrase),
            f"{item.finding}: {file} still holds the old default text ({item.what}):\n"
            f"       {item.phrase!r}",
        )


def check_required(
    document: str, file: str, required: tuple[Required, ...], extent
) -> None:
    for item in required:
        try:
            section = extent(document, item.section)
        except ContractError as error:
            # A deleted section is a revert of the requirement it held, so the
            # message names the finding, like the phrase check below.
            raise ContractError(f"{item.finding}: {file} must state that {item.what}, but {error}") from None
        require(
            contains(section, item.phrase),
            f"{item.finding}: {file} must state, within `{item.section}`, that "
            f"{item.what}:\n       {item.phrase!r}",
        )


def check_threat_rows(spec: str) -> None:
    threats = markdown_section(spec, "## Threats")
    rows = {
        line.split("|")[1].strip(): line
        for line in threats.splitlines()
        if line.startswith("|") and line.count("|") >= 3
    }
    for row_id, anchor in THREAT_ROWS.items():
        require(
            row_id in rows,
            f"{SPEC} § Threats must hold the row {row_id}",
        )
        require(
            f"]({anchor})" in rows[row_id],
            f"{SPEC} § Threats row {row_id} must cite its requirement ({anchor})",
        )


def check_anchors(spec: str) -> None:
    """Every in-document link the amendment relies on resolves to a heading."""
    anchors = anchors_of(spec)
    for anchor in ("#backend-profile", "#lease-profile", "#verification-store", "#threats"):
        require(
            anchor in anchors,
            f"{SPEC} links to `{anchor}`, which names no heading",
        )


def check(root: Path) -> str:
    """Check the tree at ``root``; return a one-line summary, or raise."""
    spec = read(root, SPEC)
    milestones = read(root, MILESTONES)
    calibrated = calibrate()

    check_retired(spec, SPEC, SPEC_RETIRED)
    check_retired(org_extent(milestones, MILESTONE_HEADING), MILESTONES, MILESTONE_RETIRED)
    check_required(spec, SPEC, SPEC_REQUIRED, spec_extent)
    check_required(milestones, MILESTONES, MILESTONE_REQUIRED, org_extent)
    check_threat_rows(spec)
    check_anchors(spec)

    retired = len(SPEC_RETIRED) + len(MILESTONE_RETIRED)
    required = len(SPEC_REQUIRED) + len(MILESTONE_REQUIRED)
    return (
        f"RTX security contract holds: {retired} retired defaults absent, {required} "
        f"amended requirements present, {len(THREAT_ROWS)} threat rows cited, "
        f"matcher calibrated on {calibrated} phrases"
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT)
    args = parser.parse_args(argv)
    try:
        print(check(args.root))
    except ContractError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
