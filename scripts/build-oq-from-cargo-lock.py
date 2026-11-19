#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Build the bundled `oq` CLI at the revision Cargo.lock pins for `org-query`.

Every packaged `ah` runtime ships `oq` (https://github.com/agent-harbor/oq)
beside the `ah` executable; `ah` names it in AH_OQ_BIN for the processes it
starts, so the TypeScript plan readers find it outside the dev shell
(crates/ah-cli/src/bundled_oq.rs). The Nix packages build it in nix/packages.nix
(`oq`, `oq-portable`); the cargo-built payloads (the Windows installer, and any
other target electron-builder packages from target/<triple>/release) build it
here.

The source URL and revision are read from the `org-query` entry of Cargo.lock,
the same entry nix/packages.nix reads, so the CLI can never drift from the
crate `ah` links: a pin move is the Cargo.lock change alone. `cargo install
--locked` builds it with oq's own Cargo.lock. The library `ah` links is the
`org-query` package and the CLI is the `org-query-cli` package, whose binary
is `oq` (operator decision 2026-11-17).

The result is `oq` (`oq.exe` on Windows targets) in
`${CARGO_TARGET_DIR:-<repo>/target}/<triple>/release/`, beside the other cargo
outputs, where the staging scripts pick it up.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tomllib
from urllib.parse import parse_qs, urlsplit

# The Cargo package `ah` links (library crate `oq_core`).
OQ_LIBRARY_PACKAGE = "org-query"
# The Cargo package that builds the CLI, and the CLI binary it installs.
OQ_CLI_PACKAGE = "org-query-cli"
OQ_BINARY = "oq"
_REVISION = re.compile(r"[0-9a-f]{40}")


class OqPinError(ValueError):
    """Cargo.lock does not pin `org-query` to exactly one git revision."""


@dataclass(frozen=True)
class OqPin:
    """The git source of the pinned `org-query`, which also builds the `oq` CLI."""

    url: str
    rev: str


def oq_pin_from_lock_text(text: str) -> OqPin:
    """Return the git URL and revision of Cargo.lock's `org-query` entry.

    Cargo writes a git source as `git+<url>?rev=<rev>#<resolved commit>`
    (https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html#specifying-dependencies-from-git-repositories).
    The pin must be a full commit, and the requested and resolved revisions
    must agree; anything else (no entry, a registry `org-query`, a branch pin,
    two git entries) is refused rather than guessed.
    """
    try:
        lock = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise OqPinError(f"Cargo.lock is not valid TOML: {error}") from error
    sources = [
        package.get("source", "")
        for package in lock.get("package", [])
        if package.get("name") == OQ_LIBRARY_PACKAGE and package.get("source", "").startswith("git+")
    ]
    if len(sources) != 1:
        raise OqPinError(
            f"Cargo.lock must have exactly one git-sourced {OQ_LIBRARY_PACKAGE} entry, found {len(sources)}"
        )
    source = sources[0]
    parts = urlsplit(source.removeprefix("git+"))
    # The query must be exactly `rev=<resolved>`: a `branch=`/`tag=` pin, or
    # any other parameter beside `rev`, is refused (nix/packages.nix
    # `oqLockEntry` refuses the same sources).
    query = parse_qs(parts.query, keep_blank_values=True)
    resolved = parts.fragment
    if query != {"rev": [resolved]} or not _REVISION.fullmatch(resolved):
        raise OqPinError(f"{OQ_LIBRARY_PACKAGE} is not pinned to one full commit revision: {source}")
    url = parts._replace(query="", fragment="").geturl()
    return OqPin(url=url, rev=resolved)


def oq_pin(cargo_lock: Path) -> OqPin:
    """Read the `org-query` pin from a Cargo.lock file."""
    return oq_pin_from_lock_text(cargo_lock.read_text(encoding="utf-8"))


def oq_file_name(target: str) -> str:
    """The `oq` executable name for a Rust target triple."""
    return "oq.exe" if "-windows-" in target else "oq"


def install_command(pin: OqPin, target: str, root: Path, cargo: str = "cargo") -> list[str]:
    """The `cargo install` invocation that builds the pinned `oq` for `target`.

    It installs the `oq` binary of the `org-query-cli` package. `--locked`
    uses oq's own Cargo.lock; `--force` rebuilds even when an `oq`
    of the same version is already installed under `root`, so the result is
    always this pin's build.
    """
    return [
        cargo,
        "install",
        "--locked",
        "--force",
        "--git",
        pin.url,
        "--rev",
        pin.rev,
        "--target",
        target,
        "--root",
        str(root),
        "--bin",
        OQ_BINARY,
        OQ_CLI_PACKAGE,
    ]


def build_oq(repo_root: Path, target_root: Path, target: str, cargo: str = "cargo") -> Path:
    """Build the pinned `oq` for `target` and place it in `<target_root>/<target>/release`.

    Returns the path of the placed executable. Raises `OqPinError` for a bad
    pin, `subprocess.CalledProcessError` when cargo fails, and
    `FileNotFoundError` when cargo succeeds without producing the executable.
    """
    pin = oq_pin(repo_root / "Cargo.lock")
    install_root = target_root / target / "oq-install"
    subprocess.run(install_command(pin, target, install_root, cargo), check=True)
    name = oq_file_name(target)
    built = install_root / "bin" / name
    if not built.is_file():
        raise FileNotFoundError(f"cargo install did not produce {built}")
    destination_dir = target_root / target / "release"
    destination_dir.mkdir(parents=True, exist_ok=True)
    destination = destination_dir / name
    if not (destination.exists() and built.samefile(destination)):
        shutil.copy2(built, destination)
    return destination


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--target", required=True, help="Rust target triple to build oq for")
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument(
        "--print-pin",
        action="store_true",
        help="print the pinned URL and revision and exit without building",
    )
    args = parser.parse_args()
    try:
        if args.print_pin:
            pin = oq_pin(args.repo_root / "Cargo.lock")
            print(f"{pin.url} {pin.rev}")
            return 0
        # A relative CARGO_TARGET_DIR is relative to Cargo's working directory,
        # which is also the caller's, as in stage-windows-cli-binaries.py.
        target_root = Path(os.environ.get("CARGO_TARGET_DIR") or args.repo_root / "target")
        destination = build_oq(args.repo_root, target_root, args.target)
    except (OSError, OqPinError, subprocess.CalledProcessError) as error:
        print(f"Building the bundled oq failed: {error}", file=sys.stderr)
        return 1
    print(f"Built the bundled oq for {args.target}: {destination}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
