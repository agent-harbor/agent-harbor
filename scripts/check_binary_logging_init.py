#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Keep every binary's logging behind `ah_logging`, so its records are scrubbed.

specs/Logging-Guidelines.md § Implementation Requirements: "All binaries MUST
use the standardized logging initialization helpers from `ah_logging`", and
§ Required CLI Parameters: every binary takes `--log-level`, `--log-format`,
`--log-dir` and `--log-file` (`ah_logging::CliLoggingArgs`). The helpers are
also the one place the credential-scrubbing writer is installed: every
subscriber they build hands its records to `ah_logging::RedactingMakeWriter`
(FOBS-AREQ4, specs/Fleet-Observability.md). A binary that installs a
`tracing_subscriber` itself skips both, so a token echoed in an error text
reaches its log unscrubbed, and the binary refuses the standard flags.

This script lists the binary targets of every non-test workspace member —
`[[bin]]` entries and the targets Cargo discovers itself (`src/main.rs`,
`src/bin/*.rs`, `src/bin/*/main.rs`) — and reads each target's source with
the modules it declares (`mod name;`, `#[path]`), outside `#[cfg(test)]`
items, comments and string literals. It fails on a subscriber the binary
installs itself (:data:`INSTALLS`): `tracing_subscriber::fmt::init()`, a
`tracing_subscriber::fmt()` or `registry()` builder, `FmtSubscriber`,
`tracing::subscriber::set_global_default` / `set_default`, or a `log`
backend such as `env_logger`.

Test crates, the members under `tests/`, are not read: their binaries are
fixtures a test spawns. A binary that may keep its own subscriber is listed
in :data:`EXEMPT`, keyed by its source path, with the reason; an entry that no
longer matches a finding is reported too, so the list cannot go stale.

Run `python3 scripts/check_binary_logging_init.py [--root DIR]`; it prints each
violation and exits 1 when there is one.
"""

from __future__ import annotations

import argparse
import glob
import re
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path

#: Direct subscriber installations, as (pattern, what it is). Matched against
#: source with comments and string literals blanked out.
INSTALLS: tuple[tuple[re.Pattern[str], str], ...] = tuple(
    (re.compile(pattern), name)
    for pattern, name in (
        (r"\bfmt\s*::\s*(?:try_)?init\s*\(", "tracing_subscriber::fmt::init()"),
        (r"\btracing_subscriber\s*::\s*fmt\s*\(", "a tracing_subscriber::fmt() builder"),
        # `use tracing_subscriber::fmt;` then `fmt().with_env_filter(..)`.
        (r"(?<![\w:.])fmt\s*\(\s*\)\s*\.", "a tracing_subscriber::fmt() builder"),
        (r"\bfmt\s*::\s*(?:Subscriber\b|layer\s*\()", "a tracing_subscriber::fmt subscriber"),
        (r"\bregistry\s*\(\s*\)", "a tracing_subscriber::registry() builder"),
        (r"\bRegistry\s*::\s*default\s*\(", "a tracing_subscriber::Registry"),
        (r"\bFmtSubscriber\b", "a tracing_subscriber FmtSubscriber"),
        (r"\bset_global_default\s*\(", "tracing::subscriber::set_global_default"),
        (r"\bsubscriber\s*::\s*(?:set|with)_default\s*\(", "tracing::subscriber::set_default"),
        (
            r"\b(?:env_logger|pretty_env_logger|simple_logger|log4rs|fern|flexi_logger)\s*::",
            "a `log` backend",
        ),
    )
)

#: Binaries that may keep a subscriber of their own, by source path relative
#: to the repository root, with the reason. Keep each reason specific: what
#: the binary installs, and why its records are scrubbed or why the change is
#: owed elsewhere.
EXEMPT: dict[str, str] = {
    "crates/llm-api-proxy/src/main.rs": (
        "`init_terminal_log` builds its own console subscriber, because the proxy's "
        "filter caps its credential-bearing targets (`log_filter`), but hands it "
        "`ah_logging::RedactingMakeWriter`, and its file log goes through "
        "`ah_logging::init_to_file_with_filter`: every record is scrubbed. Moving the "
        "console subscriber onto an ah_logging helper belongs to llm-api-proxy's "
        "owners; drop this entry with that change."
    ),
}

#: Where the workspace keeps its test crates; their binaries are fixtures.
TEST_CRATES_DIR = "tests"


@dataclass(frozen=True)
class Binary:
    """One binary target of a workspace member."""

    package: str
    name: str
    source: Path


@dataclass(frozen=True)
class Finding:
    """One direct subscriber installation in a binary's source."""

    binary: Binary
    path: Path
    line: int
    what: str


