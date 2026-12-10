#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract: RTX's insecure defaults stay gone.

``specs/Remote-Test-Execution.md`` (RTX) once let two defaults stand that do not
hold for agent-written code. The numbers are those of the 2026-12-10 security
review that raised them; each message this check prints carries its number.

* **#132.** Remote tests went to the Reprobuild backend first, in whatever
  lease Reprobuild gives by default. Reprobuild's default ``trusted`` profile
  does not isolate the code an action runs on macOS and Windows, and on Windows
  that code can read the worker's host key. Yet RTX promises a credential-free
  sandbox. The amendment requires a backend profile per platform that a probe
  shows to isolate, never uses the ``trusted`` profile, and refuses macOS and
  Windows until a profile there passes the probe.
* **#133.** ``reuse: "certified"`` was the default with nothing said about the
  key store a certificate is verified against. ``repro certify --verify`` reads
  the workspace's own store by default, which the agent's session can write, so
  a session could manufacture "passed, reused". The amendment has Agent Harbor
  decide reuse before dispatch, against one named, pinned store outside every
  session's write reach, on certificates that bind the test, the platform and
  the tree and state an isolating profile; with no such store nothing is reused.

The FES-M7 to FES-M10 milestones
(``milestones/2026-11-03-Front-End-Surfaces.milestones.org``) hold the
acceptance criteria that depend on the amendment, so they are checked too, each
within its own extent.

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
FES_M7 = "** FES-M7:"
FES_M8 = "** FES-M8:"
FES_M9 = "** FES-M9:"
PROBE_TEST = "test_test_run_job_reaches_no_key_or_credential"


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
        "a request's `backend` is refused where its profile does not isolate",
        SELECTION,
        "a request whose `backend` cannot serve a platform with an isolating profile "
        "is refused for that platform with `409`",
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
        "isolation is shown by a probe, not assumed",
        "### Backend profile",
        "That is shown, not assumed: a probe run under the profile on that platform "
        "tries to reach each of them, and reaches none. A profile with no passing "
        "probe on a platform does not isolate there.",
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
        "no fallback to a profile that does not isolate, by order or by request",
        "### Backend profile",
        "Agent Harbor never falls back to a profile that does not isolate, neither by "
        "the configured order nor at a request's `backend`.",
    ),
    Required(
        "#132",
        "the refusal names the missing isolating profile",
        "### Backend profile",
        "is refused with `409`, naming the platform and the missing isolating profile",
    ),
    Required(
        "#132",
        "macOS and Windows runs wait for a profile that passes the probe there",
        "### Backend profile",
        "so those runs are refused until one passes",
    ),
    Required(
        "#132",
        "the Reprobuild backend never uses the `trusted` profile",
        "#### Lease profile",
        "uses no worker enrolled under the `trusted` profile, whatever Reprobuild's "
        "default is",
    ),
    Required(
        "#132",
        "the Reprobuild backend offers a platform only where an isolating worker "
        "serves it",
        "#### Lease profile",
        "includes a platform in its capabilities only while a worker enrolled under "
        "such a profile serves it",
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
        "Agent Harbor looks the certificates up itself",
        "## Backend Contract",
        "async fn certificates(&self, src: &ResolvedSource, platform: &Platform, "
        "tests: &[TestId])",
    ),
    Required(
        "#133",
        "a backend's `run` never reuses by itself",
        "## Backend Contract",
        "It runs every test it is given: a backend never reuses by itself",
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
        "no store is discovered, defaulted to, or read from the agent's reach",
        "### Verification store",
        "It never discovers a store, never uses Reprobuild's default store, and never "
        "reads a store from the tested tree, a session's workspace or home, or an "
        "executor.",
    ),
    Required(
        "#133",
        "the store is outside every session's write reach",
        "### Verification store",
        "No sandbox profile grants a session write access to the store",
    ),
    Required(
        "#133",
        "only signers that no session and no test code can reach are registered",
        "### Verification store",
        "The store registers only the keys of signers that no agent session and no "
        "code under test can reach",
    ),
    Required(
        "#133",
        "requester, session and non-isolating worker keys are never registered",
        "### Verification store",
        "A requester's key, a key held in a session's workspace, sandbox, home or "
        "executor, and the key of a worker whose lease does not isolate "
        "([Lease profile](#lease-profile)) are never registered.",
    ),
    Required(
        "#133",
        "a reused certificate states an isolating profile",
        "### Verification store",
        "A certificate is reused only when it states that its test ran under a profile "
        "that isolates on its platform",
    ),
    Required(
        "#133",
        "Agent Harbor decides reuse before dispatch",
        "### Verification store",
        "Agent Harbor decides reuse before it starts a platform run.",
    ),
    Required(
        "#133",
        "a reused certificate binds the test, the platform and the tree",
        "### Verification store",
        "reuses a test only when its certificate verifies against the store and binds "
        "that test, that platform and the tree of the resolved source",
    ),
    Required(
        "#133",
        "no `reused` answer is taken from within the session's reach",
        "### Verification store",
        "Agent Harbor takes no `reused` answer from a submitter, a worker, or a "
        "`repro` that ran in a session's workspace or on its executor.",
    ),
    Required(
        "#133",
        "no store, no reuse",
        "### Verification store",
        '**No store, no reuse.** When no store is configured, the file is missing or '
        'unreadable, or its digest does not match the pin, `reuse: "certified"` '
        "reuses nothing",
    ),
    Required(
        "#132",
        "RTX-T1 observes a run that names a non-isolating backend refused",
        "## Threats",
        'that names `"backend": "reprobuild"` is refused with `409` naming the '
        "missing isolating profile",
    ),
)

MILESTONE_REQUIRED: tuple[Required, ...] = (
    Required(
        "#132",
        "FES-M7 verifies the profile probe on Linux",
        FES_M7,
        f"test_name: {PROBE_TEST}",
    ),
    Required(
        "#132",
        "FES-M8 offers macOS only once the probe passes there",
        FES_M8,
        f"=os.macos= is offered only once the profile probe of ={PROBE_TEST}= passes "
        "there",
    ),
    Required(
        "#132",
        "FES-M9 offers Windows only once the probe passes there",
        FES_M9,
        f"=os.windows= is offered only once the profile probe of ={PROBE_TEST}= passes "
        "there",
    ),
    Required(
        "#132",
        "FES-M10 leases of an isolating profile only",
        MILESTONE_HEADING,
        "RTX § Lease profile",
    ),
    Required(
        "#132",
        "FES-M10 uses no worker of the `trusted` profile",
        MILESTONE_HEADING,
        "no worker enrolled under the =trusted= profile is used",
    ),
    Required(
        "#132",
        "FES-M10 offers no platform that no isolating worker serves",
        MILESTONE_HEADING,
        "the backend's capabilities omit every platform no isolating worker serves",
    ),
    Required(
        "#133",
        "FES-M10 reuse only through the pinned verification store",
        MILESTONE_HEADING,
        "RTX § Verification store",
    ),
    Required(
        "#133",
        "FES-M10 decides reuse before dispatch, on the binding and the profile",
        MILESTONE_HEADING,
        "before dispatch, has verified it against the pinned verification store and "
        "checked that it binds the test, the platform and the tree and states an "
        "isolating profile",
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
    "RTX-T5": "#verification-store",
    # Still open: the row cites the decision that will settle it.
    "RTX-T6": "#open-decisions",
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
    for anchor in (
        "#backend-profile",
        "#lease-profile",
        "#verification-store",
        "#threats",
        "#backend-contract",
        "#open-decisions",
    ):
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
