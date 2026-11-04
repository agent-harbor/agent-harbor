#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Verify the Background Process in the actual AppImage, deb and rpm artifacts.

The real archive tools extract each installer; the production integrity/ELF
verifier checks its resources, and the extracted launcher renders the real PNG
gallery. Every manifest must match the supplied fresh portable build. Removing
an archived runtime library must then make verification fail.
No payload, archive, compiler, executable, or package tool is mocked.
"""

from __future__ import annotations

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import platform
import shlex
import subprocess
import sys
import tempfile
import traceback
import uuid


ROOT = Path(__file__).resolve().parents[1]


def verify_artifact(kind: str, archive: Path, logs: Path, architecture: str, expected_manifest: dict) -> None:
    log_path = logs / f"{kind}.log"
    with log_path.open("w") as log, tempfile.TemporaryDirectory(prefix=f"bpp-{kind}-") as directory, ExitStack() as cleanup:
        scratch = Path(directory)
        extracted = scratch / "extracted"
        env = os.environ.copy()
        env["AH_BACKGROUND_ALWAYS_ON_AUDIO"] = "0"
        for name in ("APPIMAGE_DEBUG_EXEC", "TMUX", "TMUX_PANE", "AH_USER_CONFIG_LOCATION", "AH_DAEMON_DB_PATH"):
            env.pop(name, None)
        for name in ("config", "data", "state", "cache"):
            path = scratch / name
            path.mkdir()
            env[f"XDG_{name.upper()}_HOME"] = str(path)
        (scratch / "tmp").mkdir()
        (scratch / "tmux").mkdir(mode=0o700)
        env["TMPDIR"] = str(scratch / "tmp")
        env["AH_HOME"] = str(scratch / "ah-home")
        env["TMUX_TEST_SOCKET"] = f"bpp-artifact-{uuid.uuid4().hex}"
        env["TMUX_TMPDIR"] = str(scratch / "tmux")

        def cleanup_tmux() -> None:
            owned = scratch / "tmux" / f"tmux-{os.getuid()}" / env["TMUX_TEST_SOCKET"]
            if owned.exists():
                subprocess.run(["tmux", "-L", env["TMUX_TEST_SOCKET"], "kill-server"],
                               env=env, stdout=log, stderr=subprocess.STDOUT, check=True)

        cleanup.callback(cleanup_tmux)

        def run(command: list[str], *, success: bool = True) -> None:
            log.write(f"command: {shlex.join(command)}\n")
            log.flush()
            result = subprocess.run(command, env=env, stdout=log, stderr=subprocess.STDOUT)
            log.write(f"exit: {result.returncode}\n")
            log.flush()
            if (result.returncode == 0) != success:
                raise RuntimeError(f"{kind}: unexpected exit {result.returncode}; log: {log_path}")

        if kind == "appimage":
            run(["appimage-run", "-x", str(extracted), str(archive)])
        elif kind == "deb":
            run(["dpkg-deb", "--extract", str(archive), str(extracted)])
        else:
            extracted.mkdir()
            run(["bsdtar", "-xf", str(archive), "-C", str(extracted)])
        launchers = [path for path in extracted.rglob("ah-background")
                     if path.is_file() and path.parent.name == "cli" and path.parent.parent.name == "resources"]
        if len(launchers) != 1:
            raise RuntimeError(f"{kind}: expected one packaged launcher, found {launchers}; log: {log_path}")
        launcher = launchers[0]
        resources = launcher.parent.parent
        command = [sys.executable, str(ROOT / "scripts/linux-background-package.py"), "verify",
                   "--package", str(resources), "--launcher-directory", "cli", "--arch", architecture]
        run(command)
        packaged_manifest = json.loads((resources / "lib/ah-background/runtime.json").read_text())
        if packaged_manifest != expected_manifest:
            raise RuntimeError(f"{kind}: payload differs from the freshly built portable package; log: {log_path}")
        log.write("Packaged runtime matches the freshly built portable package manifest.\n")
        run([sys.executable, str(ROOT / "tests/verify_background_tray_gallery.py"), str(launcher)])
        # Mutate only this disposable extraction, after proving that the real
        # archive's complete payload both verifies and executes successfully.
        runtime = resources / "lib/ah-background"
        runtime.chmod(0o755)
        (runtime / "libfontconfig.so.1").unlink()
        run(command, success=False)
        log.write("Actual archive payload passed; removing its fontconfig runtime was rejected.\n")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", type=Path, help="fresh portable Nix output expected in every archive")
    parser.add_argument("appimage", type=Path)
    parser.add_argument("deb", type=Path)
    parser.add_argument("rpm", type=Path)
    args = parser.parse_args()
    architecture = {"x86_64": "x64", "aarch64": "arm64"}[platform.machine()]
    log_root = Path(os.environ.get("AH_TEST_LOG_DIR", ROOT / ".result/test-logs"))
    log_root.mkdir(parents=True, exist_ok=True)
    logs = Path(tempfile.mkdtemp(prefix="linux-background-artifacts-", dir=log_root))
    try:
        expected_manifest = json.loads((args.package.resolve(strict=True) / "lib/ah-background/runtime.json").read_text())
        for kind in ("appimage", "deb", "rpm"):
            verify_artifact(kind, getattr(args, kind).resolve(strict=True), logs, architecture, expected_manifest)
    except Exception:
        failure = logs / "failure.log"
        failure.write_text(traceback.format_exc())
        print(f"Linux artifact verification FAILED; log: {failure} ({failure.stat().st_size} bytes)")
        for kind in ("appimage", "deb", "rpm"):
            artifact_log = logs / f"{kind}.log"
            if artifact_log.is_file():
                print(f"  {artifact_log} ({artifact_log.stat().st_size} bytes)")
        return 1
    print(f"Background Process verified in all 3 Linux artifacts; logs: {logs}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
