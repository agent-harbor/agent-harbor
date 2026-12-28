#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Require every workspace build script to declare its inputs to Cargo.

WHY THIS EXISTS
---------------
A build script that prints no ``rerun-if-changed`` and no
``rerun-if-env-changed`` directive is rerun whenever *any* file in its package
changes (https://doc.rust-lang.org/cargo/reference/build-scripts.html#change-detection).
The rerun invalidates the package's library, so it and everything downstream
recompile. ``crates/ah-cli/build.rs`` was such a script: editing one file
under ``crates/ah-cli/tests/`` rebuilt the whole ``ah-cli`` library and its
binaries before the edited test could run, about 160 s of a 200 s edit-test
cycle.

WHAT IS CHECKED
---------------
For every package
``cargo metadata`` lists as a workspace member (so implicit path-dependency
members and custom ``build = "..."`` paths are included, and ``build = false``
is respected), the build script's source must, once comments are removed,

* contain a ``cargo:rerun-if-changed=`` or ``cargo:rerun-if-env-changed=``
  directive (either spelling, ``cargo:`` or ``cargo::``), or
* call one of the vetted helpers in ``VETTED_HELPERS``, each of which is itself
  checked to still print a directive.

Comments and ``#[cfg(test)]`` modules are removed first, so a script that only
*mentions* the directive in a comment (two such scripts existed) is not taken
for one that prints it, and a helper whose tests still spell the directive is
not taken for one that still prints it.

LIMITATIONS: A PRESENCE-ONLY CHECK
----------------------------------
The check reads source text; it never runs a build script. It asks only whether
a directive (or a vetted helper call) is present, so it can be wrong both ways.

Missed defects (it passes a script that is still wrong):

* a directive that does not cover every input: a script printing
  ``rerun-if-changed=build.rs`` while it also reads ``data/`` or ``$FOO``
  under-tracks those inputs, and passes. Whether each input a script reads
  (files, directories, environment variables other than the ones Cargo sets,
  including those the ``cc`` crate reads) has a directive is left to review;
* a directive that is present but never printed: inside a branch that does not
  run on this target, after an early ``return``, in a function nobody calls, or
  in a ``#[cfg(test)]`` item other than a module;
* a directive that is only quoted inside other text, such as
  ``cargo:warning=add cargo:rerun-if-changed=...``.

False alarms (it flags a script that is right). Both are fixed by rewriting the
script into the recognised form, or by extending this checker:

* a directive assembled at run time, so no single string literal holds
  ``cargo:rerun-if-changed=`` (``format!("cargo:{kind}={path}")``, ``concat!``,
  or a prefix added by a local printing helper, as ``ah_l10n`` does
  internally). Spell the directive as one literal;
* a vetted helper reached through a ``use`` alias or a re-export
  (``use ah_l10n::build::generate; generate()``, ``use ah_l10n::build as b``)
  rather than called by its full path. Call it by the path in
  ``VETTED_HELPERS``, or add a new helper there, with its source, so the
  helper is checked too.

Usage:
    python3 scripts/check_build_script_rerun.py [--manifest-path PATH]

Prints one line per violation and exits 1, or exits 0 silently when every build
script declares its inputs.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parent.parent

#: A Cargo change-detection directive, in the single-colon form every Cargo
#: accepts and the double-colon form of Cargo 1.77+
#: (https://doc.rust-lang.org/cargo/reference/build-scripts.html#outputs-of-the-build-script).
DIRECTIVE = re.compile(r"cargo::?rerun-if-(?:env-)?changed=")

#: The directive without its ``cargo:`` prefix, for the vetted helpers: one
#: (``ah_l10n``) formats ``rerun-if-changed=...`` and adds the prefix in a
#: shared printing function.
HELPER_DIRECTIVE = re.compile(r"rerun-if-(?:env-)?changed=")


@dataclass(frozen=True)
class Helper:
    """A library function a build script may call instead of printing directives."""

    #: The call as a build script spells it, fully qualified.
    call: str
    #: The helper's source, relative to the workspace root; it must print a
    #: directive itself, or calling it proves nothing.
    source: str


VETTED_HELPERS: tuple[Helper, ...] = (
    # Watches `$CARGO_MANIFEST_DIR/l10n` and each catalog file it reads.
    Helper("ah_l10n::build::generate", "crates/ah-l10n/src/build.rs"),
    # Watches each migration root it embeds.
    Helper("ah_db_migrations::build_script::run", "crates/ah-db-migrations/src/build_script.rs"),
)


#: The opening of a raw (byte) string literal; group 1 is its hashes.
_RAW_STRING_HEAD = re.compile(r'b?r(#*)"')
#: A character literal ('x', '\n', '\u{..}'); a lifetime ('a) does not match.
_CHAR_LITERAL = re.compile(r"'(?:\\(?:u\{[0-9a-fA-F_]*\}|x[0-9a-fA-F]{2}|.)|[^\\'])'")


def _segments(source: str) -> list[tuple[str, str]]:
    """Split Rust ``source`` into ``("code" | "literal" | "comment", text)`` runs.

    Literals are string, raw string, byte string and character literals, so a
    ``//`` inside a string is not taken for a comment and a directive inside a
    string is recognised as one. Block comments nest, as in Rust
    (https://doc.rust-lang.org/reference/comments.html).
    """
    segments: list[tuple[str, str]] = []
    i = 0
    n = len(source)
    while i < n:
        c = source[i]
        nxt = source[i + 1] if i + 1 < n else ""
        if c == "/" and nxt == "/":
            end = source.find("\n", i)
            end = n if end == -1 else end
            segments.append(("comment", source[i:end]))
            i = end
            continue
        if c == "/" and nxt == "*":
            depth = 1
            j = i + 2
            while j < n and depth:
                pair = source[j : j + 2]
                if pair == "/*":
                    depth += 1
                    j += 2
                elif pair == "*/":
                    depth -= 1
                    j += 2
                else:
                    j += 1
            segments.append(("comment", source[i:j]))
            i = j
            continue
        raw = _RAW_STRING_HEAD.match(source, i) if c in "rb" and _starts_token(source, i) else None
        if raw:
            terminator = '"' + raw.group(1)
            end = source.find(terminator, raw.end())
            end = n if end == -1 else end + len(terminator)
            segments.append(("literal", source[i:end]))
            i = end
            continue
        if c == '"':
            j = i + 1
            while j < n and source[j] != '"':
                j += 2 if source[j] == "\\" else 1
            segments.append(("literal", source[i : j + 1]))
            i = j + 1
            continue
        if c == "'":
            # A character literal ('x', '\n', '\u{..}'), not a lifetime ('a).
            literal = _CHAR_LITERAL.match(source, i)
            if literal:
                segments.append(("literal", literal.group(0)))
                i = literal.end()
                continue
        segments.append(("code", c))
        i += 1
    return segments


def _starts_token(source: str, index: int) -> bool:
    """Whether ``source[index]`` begins a token (``r"`` in ``bar"`` does not)."""
    return index == 0 or not (source[index - 1].isalnum() or source[index - 1] == "_")


def strip_comments(source: str) -> str:
    """Return Rust ``source`` with every comment replaced by its newlines only.

    Keeping the newlines keeps line numbers stable for anyone debugging a result.
    """
    return "".join(
        "\n" * text.count("\n") if kind == "comment" else text for kind, text in _segments(source)
    )


#: The head of a unit-test module, which is not compiled into the build script
#: or the helper and so proves nothing about what they print.
_TEST_MODULE = re.compile(
    r"#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{"
)


def live_code(source: str) -> str:
    """``source`` without comments and without ``#[cfg(test)] mod … { … }`` blocks.

    A helper's own tests assert on the directives it prints, so their string
    literals would otherwise satisfy the check after the helper stopped
    printing them.
    """
    code = strip_comments(source)
    # Braces inside literals must not count, so match on a copy whose literal
    # text is blanked (same length, so offsets carry over).
    masked = "".join(
        " " * len(text) if kind == "literal" else text for kind, text in _segments(code)
    )
    kept: list[str] = []
    position = 0
    for head in _TEST_MODULE.finditer(masked):
        if head.start() < position:
            continue
        depth = 0
        end = len(masked)
        for index in range(head.end() - 1, len(masked)):
            if masked[index] == "{":
                depth += 1
            elif masked[index] == "}":
                depth -= 1
                if depth == 0:
                    end = index + 1
                    break
        kept.append(code[position : head.start()])
        kept.append("\n" * code.count("\n", head.start(), end))
        position = end
    kept.append(code[position:])
    return "".join(kept)


def declares_inputs(source: str, pattern: re.Pattern[str] = DIRECTIVE) -> bool:
    """Whether the live code of ``source`` prints a change-detection directive."""
    return bool(pattern.search(live_code(source)))


def vetted_helper_called(source: str) -> Helper | None:
    """The first vetted helper the live code of ``source`` calls."""
    code = live_code(source)
    for helper in VETTED_HELPERS:
        if re.search(re.escape(helper.call) + r"\s*\(", code):
            return helper
    return None


def build_scripts(metadata: dict) -> list[tuple[str, Path]]:
    """Every workspace member's build script, as ``(package name, path)``.

    ``metadata`` is ``cargo metadata --format-version 1`` output; a build
    script is the target whose ``kind`` includes ``custom-build``.
    """
    members = set(metadata.get("workspace_members", ()))
    scripts = []
    for package in metadata.get("packages", ()):
        if package.get("id") not in members:
            continue
        for target in package.get("targets", ()):
            if "custom-build" in target.get("kind", ()):
                scripts.append((package["name"], Path(target["src_path"])))
    return sorted(scripts, key=lambda item: str(item[1]))


def find_violations(metadata: dict, root: Path) -> list[str]:
    """Every build script in ``metadata`` that does not declare its inputs.

    ``root`` is the workspace root; paths in messages are relative to it, and
    each vetted helper's source is read from it.
    """
    violations: list[str] = []

    def shown(path: Path) -> str:
        try:
            # "/" on every platform, so the messages (and their tests) are the same on Windows.
            return path.resolve().relative_to(root.resolve()).as_posix()
        except ValueError:
            return path.as_posix()

    for helper in VETTED_HELPERS:
        helper_path = root / helper.source
        try:
            helper_source = helper_path.read_text(encoding="utf-8")
        except OSError as error:
            violations.append(f"{helper.source}: cannot read vetted helper {helper.call}: {error}")
            continue
        if not declares_inputs(helper_source, HELPER_DIRECTIVE):
            violations.append(
                f"{helper.source}: vetted helper {helper.call} no longer prints a "
                "rerun-if-changed/rerun-if-env-changed directive; build scripts calling it "
                "are rerun on every change to their package"
            )

    for package, path in build_scripts(metadata):
        try:
            source = path.read_text(encoding="utf-8")
        except OSError as error:
            violations.append(f"{shown(path)} ({package}): cannot read build script: {error}")
            continue
        if declares_inputs(source) or vetted_helper_called(source):
            continue
        violations.append(
            f"{shown(path)} ({package}): prints no cargo:rerun-if-changed or "
            "cargo:rerun-if-env-changed directive, so Cargo reruns it (and rebuilds the "
            "package) on every change to any file in the package. Print one per input it "
            "reads, or cargo:rerun-if-changed=build.rs when it reads only variables Cargo "
            "sets (https://doc.rust-lang.org/cargo/reference/build-scripts.html#change-detection)"
        )
    return violations


def cargo_metadata(manifest_path: Path) -> dict:
    """Run ``cargo metadata --no-deps`` on ``manifest_path``.

    ``--no-deps`` skips dependency resolution, so no network and no lockfile
    write; ``--locked`` is passed anyway, as every hook-reachable cargo call
    here must (scripts/check_rust_gates_locked.py).
    """
    command = [
        os.environ.get("AH_REAL_CARGO") or "cargo",
        "metadata",
        "--no-deps",
        "--format-version",
        "1",
        "--locked",
        "--manifest-path",
        str(manifest_path),
    ]
    # Cargo writes UTF-8 whatever the locale is.
    result = subprocess.run(command, capture_output=True, encoding="utf-8", check=False)
    if result.returncode != 0:
        raise RuntimeError(
            f"`{' '.join(command)}` failed with exit status {result.returncode}:\n{result.stderr}"
        )
    return json.loads(result.stdout)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument(
        "--manifest-path",
        type=Path,
        default=_REPO_ROOT / "Cargo.toml",
        help="the workspace root manifest (default: this repository's)",
    )
    args = parser.parse_args(argv)
    try:
        metadata = cargo_metadata(args.manifest_path)
    except (OSError, RuntimeError, json.JSONDecodeError) as error:
        print(f"check_build_script_rerun: {error}", file=sys.stderr)
        return 2
    root = Path(metadata.get("workspace_root") or args.manifest_path.parent)
    violations = find_violations(metadata, root)
    for violation in violations:
        print(violation)
    return 1 if violations else 0


if __name__ == "__main__":
    sys.exit(main())
