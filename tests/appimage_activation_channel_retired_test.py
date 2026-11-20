#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The hot-upgrade "Linux AppImage" activation channel stays retired (BPP-M2n).

milestones/2026-11-02-Background-Process-Packaging.milestones.org, BPP-M2n;
specs/Packaging.md, "Canonical Locations". The channel described a CLI AppImage
in side-by-side roots that expose `bin/ah`, started through
`packaging/appimage/ah-launcher`. No release ever shipped a CLI AppImage: only
the Installed-Version-Activation proofs built one, locally, with
`nix bundle --bundler .#toAppImageNS .#agent-harbor`. The operator retired the
channel on 2026-11-18 (Zahary Karadjov). `--runtime-channel` stays a free-form
label, so `appimage` is still accepted; nothing may produce it.

The Electron desktop app's AppImage is a different artifact and stays: the
vacuity guards require its recipes, so this test cannot pass by also removing
them.

No mocks: the cases read the real tree, run the real portable evidence gate's
`--help`, read the release gate's real family table and evaluate the real
flake's `bundlers` output with Nix (evaluation only, nothing is built). The
evaluation case is skipped, with its reason printed, only when `nix` is not on
PATH.
"""

from __future__ import annotations

import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import traceback


ROOT = Path(__file__).resolve().parents[1]
JUSTFILE = ROOT / "Justfile"
FLAKE = ROOT / "flake.nix"
EVIDENCE_GATE = ROOT / "tests/portable-linux-upgrade/run-portable-linux-evidence-gate.sh"
RELEASE_GATE = ROOT / "tests/package-release-gate/run-package-activation-release-gate.sh"
RETIRED_PATHS = ("packaging/appimage", "tests/appimage-linux-upgrade")
# The portable tarball proof and the Electron AppImage's own recipes stay.
KEPT_RECIPES = ("test-portable-linux-tarball-upgrade", "test-linux-appimage-runtime-incus",
                "build-electron-linux-appimage")
SETS_APPIMAGE_CHANNEL = re.compile(
    r"AH_RUNTIME_ROOT_CHANNEL\s*[=:]\s*[\"']?appimage\b|--runtime-channel(?:\s+|=)[\"']?appimage\b")


def justfile_recipes() -> set[str]:
    names = set()
    for line in JUSTFILE.read_text().splitlines():
        # A recipe header is `name [params]: [deps]` at column 0; parameter
        # defaults may contain `=`, an assignment is `name := value`.
        if re.match(r"^[A-Za-z0-9_-]+\s*:=", line):
            continue
        match = re.match(r"^@?([A-Za-z0-9_-]+)(?:\s[^#]*?)?:(?!=)", line)
        if match:
            names.add(match.group(1))
    return names


def retired_paths_are_gone() -> None:
    for relative in RETIRED_PATHS:
        assert not (ROOT / relative).exists(), f"{relative} exists"


def justfile_has_no_appimage_activation_recipes() -> None:
    recipes = justfile_recipes()
    retired = sorted(name for name in recipes if name.startswith("test-appimage-linux-"))
    assert not retired, f"the Justfile still defines {retired}"
    for recipe in KEPT_RECIPES:
        assert recipe in recipes, f"vacuity guard: the Justfile has no {recipe!r} recipe"


def flake_has_no_appimage_bundler() -> None:
    text = FLAKE.read_text()
    code = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))
    assert not re.search(r"^\s*nix-appimage\s*=", code, re.MULTILINE), "flake.nix declares the nix-appimage input"
    assert "nix-appimage" not in code, "flake.nix still refers to nix-appimage"
    assert "toAppImageNS" not in code, "flake.nix still exports toAppImageNS"
    assert re.search(r"^\s*bundlers\s*=\s*\{", code, re.MULTILINE), "vacuity guard: no bundlers input in flake.nix"


def evaluated_bundlers_have_no_appimage() -> None:
    if shutil.which("nix") is None:
        print("SKIP evaluated_bundlers_have_no_appimage: nix is not on PATH")
        return
    result = subprocess.run(["nix", "eval", "--json", f"{ROOT}#bundlers.x86_64-linux",
                             "--apply", "builtins.attrNames"], text=True, capture_output=True, timeout=900)
    assert result.returncode == 0, f"nix eval of the flake's bundlers failed: {result.stderr[-2000:]}"
    names = json.loads(result.stdout)
    assert "toAppImageNS" not in names, f"the flake's x86_64-linux bundlers include toAppImageNS: {names}"
    for name in ("toDEB", "toRPM"):
        assert name in names, f"vacuity guard: the flake's x86_64-linux bundlers lack {name}: {names}"


def gates_name_no_appimage_proof() -> None:
    result = subprocess.run(["bash", str(EVIDENCE_GATE), "--help"], text=True, capture_output=True, timeout=60)
    assert result.returncode == 0, f"the portable evidence gate's --help exited {result.returncode}: {result.stderr}"
    help_text = result.stdout + result.stderr
    assert "portable tarball" in help_text.lower(), f"vacuity guard: --help names no portable tarball proof"
    assert "appimage" not in help_text.lower(), "run-portable-linux-evidence-gate.sh --help mentions an AppImage proof"
    families = re.findall(r'RequiredFamily\(\s*"([^"]+)"', RELEASE_GATE.read_text())
    assert families, "vacuity guard: no RequiredFamily(...) entries in the release gate"
    with_appimage = [family for family in families if "appimage" in family.lower()]
    assert not with_appimage, f"the package activation release gate requires {with_appimage}"
    assert "linux-portable-tarball" in families, f"vacuity guard: no linux-portable-tarball family in {families}"


def nothing_produces_the_appimage_channel() -> None:
    producers = []
    for directory in ("packaging", "nix", "install"):
        for path in sorted((ROOT / directory).rglob("*")):
            if not path.is_file():
                continue
            try:
                text = path.read_text()
            except (UnicodeDecodeError, OSError):
                continue
            for number, line in enumerate(text.splitlines(), 1):
                if SETS_APPIMAGE_CHANNEL.search(line):
                    producers.append(f"{path.relative_to(ROOT)}:{number}")
    assert not producers, f"these set the retired appimage runtime channel: {producers}"


CASES = (
    retired_paths_are_gone,
    justfile_has_no_appimage_activation_recipes,
    flake_has_no_appimage_bundler,
    evaluated_bundlers_have_no_appimage,
    gates_name_no_appimage_proof,
    nothing_produces_the_appimage_channel,
)


def main() -> int:
    failed = 0
    for case in CASES:
        try:
            case()
        except AssertionError as error:
            failed += 1
            print(f"FAIL {case.__name__}: {error}")
        except Exception:
            failed += 1
            print(f"FAIL {case.__name__}:")
            traceback.print_exc()
        else:
            print(f"PASS {case.__name__}")
    print(f"AppImage activation channel retirement {'FAILED' if failed else 'passed'} "
          f"({len(CASES) - failed}/{len(CASES)})")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
