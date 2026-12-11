#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Stage Cargo's Windows artifacts at electron-builder's fixed resource paths.

Cargo honors CARGO_TARGET_DIR, whereas electron-builder.yml reads target/ under
the repository. Keep that packaging boundary explicit, including the resident
Background Process, the sandbox DLL, the bundled oq, the built-in SaaS
connector server (ah-mcp-connector.exe), the updater's helper and the MSI's
package guard DLL. A missing fresh output
must fail even when an earlier build left a file at the destination.
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import shutil
import sys


TARGETS = ("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")
ARTIFACTS = (
    "ah.exe",
    "ah-background.exe",
    "agentharborfs-winfsp-host.exe",
    "llm-api-proxy.exe",
    # The built-in SaaS connector server, beside ah.exe: the Connector Tool
    # Gateway starts it only from there (decision S,
    # specs/Department-SaaS-Connectors.md § The connector server).
    "ah-mcp-connector.exe",
    "ah_sandbox_interpose_shim.dll",
    # The bundled oq (scripts/build-oq-from-cargo-lock.py), beside ah.exe,
    # which names it in AH_OQ_BIN for the processes it starts.
    "oq.exe",
    # The updater's helper, packaged in resources\cli\ (BPP-M2u;
    # crates/ah-windows-updater), and the MSI's package guard DLL, which the
    # MSI carries in its Binary table rather than installing it
    # (electron-app/build-resources/msiProject.cjs, AH_MSI_GUARD_DLL).
    "ah-update-helper.exe",
    "ah_msi_guard.dll",
)


def stage_binaries(repo_root: Path, target_root: Path, target: str) -> Path:
    """Copy a complete target's CLI payload, or reject missing build outputs.

    The function is also usable by build tooling without invoking the CLI. It
    performs all existence checks before copying, and leaves same-file outputs
    alone when Cargo uses the default in-tree target directory.
    """
    if target not in TARGETS:
        raise ValueError(f"unsupported Windows target: {target}")
    source_dir = target_root / target / "release"
    destination_dir = repo_root / "target" / target / "release"
    missing = [str(source_dir / name) for name in ARTIFACTS if not (source_dir / name).is_file()]
    if missing:
        raise FileNotFoundError("missing Cargo output(s): " + ", ".join(missing))

    destination_dir.mkdir(parents=True, exist_ok=True)
    for name in ARTIFACTS:
        source = source_dir / name
        destination = destination_dir / name
        if destination.exists() and source.samefile(destination):
            continue
        shutil.copy2(source, destination)
    return destination_dir


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", choices=TARGETS, required=True)
    parser.add_argument("--repo-root", type=Path, default=Path(__file__).resolve().parents[1])
    args = parser.parse_args()
    # A relative CARGO_TARGET_DIR is relative to Cargo's working directory,
    # which is also the caller's directory here. pathlib accepts native Windows
    # drive paths without introducing Git Bash's POSIX path conversion.
    target_root = Path(os.environ.get("CARGO_TARGET_DIR") or args.repo_root / "target")
    try:
        destination = stage_binaries(args.repo_root, target_root, args.target)
    except (OSError, ValueError) as error:
        print(f"Windows CLI staging failed: {error}", file=sys.stderr)
        return 1
    print(f"Staged {len(ARTIFACTS)} Windows CLI artifacts in {destination}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
