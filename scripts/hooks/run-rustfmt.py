#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Format exactly the Rust files supplied by prek.

Cargo's formatting CLI does not accept source paths as file selectors. Values
after ``cargo fmt --`` are forwarded to rustfmt while Cargo still enumerates
whole workspace targets, which lets a one-file hook rewrite sibling modules.
This wrapper calls rustfmt once per selected file with child traversal disabled.
It also resolves each crate's Cargo edition without invoking Cargo, keeping the
command short enough for native Windows process limits.
"""

from __future__ import annotations

import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _symlink_filter import drop_symlinks  # noqa: E402


ROOT = Path(__file__).resolve().parents[2]
SUPPORTED_EDITIONS = {"2015", "2018", "2021", "2024"}


class RustfmtConfigurationError(ValueError):
    """The selected source file cannot be mapped to a valid Cargo edition."""


def _read_manifest(path: Path) -> dict[object, object]:
    try:
        with path.open("rb") as handle:
            return tomllib.load(handle)
    except (OSError, tomllib.TOMLDecodeError) as error:
        raise RustfmtConfigurationError(f"cannot read Cargo manifest {path}: {error}") from error


def _manifest_ancestors(source: Path, workspace_root: Path) -> list[Path]:
    """Return manifests from the source's directory through the workspace root."""

    root = workspace_root.resolve()
    current = source.resolve().parent
    try:
        current.relative_to(root)
    except ValueError as error:
        raise RustfmtConfigurationError(
            f"Rust source is outside the workspace: {source}"
        ) from error

    manifests: list[Path] = []
    while True:
        manifest = current / "Cargo.toml"
        if manifest.is_file():
            manifests.append(manifest)
        if current == root:
            break
        current = current.parent
    return manifests


def cargo_edition(source: Path, workspace_root: Path = ROOT) -> str:
    """Resolve the source crate's explicit or workspace-inherited edition."""

    manifests = _manifest_ancestors(source, workspace_root)
    if not manifests:
        raise RustfmtConfigurationError(f"no Cargo.toml found for Rust source {source}")

    nearest = _read_manifest(manifests[0])
    package = nearest.get("package", {})
    edition = package.get("edition") if isinstance(package, dict) else None
    if isinstance(edition, str):
        if edition not in SUPPORTED_EDITIONS:
            raise RustfmtConfigurationError(
                f"unsupported Cargo edition {edition!r} in {manifests[0]}"
            )
        return edition

    inherits_workspace = isinstance(edition, dict) and edition.get("workspace") is True
    if edition is not None and not inherits_workspace:
        raise RustfmtConfigurationError(f"invalid package.edition in {manifests[0]}")

    if inherits_workspace:
        for manifest in manifests:
            data = nearest if manifest == manifests[0] else _read_manifest(manifest)
            workspace = data.get("workspace", {})
            workspace_package = workspace.get("package", {}) if isinstance(workspace, dict) else {}
            inherited = (
                workspace_package.get("edition") if isinstance(workspace_package, dict) else None
            )
            if isinstance(inherited, str) and inherited in SUPPORTED_EDITIONS:
                return inherited
        raise RustfmtConfigurationError(
            f"package.edition inherits from a workspace with no valid edition: {manifests[0]}"
        )

    # Cargo defaults packages without an edition field to Rust 2015.
    return "2015"


def main(
    argv: list[str],
    *,
    workspace_root: Path = ROOT,
    rustfmt: str | None = None,
) -> int:
    root = workspace_root.resolve()
    selected = drop_symlinks(argv)
    if not selected:
        return 0

    executable = rustfmt or shutil.which("rustfmt")
    if not executable:
        print("rustfmt: not found on PATH", file=sys.stderr)
        return 127

    failure = 0
    for argument in dict.fromkeys(selected):
        source = Path(argument)
        if not source.is_absolute():
            source = root / source
        if not source.is_file():
            print(f"run-rustfmt.py: Rust source does not exist: {argument}", file=sys.stderr)
            return 2
        try:
            edition = cargo_edition(source, root)
        except RustfmtConfigurationError as error:
            print(f"run-rustfmt.py: {error}", file=sys.stderr)
            return 2

        result = subprocess.run(
            [
                executable,
                "--edition",
                edition,
                "--config-path",
                str(root),
                "--config",
                "skip_children=true",
                str(source.resolve()),
            ],
            cwd=root,
        )
        if result.returncode != 0 and failure == 0:
            # Keep formatting the rest: one unparsable file must not hide the
            # formatting of every file selected after it (run-eslint.py carries
            # the long version of this note). A missing file or an unresolvable
            # edition above still aborts -- those say the invocation is wrong,
            # not that a file needs work.
            failure = result.returncode
    return failure


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