def workspace_members(root: Path) -> list[Path]:
    """The member directories the root manifest lists, minus `exclude`."""
    manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    workspace = manifest.get("workspace", {})
    excluded = {(root / entry).resolve() for entry in workspace.get("exclude", [])}
    members: set[Path] = set()
    for pattern in workspace.get("members", []):
        for match in glob.glob(str(root / pattern)):
            directory = Path(match).resolve()
            if directory in excluded or not (directory / "Cargo.toml").is_file():
                continue
            members.add(directory)
    return sorted(members)


def is_test_crate(root: Path, member: Path) -> bool:
    """Whether `member` is one of the workspace's test crates."""
    return member.relative_to(root.resolve()).parts[:1] == (TEST_CRATES_DIR,)


def binaries(member: Path) -> list[Binary]:
    """The binary targets of `member`, as Cargo resolves them."""
    manifest = tomllib.loads((member / "Cargo.toml").read_text(encoding="utf-8"))
    package = manifest.get("package", {})
    package_name = package.get("name", member.name)
    found: dict[Path, Binary] = {}
    for entry in manifest.get("bin", []):
        name = entry.get("name", package_name)
        source = _declared_bin_source(member, package_name, name, entry.get("path"))
        if source is not None:
            found[source] = Binary(package_name, name, source)
    if package.get("autobins", True):
        discovered = [(package_name, member / "src" / "main.rs")]
        discovered += [(path.stem, path) for path in sorted((member / "src" / "bin").glob("*.rs"))]
        discovered += [
            (path.parent.name, path) for path in sorted((member / "src" / "bin").glob("*/main.rs"))
        ]
        for name, source in discovered:
            source = source.resolve()
            if source.is_file() and source not in found:
                found[source] = Binary(package_name, name, source)
    return sorted(found.values(), key=lambda binary: (binary.package, binary.name))


def _declared_bin_source(
    member: Path, package_name: str, name: str, path: str | None
) -> Path | None:
    if path is not None:
        source = (member / path).resolve()
        return source if source.is_file() else None
    candidates = [member / "src" / "bin" / f"{name}.rs", member / "src" / "bin" / name / "main.rs"]
    if name == package_name:
        candidates.append(member / "src" / "main.rs")
    return next((candidate.resolve() for candidate in candidates if candidate.is_file()), None)


def blank_comments_and_strings(source: str) -> str:
    """`source` with comments and string/char literal contents replaced by
    spaces, keeping every newline so line numbers stay the same."""
    out = list(source)
    length = len(source)

    def blank(start: int, end: int) -> None:
        for index in range(start, min(end, length)):
            if out[index] != "\n":
                out[index] = " "

    index = 0
    while index < length:
        if source.startswith("//", index):
            end = source.find("\n", index)
            end = length if end < 0 else end
            blank(index, end)
            index = end
            continue
        if source.startswith("/*", index):
            depth, end = 1, index + 2
            while end < length and depth:
                if source.startswith("/*", end):
                    depth, end = depth + 1, end + 2
                elif source.startswith("*/", end):
                    depth, end = depth - 1, end + 2
                else:
                    end += 1
            blank(index, end)
            index = end
            continue
        previous = source[index - 1] if index else ""
        raw = re.match(r'b?r(#*)"', source[index : index + 260])
        if raw and not (previous.isalnum() or previous == "_"):
            opening = raw.group(0)
            closing = '"' + raw.group(1)
            end = source.find(closing, index + len(opening))
            end = length if end < 0 else end
            blank(index + len(opening), end)
            index = end + len(closing)
            continue
        if source[index] == '"':
            end = index + 1
            while end < length and source[end] != '"':
                end += 2 if source[end] == "\\" else 1
            blank(index + 1, end)
            index = end + 1
            continue
        if source[index] == "'":
            char = re.match(r"'(?:\\u\{[0-9a-fA-F]+\}|\\.|[^\\'\n])'", source[index : index + 12])
            if char:
                blank(index + 1, index + len(char.group(0)) - 1)
                index += len(char.group(0))
                continue
        index += 1
    return "".join(out)


_TEST_ONLY = re.compile(r"#\s*\[\s*cfg\s*\(\s*(?:test\s*\)|all\s*\(\s*test\s*,)")
_ATTRIBUTE = re.compile(r"\s*#\s*!?\s*\[")


