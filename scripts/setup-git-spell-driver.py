#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Configure the repository-local spell-dictionary merge driver.

Nix devshell entry can run concurrently when review agents or task sessions
start at the same time. Git protects `.git/config` with `config.lock`, but
parallel `git config` writers still race and one process can fail before the
devshell is ready. This helper serializes the two config writes with an
advisory lock stored in the repository's common git directory.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

try:
    import fcntl
except ImportError:  # pragma: no cover - Windows devshells do not use this path.
    fcntl = None  # type: ignore[assignment]


SPELL_DRIVER_NAME = "Spell dictionary merge driver"
SPELL_DRIVER_COMMAND = "python3 scripts/merge-spell-dicts.py %O %A %B %P"


def git_output(*args: str) -> str:
    result = subprocess.run(
        ["git", *args],
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    return result.stdout.strip()


def git_config(key: str, value: str) -> None:
    subprocess.run(["git", "config", "--local", key, value], check=True)


def git_common_dir() -> Path:
    common_dir = git_output("rev-parse", "--git-common-dir")
    path = Path(common_dir)
    if not path.is_absolute():
        path = Path.cwd() / path
    return path.resolve()


def configure() -> None:
    lock_path = git_common_dir() / "config.ah-spell-driver.lock"
    with lock_path.open("a+", encoding="utf-8") as lock_file:
        if fcntl is not None:
            fcntl.flock(lock_file.fileno(), fcntl.LOCK_EX)
        git_config("merge.spell-dict.name", SPELL_DRIVER_NAME)
        git_config("merge.spell-dict.driver", SPELL_DRIVER_COMMAND)


def main() -> int:
    try:
        configure()
    except subprocess.CalledProcessError as exc:
        if exc.stderr:
            sys.stderr.write(exc.stderr)
        return exc.returncode
    except OSError as exc:
        print(f"failed to configure spell-dict merge driver: {exc}", file=sys.stderr)
        return 1

    print("Configured spell-dict merge driver for .cspell.json and .dic files")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
