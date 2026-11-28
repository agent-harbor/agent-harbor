#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""ah-cli must not name an ah-server module that exists only on Unix, unless
the use is itself gated on Unix.

Release dry run 45569525143 failed the Windows x64 build after 13 hours with
`could not find exec_handover in ah_server`: ah-server declares
`#[cfg(unix)] pub mod exec_handover;` and ah-cli read one constant of it
unguarded. No Windows standard library is available on the machines that run
the test suite, so the build itself cannot catch this before a release run.
This reads the real sources: every `#[cfg(unix)] pub mod` of ah-server's
lib.rs, then every use of it in ah-cli, which must have `cfg(unix)` on the
statement or within the lines above it (the way main.rs gates the same
module; a macOS or Linux gate counts, both are Unix), or sit in a file that is itself compiled only on Unix.
"""

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SERVER_LIB = ROOT / "crates" / "ah-server" / "src" / "lib.rs"
CLI_SRC = ROOT / "crates" / "ah-cli" / "src"
WINDOW = 8  # lines above a use within which a Unix-only gate must appear
# `cfg(unix)`, or a target_os that only exists on Unix (macOS and Linux gates
# in ah-cli's daemon code name ah-server's Unix modules from macOS-only items).
UNIX_GATE = re.compile(r'cfg\((unix|target_os = "(macos|linux)")\)')


def attributes_above(lines: list[str], j: int) -> str:
    """The attribute lines directly above line j; comments between them are
    skipped, and never counted (prose that says `#[cfg(unix)]` is not a gate)."""
    found = []
    j -= 1
    while j >= 0 and lines[j].lstrip().startswith(("#[", "//")):
        if lines[j].lstrip().startswith("#["):
            found.append(lines[j])
        j -= 1
    return "\n".join(found)


def enclosing_block_gated(lines: list[str], i: int) -> bool:
    """True when a block that contains line i (a function, impl, module or a
    plain `#[cfg(unix)] { ... }` block) is gated on Unix. Walks up from the use,
    counting braces: each unmatched `{` is the opener of an enclosing block,
    whose own line and the attributes above it are checked."""
    depth = 0
    for j in range(i, -1, -1):
        code = lines[j].split("//", 1)[0]
        depth += code.count("}") - code.count("{")
        if depth < 0:
            if UNIX_GATE.search(code) or UNIX_GATE.search(attributes_above(lines, j)):
                return True
            depth = 0
    return False


def unix_only_modules() -> list[str]:
    text = SERVER_LIB.read_text()
    return re.findall(r"#\[cfg\(unix\)\]\s*pub mod (\w+);", text)


def ungated_uses(module: str) -> list[str]:
    problems = []
    needle = re.compile(rf"\bah_server::{module}\b")
    for path in sorted(CLI_SRC.rglob("*.rs")):
        lines = path.read_text().splitlines()
        if any(l.strip() == "#![cfg(unix)]" for l in lines[:20]):
            continue
        for i, line in enumerate(lines):
            if not needle.search(line) or line.lstrip().startswith("//"):
                continue
            # Code and attribute lines only: a comment that mentions cfg(unix)
            # is not a gate.
            above = "\n".join(
                l.split("//", 1)[0] for l in lines[max(0, i - WINDOW) : i + 1]
            )
            if not UNIX_GATE.search(above) and not enclosing_block_gated(lines, i):
                problems.append(f"{path.relative_to(ROOT)}:{i + 1}: {line.strip()}")
    return problems


class AhCliUnixOnlyServerModules(unittest.TestCase):
    def test_the_scan_finds_the_unix_only_modules(self) -> None:
        # Guards the scan itself: if the declaration form changes and nothing
        # is found, the next test would pass for the wrong reason.
        self.assertIn("exec_handover", unix_only_modules())

    def test_ah_cli_gates_every_use_of_them_on_unix(self) -> None:
        problems = [p for m in unix_only_modules() for p in ungated_uses(m)]
        self.assertEqual(problems, [], "unguarded use of a Unix-only ah-server module")


if __name__ == "__main__":
    unittest.main()
