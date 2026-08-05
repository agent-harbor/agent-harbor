#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Keep repository-wide Clippy gates from rewriting cross-platform lockfiles."""

from __future__ import annotations

import re
import sys
from pathlib import Path

import yaml

_ROOT = Path(__file__).resolve().parent.parent
_CLIPPY_COMMAND = re.compile(r"(?:^|\s)cargo\s+clippy(?:\s|$)")


def active_clippy_commands(text: str) -> list[tuple[int, str]]:
    """Return non-comment command lines that invoke ``cargo clippy``."""

    commands: list[tuple[int, str]] = []
    for line_number, line in enumerate(text.splitlines(), start=1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        if _CLIPPY_COMMAND.search(stripped):
            commands.append((line_number, stripped))
    return commands


def clippy_hook_entries(config_text: str) -> list[str]:
    """Extract Clippy hook bodies from a parsed pre-commit configuration."""

    document = yaml.safe_load(config_text)
    if not isinstance(document, dict):
        return []
    entries: list[str] = []
    for repository in document.get("repos", []):
        if not isinstance(repository, dict):
            continue
        for hook in repository.get("hooks", []):
            if (
                isinstance(hook, dict)
                and hook.get("id") == "clippy"
                and isinstance(hook.get("entry"), str)
            ):
                entries.append(hook["entry"])
    return entries


def validate_policy(config_text: str, justfile_text: str) -> list[str]:
    """Return policy violations for unlocked repository-wide Clippy commands."""

    errors: list[str] = []
    hook_entries = clippy_hook_entries(config_text)
    if len(hook_entries) != 1:
        errors.append(
            f".pre-commit-config.yaml must define exactly one clippy hook; found {len(hook_entries)}"
        )

    hook_commands = [
        command
        for entry in hook_entries
        for command in active_clippy_commands(entry)
    ]
    if hook_entries and not hook_commands:
        errors.append("the clippy hook does not invoke cargo clippy")

    just_commands = active_clippy_commands(justfile_text)
    if not just_commands:
        errors.append("Justfile does not invoke cargo clippy")

    for source, commands in (
        (".pre-commit-config.yaml clippy hook", hook_commands),
        ("Justfile", just_commands),
    ):
        for line_number, command in commands:
            if "--locked" not in command.split():
                errors.append(
                    f"{source}:{line_number}: cargo clippy must use --locked: {command}"
                )
    return errors


def main() -> int:
    config = (_ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8")
    justfile = (_ROOT / "Justfile").read_text(encoding="utf-8")
    errors = validate_policy(config, justfile)
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
