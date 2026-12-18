#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Docs check: the hard-credential spec agrees with the shipped CLI and vault.

``specs/Hard-Credential-Enrollment-and-Transfer.md`` once listed the shipped
multi-profile browser import (Credential-Automation M20) and the shipped
email-forwarding setup (M23) as planned, said the import seals a
``browser-session`` vault object that its own §2.3 says does not exist, and
described the batch token mint as ``claude setup-token`` driven through
``ah browser`` (the issue recorded on 2026-12-10, "The hard-credential spec
lists shipped browser import as planned and names a browser-session vault
object it also says does not exist"). This check keeps those statements from
coming back:

1. **Status follows the code.** For each tracked component, its CLI surfaces
   are looked up in the ``ah-cli`` clap sources. When any of them exists, the
   component's § Implementation Status row and its § Planned Changes bullet
   must not be ``☐`` (planned); when none exists, both must be.
2. **No ``browser-session`` vault object.** A browser session is sealed as the
   managed Agent Browser Profile's ``acct/<profile>/browser-profile`` object
   (``ah-browser-profile-session/v1``; ``vault_bridge::browser_profile_object_id``).
   Every ``browser-session`` in the spec must sit in a clause that says there
   is no such object; the credential kind is written ``BrowserSession``.
3. **The batch mint is the CDP consent driver.** No sentence describes it as
   ``claude setup-token`` through ``ah browser``: no sentence names both.

``--self-test`` runs the same scanners over built-in samples first, each of
which must be flagged (or, for the clean one, pass), because "found no
violation" and "read nothing" are the same output.

Usage: ``python3 scripts/check-hard-credential-spec.py [--self-test]
[--spec PATH] [--root DIR]``.

Exit codes: 0 clean; 1 violations; 2 the check could not read what it needs
(a status row, a planned-changes bullet, a source file or the declaration a
surface is looked up in is missing). Exit 2 is an error about this script or a
restructured spec or source, never a pass.
"""

from __future__ import annotations

import argparse
import re
import sys
from collections.abc import Callable, Sequence
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SPEC = Path("specs/Hard-Credential-Enrollment-and-Transfer.md")

# The § Implementation Status / § Planned Changes marker for "not started".
PLANNED = "☐"

COMMANDS = Path("crates/ah-cli/src/credentials/commands.rs")
FORWARDING = Path("crates/ah-cli/src/credentials/email_forwarding.rs")


class Unreadable(Exception):
    """The check could not find something it must read (exit 2)."""


@dataclass(frozen=True)
class Surface:
    """One CLI surface and the clap declaration that proves it exists.

    ``block`` is a regex for the declaration header, ending in ``\\{``; the
    surface exists when ``member`` matches inside that brace-balanced block.
    A missing header is :class:`Unreadable`, not "absent": a renamed type must
    not read as a removed feature.
    """

    cli: str
    source: Path
    block: str
    member: str


@dataclass(frozen=True)
class Component:
    """A spec component whose planned/shipped marker must follow the code."""

    name: str
    row_prefix: str  # start of the first cell of its § Implementation Status row
    bullet: str  # bold label of its § Planned Changes bullet (``**M20**``)
    surfaces: tuple[Surface, ...]


COMPONENTS: tuple[Component, ...] = (
    Component(
        name="M20 multi-profile personal browser import",
        row_prefix="Multi-profile personal browser discovery",
        bullet="M20",
        surfaces=(
            Surface(
                "ah credentials scan --browsers",
                COMMANDS,
                r"^\s*Scan\s*\{",
                r"\bbrowsers\s*:\s*bool\b",
            ),
            Surface(
                "ah credentials import --from-browser",
                COMMANDS,
                r"\bpub\s+struct\s+ImportArgs\s*\{",
                r"\bpub\s+from_browser\s*:",
            ),
            Surface(
                "ah credentials import --mint-tokens",
                COMMANDS,
                r"\bpub\s+struct\s+ImportArgs\s*\{",
                r"\bpub\s+mint_tokens\s*:\s*bool\b",
            ),
        ),
    ),
    Component(
        name="M23 automated email-forwarding setup",
        row_prefix="Automated email magic-link forwarding setup",
        bullet="M23",
        surfaces=(
            Surface(
                "ah credentials email-forwarding setup --mode playbook",
                FORWARDING,
                r"\bpub\s+enum\s+ForwardingSetupMode\s*\{",
                r"^\s*Playbook\s*,",
            ),
            Surface(
                "ah credentials email-forwarding setup --mode agent-interactive",
                FORWARDING,
                r"\bpub\s+enum\s+ForwardingSetupMode\s*\{",
                r"^\s*AgentInteractive\s*,",
            ),
        ),
    ),
)

# A clause that mentions `browser-session` must say that no such object exists.
NEGATION = re.compile(
    r"there is no|no separate|not a separate|is not produced|no such|does not exist",
    re.IGNORECASE,
)
# Clause boundaries in whitespace-normalized text: `;`, parentheses, table cell
# bars, and a period that ends a sentence (not the one in `Foo.md#bar`).
CLAUSE_BOUNDARY = re.compile(r"[;()|]|\.\s")
SENTENCE_BOUNDARY = re.compile(r"(?<=[.!?])\s+|\|")
AH_BROWSER = re.compile(r"\bah browser\b")
SETUP_TOKEN = re.compile(r"\bclaude setup-token\b")


def section(text: str, heading: str) -> str:
    """Return the body of the ``## heading`` section, up to the next ``## ``."""
    match = re.search(rf"^## {re.escape(heading)}[ \t]*$", text, re.MULTILINE)
    if match is None:
        raise Unreadable(f"the spec has no '## {heading}' section")
    rest = text[match.end() :]
    following = re.search(r"^## ", rest, re.MULTILINE)
    return rest[: following.start()] if following else rest


def status_marker(status_section: str, component: Component) -> str:
    """The Status cell of the component's § Implementation Status row."""
    found = []
    for line in status_section.splitlines():
        if not line.startswith("|"):
            continue
        cells = [c.strip() for c in line.replace("\\|", "\0").strip().strip("|").split("|")]
        if len(cells) >= 2 and cells[0].startswith(component.row_prefix):
            found.append(cells[1])
    if len(found) != 1:
        raise Unreadable(
            f"expected one § Implementation Status row starting "
            f"'{component.row_prefix}', found {len(found)}"
        )
    return found[0]


def bullet_marker(planned_section: str, component: Component) -> str:
    """The marker of the component's § Planned Changes bullet (``- ◐ **M20**``)."""
    found = re.findall(
        rf"^-\s+(\S+)\s+\*\*{re.escape(component.bullet)}\b[^*]*\*\*",
        planned_section,
        re.MULTILINE,
    )
    if len(found) != 1:
        raise Unreadable(
            f"expected one § Planned Changes bullet '**{component.bullet}**', "
            f"found {len(found)}"
        )
    return found[0]


def block(source_text: str, header: str, where: str) -> str:
    """The brace-balanced body that follows the first match of ``header``."""
    match = re.search(header, source_text, re.MULTILINE)
    if match is None or not match.group(0).endswith("{"):
        raise Unreadable(f"{where}: no declaration matching {header!r}")
    depth = 0
    start = match.end() - 1
    for index in range(start, len(source_text)):
        char = source_text[index]
        if char == "{":
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                return source_text[start + 1 : index]
    raise Unreadable(f"{where}: the block after {header!r} never closes")


def surface_exists(surface: Surface, read_source: Callable[[Path], str]) -> bool:
    body = block(read_source(surface.source), surface.block, str(surface.source))
    return re.search(surface.member, body, re.MULTILINE) is not None


def line_of(text: str, offset: int) -> int:
    return text.count("\n", 0, offset) + 1


def check_status(
    text: str,
    components: Sequence[Component],
    read_source: Callable[[Path], str],
) -> list[str]:
    status_section = section(text, "Implementation Status")
    planned_section = section(text, "Planned Changes")
    violations = []
    for component in components:
        present = [s.cli for s in component.surfaces if surface_exists(s, read_source)]
        markers = {
            "§ Implementation Status row": status_marker(status_section, component),
            "§ Planned Changes bullet": bullet_marker(planned_section, component),
        }
        for place, marker in markers.items():
            if present and marker == PLANNED:
                violations.append(
                    f"{component.name}: the {place} is {PLANNED} (planned) but the code "
                    f"ships {', '.join(present)}"
                )
            elif not present and marker != PLANNED:
                violations.append(
                    f"{component.name}: the {place} is {marker} but none of its CLI "
                    f"surfaces exists ({', '.join(s.cli for s in component.surfaces)})"
                )
    return violations


def check_browser_session(text: str) -> list[str]:
    """Every `browser-session` must sit in a clause denying such an object."""
    flat = " ".join(text.split())
    lines = [line_of(text, m.start()) for m in re.finditer(r"browser-session", text)]
    violations = []
    for occurrence, match in enumerate(re.finditer(r"browser-session", flat)):
        before = [b.end() for b in CLAUSE_BOUNDARY.finditer(flat, 0, match.start())]
        after = CLAUSE_BOUNDARY.search(flat, match.end())
        clause = flat[before[-1] if before else 0 : after.start() if after else len(flat)]
        if NEGATION.search(clause) is None:
            violations.append(
                f"line {lines[occurrence]}: '{clause.strip()[:160]}' names a "
                "`browser-session` object; the session is sealed as the managed "
                "profile's `acct/<profile>/browser-profile` object (§2.3), and the "
                "credential kind is `BrowserSession`"
            )
    return violations


def check_mint_path(text: str) -> list[str]:
    """No sentence may describe the mint as `claude setup-token` via `ah browser`."""
    flat = " ".join(text.split())
    return [
        f"'{sentence.strip()[:160]}' describes the batch mint as `claude setup-token` "
        "through `ah browser`; it runs the CDP consent driver in each managed profile"
        for sentence in SENTENCE_BOUNDARY.split(flat)
        if AH_BROWSER.search(sentence) and SETUP_TOKEN.search(sentence)
    ]


def check(
    text: str,
    components: Sequence[Component],
    read_source: Callable[[Path], str],
) -> list[str]:
    """All violations in ``text``; raises :class:`Unreadable` (exit 2)."""
    return (
        check_status(text, components, read_source)
        + check_browser_session(text)
        + check_mint_path(text)
    )


def source_reader(root: Path) -> Callable[[Path], str]:
    def read(path: Path) -> str:
        try:
            return (root / path).read_text(encoding="utf-8")
        except OSError as error:
            raise Unreadable(f"cannot read {path}: {error}") from error

    return read


# --- self-test ---------------------------------------------------------------

_SAMPLE_SOURCE = Path("sample.rs")
_SAMPLE_COMPONENT = Component(
    name="sample component",
    row_prefix="Sample import",
    bullet="S1",
    surfaces=(
        Surface(
            "ah sample --flag",
            _SAMPLE_SOURCE,
            r"\bpub\s+struct\s+SampleArgs\s*\{",
            r"\bpub\s+flag\s*:",
        ),
    ),
)
_CLEAN = """\
## Implementation Status

| Component | Status | Notes |
| --- | --- | --- |
| Sample import (`--flag`) | ◐ | Shipped in part |

## Part 2

Sessions travel in the profile object (`ah-browser-profile-session/v1`; there is no separate
`browser-session` object). The mint runs the CDP consent driver.

## Planned Changes

- ◐ **S1**: Done in part.
"""
_SHIPPED = "pub struct SampleArgs {\n    /// doc `{a}`\n    pub flag: bool,\n}\n"
_REMOVED = "pub struct SampleArgs {\n    pub other: bool,\n}\n"


def self_test() -> list[str]:
    """Run the scanners over samples with known answers; return the failures."""
    shipped = {_SAMPLE_SOURCE: _SHIPPED}.__getitem__
    removed = {_SAMPLE_SOURCE: _REMOVED}.__getitem__
    components = (_SAMPLE_COMPONENT,)
    failures = []

    def expect(label: str, text: str, read: Callable[[Path], str], flagged: bool) -> None:
        try:
            found = check(text, components, read)
        except Unreadable as error:
            failures.append(f"{label}: unexpectedly unreadable ({error})")
            return
        if bool(found) != flagged:
            wanted = "a violation" if flagged else "none"
            failures.append(f"{label}: expected {wanted}, got {found}")

    def expect_unreadable(label: str, text: str, read: Callable[[Path], str]) -> None:
        try:
            check(text, components, read)
        except Unreadable:
            return
        failures.append(f"{label}: expected the check to report it cannot read the input")

    expect("clean spec, shipped surface", _CLEAN, shipped, flagged=False)
    planned_row = _CLEAN.replace("| ◐ |", "| ☐ |")
    planned_bullet = _CLEAN.replace("- ◐ **S1**", "- ☐ **S1**")
    expect("planned row for a shipped surface", planned_row, shipped, flagged=True)
    expect("planned bullet for a shipped surface", planned_bullet, shipped, flagged=True)
    expect("shipped markers for a removed surface", _CLEAN, removed, flagged=True)
    expect(
        "planned markers for a removed surface",
        planned_row.replace("- ◐ **S1**", "- ☐ **S1**"),
        removed,
        flagged=False,
    )
    expect(
        "a browser-session vault object",
        _CLEAN + "\nEach bundle is sealed into the\nvault (`browser-session`).\n",
        shipped,
        flagged=True,
    )
    expect(
        "a browser-session store in a table",
        _CLEAN + "\n| Session | `BrowserSession` (`browser-session`) |\n",
        shipped,
        flagged=True,
    )
    expect(
        "the mint through ah browser",
        _CLEAN + "\nLaunches `ah browser` and drives\n`claude setup-token` consent.\n",
        shipped,
        flagged=True,
    )
    expect_unreadable("no status row", _CLEAN.replace("Sample import", "Renamed"), shipped)
    expect_unreadable("no planned bullet", _CLEAN.replace("**S1**", "**S9**"), shipped)
    no_declaration = {_SAMPLE_SOURCE: "pub struct Other {}\n"}.__getitem__
    expect_unreadable("no declaration", _CLEAN, no_declaration)
    return failures


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--self-test", action="store_true", help="calibrate the scanners first")
    parser.add_argument("--spec", type=Path, help=f"spec to check (default: <root>/{SPEC})")
    parser.add_argument("--root", type=Path, default=ROOT, help="repository root for the sources")
    args = parser.parse_args(argv)

    if args.self_test:
        failures = self_test()
        if failures:
            for failure in failures:
                print(f"self-test: {failure}", file=sys.stderr)
            return 2

    spec = args.spec or args.root / SPEC
    try:
        text = spec.read_text(encoding="utf-8")
        violations = check(text, COMPONENTS, source_reader(args.root))
    except (OSError, Unreadable) as error:
        print(f"{spec}: cannot check: {error}", file=sys.stderr)
        return 2
    for violation in violations:
        print(f"{spec}: {violation}", file=sys.stderr)
    return 1 if violations else 0


if __name__ == "__main__":
    sys.exit(main())
