#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# prek hook: run `yarn eslint --fix` over the files prek passes as argv.
#
# Written in Python instead of a bash one-liner because prek on Windows
# funnels the hook entry through an outer `bash -c "cmd file1 file2 ..."`
# invocation, and files under `webui/app/src/routes/(app)/...` (SolidJS
# route groups) put `(` on that outer command line and kill the parser
# before the hook ever runs.
#
# Also handles the Windows CreateProcess ~8 KiB command-line cap by
# batching argv into chunks, matching the previous `xargs -s 6000`
# behaviour of the bash entry.

import os
import shutil
import subprocess
import sys
from pathlib import Path

# Match the previous `xargs -s 6000` budget; leave headroom for `yarn run -T
# eslint --fix ` and the trailing argv terminator.
CMDLINE_BUDGET = 6000


def chunk(files: list[str]) -> list[list[str]]:
    batches: list[list[str]] = []
    current: list[str] = []
    used = 0
    for f in files:
        # +1 for the separator that would join args on the command line.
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


def eslint_node_options() -> dict[str, str]:
    """Add --max-old-space-size to NODE_OPTIONS if the caller didn't already.
    Mirrors the previous bash entry's behaviour so eslint doesn't OOM under
    prek --all-files against the full workspace."""
    env = os.environ.copy()
    node_opts = env.get("NODE_OPTIONS", "")
    if "--max-old-space-size=" in node_opts:
        return env
    limit = env.get("ESLINT_NODE_MAX_OLD_SPACE_SIZE_MB", "8192")
    addition = f"--max-old-space-size={limit}"
    env["NODE_OPTIONS"] = f"{node_opts} {addition}".strip()
    return env


def find_yarn_js() -> str | None:
    """Locate corepack's bundled yarn.js next to the resolved node executable.
    On Windows, invoking `yarn.cmd` re-enters cmd.exe, whose parser treats
    `(` in file paths (e.g. `routes/(app)/index.csr.tsx`) as premature IF-block
    closers and dies with `<something> was unexpected at this time`. Calling
    `node yarn.js …` skips cmd.exe entirely and passes argv through
    CreateProcess untouched."""
    node = shutil.which("node")
    if not node:
        return None
    # corepack's yarn.js sits next to node under
    #   <node_dir>/node_modules/corepack/dist/yarn.js
    node_dir = Path(node).resolve().parent
    candidate = node_dir / "node_modules" / "corepack" / "dist" / "yarn.js"
    return str(candidate) if candidate.is_file() else None


def main(argv: list[str]) -> int:
    if os.environ.get("NIX_BUILD_TOP") and not os.environ.get("IN_NIX_SHELL"):
        # Short-circuit inside a Nix package build only: `nix develop` (so
        # scripts/nix-env.sh) and direnv export NIX_BUILD_TOP too, together
        # with IN_NIX_SHELL, which a package build never sets.
        print("Skipping eslint in nix build.", file=sys.stderr)
        return 0
    if not argv:
        return 0
    env = eslint_node_options()
    yarn_js = find_yarn_js()
    if yarn_js:
        # Prefer `node yarn.js …` on all platforms so we don't re-enter cmd.exe
        # on Windows. On Linux/macOS this is just an equivalent invocation.
        node = shutil.which("node") or "node"
        base_cmd = [node, yarn_js]
    else:
        # Fallback: use whatever `yarn` resolves to (fine on Linux/macOS).
        base_cmd = [shutil.which("yarn") or "yarn"]
    # Every batch runs, and the first failing code is returned at the end. A
    # batch is an accident of command-line length, not a unit of meaning:
    # returning on the first failure reported one file's errors and left every
    # later batch unlinted and unfixed, while the hook's summary looked like a
    # complete answer. Under `--all-files` that is one CI round trip per batch.
    failure = 0
    for batch in chunk(argv):
        cmd = [*base_cmd, "run", "-T", "eslint", "--fix", *batch]
        result = subprocess.run(cmd, env=env)
        if result.returncode != 0 and failure == 0:
            failure = result.returncode
    return failure


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