def blank_test_items(code: str) -> str:
    """`code` (already free of comments and strings) with every item under
    `#[cfg(test)]` or `#[cfg(all(test, ...))]` blanked out."""
    out = list(code)
    for match in _TEST_ONLY.finditer(code):
        cursor = _end_of_attribute(code, match.start())
        while True:
            attribute = _ATTRIBUTE.match(code, cursor)
            if not attribute:
                break
            cursor = _end_of_attribute(code, attribute.end() - 1)
        brace, semicolon = code.find("{", cursor), code.find(";", cursor)
        if brace < 0 and semicolon < 0:
            continue
        if semicolon >= 0 and (brace < 0 or semicolon < brace):
            end = semicolon + 1
        else:
            depth, end = 0, brace
            while end < len(code):
                if code[end] == "{":
                    depth += 1
                elif code[end] == "}":
                    depth -= 1
                    if depth == 0:
                        break
                end += 1
            end += 1
        for index in range(match.start(), min(end, len(code))):
            if out[index] != "\n":
                out[index] = " "
    return "".join(out)


def _end_of_attribute(code: str, start: int) -> int:
    """The index just past the attribute whose `[` is at or after `start`."""
    depth, index = 0, code.find("[", start)
    while 0 <= index < len(code):
        if code[index] == "[":
            depth += 1
        elif code[index] == "]":
            depth -= 1
            if depth == 0:
                return index + 1
        index += 1
    return len(code)


_MODULE = re.compile(r"((?:#\s*\[[^\]]*\]\s*)*)\b(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;")
_PATH_ATTRIBUTE = re.compile(r"#\s*\[\s*path\s*=\s*\"([^\"]+)\"\s*\]")


def module_files(source: Path, code: str, original: str, is_root: bool) -> list[Path]:
    """The files of the out-of-line modules `source` declares (`mod name;`).

    `code` has comments, strings and test items blanked, so a test module is
    not followed; the `#[path]` value is read from `original` at the same
    offsets, since blanking emptied the string.
    """
    directory = source.parent
    if not is_root and source.name != "mod.rs":
        directory = directory / source.stem
    files = []
    for match in _MODULE.finditer(code):
        name = match.group(2)
        explicit = _PATH_ATTRIBUTE.search(original, match.start(1), match.end(1))
        if explicit:
            files.append((source.parent / explicit.group(1)).resolve())
            continue
        for candidate in (directory / f"{name}.rs", directory / name / "mod.rs"):
            if candidate.is_file():
                files.append(candidate.resolve())
                break
    return files


def scan_binary(binary: Binary) -> list[Finding]:
    """The direct subscriber installations in `binary` and its modules."""
    findings: list[Finding] = []
    pending: list[tuple[Path, bool]] = [(binary.source, True)]
    seen: set[Path] = set()
    while pending:
        path, is_root = pending.pop()
        if path in seen or not path.is_file():
            continue
        seen.add(path)
        original = path.read_text(encoding="utf-8", errors="replace")
        code = blank_test_items(blank_comments_and_strings(original))
        for number, line in enumerate(code.splitlines(), start=1):
            for pattern, what in INSTALLS:
                if pattern.search(line):
                    findings.append(Finding(binary, path, number, what))
                    break
        pending.extend((module, False) for module in module_files(path, code, original, is_root))
    return findings


def find_violations(root: Path) -> list[str]:
    """Every violation under `root`, as one message each."""
    root = root.resolve()
    violations: list[str] = []
    exempted: set[str] = set()
    for member in workspace_members(root):
        if is_test_crate(root, member):
            continue
        for binary in binaries(member):
            findings = scan_binary(binary)
            if not findings:
                continue
            source = binary.source.relative_to(root).as_posix()
            if source in EXEMPT:
                exempted.add(source)
                continue
            for finding in findings:
                violations.append(
                    f"{finding.path.relative_to(root).as_posix()}:{finding.line}: binary "
                    f"`{binary.name}` (package `{binary.package}`) installs {finding.what} "
                    "itself; initialise logging through ah_logging (flatten "
                    "ah_logging::CliLoggingArgs, or take the flags with "
                    "CliLoggingArgs::split_from where argv is parsed by hand, and call "
                    "its init) so its records pass the credential-scrubbing writer "
                    "(specs/Logging-Guidelines.md § Implementation Requirements)"
                )
    for source in sorted(set(EXEMPT) - exempted):
        violations.append(
            f"{source}: listed in EXEMPT in scripts/check_binary_logging_init.py, but it "
            "installs no subscriber of its own (or is no longer a binary): remove the entry"
        )
    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    args = parser.parse_args(argv)
    violations = find_violations(args.root)
    for violation in violations:
        print(f"ERROR: {violation}", file=sys.stderr)
    if violations:
        print(
            f"{len(violations)} binary logging violation(s): see "
            "scripts/check_binary_logging_init.py",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
