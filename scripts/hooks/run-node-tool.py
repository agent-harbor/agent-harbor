#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Generic prek helper: run a node-based CLI tool (prettier, markdownlint-cli2,
# eslint via a separate wrapper) over the files prek passes as argv.
#
# Written in Python instead of invoking the tool's `.cmd` shim directly
# because on Windows those shims re-enter cmd.exe, whose parser treats `(`
# in file paths (e.g. `routes/(app)/index.csr.tsx`) as premature IF-block
# closers and dies with `<something> was unexpected at this time`. Calling
# `node <tool>.js …` from Python skips cmd.exe entirely and passes argv
# through CreateProcess untouched.
#
# Usage:
#   run-node-tool.py <bin-name> <cli-arg> [<cli-arg> ...] -- <file> [<file> ...]
# The bin-name is resolved under `node_modules/.bin` from PATH. On non-Windows
# hosts the shim isn't a batch file, so we can call it directly.

import os
import shutil
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _symlink_filter import drop_symlinks  # noqa: E402

# Windows CreateProcess command line is capped near 32 KiB; keep well under it.
CMDLINE_BUDGET = 6000


def chunk(files: list[str]) -> list[list[str]]:
    batches: list[list[str]] = []
    current: list[str] = []
    used = 0
    for f in files:
        cost = len(f) + 1
        if current and used + cost > CMDLINE_BUDGET:
            batches.append(current)
            current = []
            used = 0
        current.append(f)
        used += cost
    if current:
        batches.append(current)
    return batches


_CMD_JS_TOKEN_RE = None  # lazy-init to keep import light


def _find_js_from_cmd_shim(cmd_path: Path) -> str | None:
    """Read `<bin>.cmd` and extract the `.cjs`/`.js`/`.mjs` file it invokes.

    npm's shim template writes the BATCH-PARAMETER form:

        @IF EXIST "%~dp0\\node.exe" (
          "%~dp0\\node.exe"  "%~dp0\\..\\prettier\\bin\\prettier.cjs" %*

    Older generators emit the environment-variable form `%dp0%` after an
    intermediate `SET`. Both are accepted here. Matching only `%dp0%` — as
    this did — never matched a single shim npm actually writes, so every
    lookup fell through to the last-resort `.cmd` branch, which is the one
    thing this helper exists to avoid: it re-enters cmd.exe, which mangles
    `(` in paths and truncates PATH at 8191 characters, so its bare `node`
    fallback dies with "node is not recognized" on a host with a long PATH
    no matter how correctly node was provisioned."""
    global _CMD_JS_TOKEN_RE
    if _CMD_JS_TOKEN_RE is None:
        import re
        _CMD_JS_TOKEN_RE = re.compile(r'"%~?dp0%?[\\/]+([^"]+\.[cm]?js)"', re.IGNORECASE)
    try:
        text = cmd_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    match = _CMD_JS_TOKEN_RE.search(text)
    if not match:
        return None
    rel = match.group(1).replace("\\", "/")
    js_path = (cmd_path.parent / rel).resolve()
    return str(js_path) if js_path.is_file() else None


def resolve_node_entry(bin_name: str) -> tuple[list[str], str | None]:
    """Return (argv_prefix, note). On Windows we prefer `node <tool>.js`
    over invoking the `.cmd` shim, because the shim re-enters cmd.exe.
    On other hosts, calling the bin directly is fine."""
    if os.name != "nt":
        # POSIX: node_modules/.bin/<bin_name> is a symlink to the JS entry
        # and node handles the shebang. Nothing tricky.
        bin_path = shutil.which(bin_name)
        return ([bin_path or bin_name], None)

    bin_path = shutil.which(bin_name)
    if not bin_path:
        return ([bin_name], "not found on PATH")

    # Windows: prefer node + the CLI's `.cjs` entry. `bin_name.cmd` on PATH
    # points to `node_modules/.bin/<bin_name>.cmd`; parse it to find the
    # relative .cjs path npm's template embeds, and invoke that with node.
    cmd_path = Path(bin_path)
    if cmd_path.suffix.lower() != ".cmd":
        # PATHEXT resolution picked something other than the .cmd shim; try
        # its .cmd sibling explicitly.
        alt = cmd_path.with_suffix(".cmd")
        if alt.is_file():
            cmd_path = alt

    js_entry = _find_js_from_cmd_shim(cmd_path) if cmd_path.suffix.lower() == ".cmd" else None
    if js_entry:
        node = shutil.which("node") or "node"
        return ([node, js_entry], None)

    # Last resort: call the .cmd shim. This is the code path that breaks on
    # `(` in file paths; we take it only if the .cjs entry can't be resolved.
    return ([bin_path], "using .cmd shim; paths containing `(` may fail")


def main(argv: list[str]) -> int:
    if "--" not in argv:
        print("usage: run-node-tool.py <bin> [tool-args...] -- <files...>", file=sys.stderr)
        return 2
    split = argv.index("--")
    head, files = argv[:split], argv[split + 1 :]
    if not head:
        print("run-node-tool.py: missing <bin-name>", file=sys.stderr)
        return 2
    bin_name, cli_args = head[0], head[1:]

    prefix, note = resolve_node_entry(bin_name)
    if note:
        print(f"run-node-tool.py: {bin_name}: {note}", file=sys.stderr)

    # Drop tracked symlinks. On Windows these are regular text files whose
    # content is the target path; letting prettier/markdownlint touch them
    # breaks the link on POSIX (typically by adding a trailing newline).
    files = drop_symlinks(files)

    if not files:
        # After filtering, nothing left to lint — nothing to do.
        return 0

    # Every batch runs; the first failing code is returned at the end. See the
    # same note in run-eslint.py: a batch boundary is command-line arithmetic,
    # so stopping at the first failure hides the files behind it and skips
    # their --fix, which makes a whole-repo run report one batch's worth of a
    # problem that spans the tree.
    failure = 0
    for batch in chunk(files):
        cmd = [*prefix, *cli_args, *batch]
        result = subprocess.run(cmd)
        if result.returncode != 0 and failure == 0:
            failure = result.returncode
    return failure


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
