# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared helper: drop symlink files from a list of prek-supplied paths.
#
# On POSIX, prek's file-type filters already exclude symlinks. On Windows,
# git-tracked symlinks are checked out as regular text files whose content
# is the target path — POSIX file-type detection (`os.path.islink`) returns
# False for them, so a bare markdownlint/prettier run happily "reformats"
# the symlink target string (typically adding a trailing newline), which
# then breaks the link when the tree is checked out on a POSIX host.
#
# `git ls-files -s <paths>` reports the index mode; mode 120000 identifies
# a symlink regardless of how the working tree renders it.

import subprocess


def drop_symlinks(paths: list[str]) -> list[str]:
    if not paths:
        return paths
    try:
        proc = subprocess.run(
            ["git", "ls-files", "-s", "-z", "--", *paths],
            check=True,
            capture_output=True,
        )
    except (OSError, subprocess.CalledProcessError):
        # Repo not accessible — fall back to passing everything through.
        return paths
    symlinks: set[str] = set()
    # Format: "<mode> <sha> <stage>\t<path>\0"
    for entry in proc.stdout.split(b"\0"):
        if not entry:
            continue
        try:
            meta, path = entry.split(b"\t", 1)
        except ValueError:
            continue
        mode = meta.split(b" ", 1)[0]
        if mode == b"120000":
            symlinks.add(path.decode("utf-8", errors="replace"))
    if not symlinks:
        return paths
    return [p for p in paths if p not in symlinks]
