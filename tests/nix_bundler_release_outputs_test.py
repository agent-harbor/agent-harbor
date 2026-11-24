#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The release bundles only agent-harbor-fs with the Nix bundler (BPP-M2n).

milestones/2026-11-02-Background-Process-Packaging.milestones.org, BPP-M2n;
specs/Packaging.md, "1. Nix Bundler Packages". "Build Linux packages" bundled
the whole `agent-harbor` closure three times with the Nix bundlers: an AppImage
(3,191,782,216 bytes in v0.6.17), a .deb (2,201,490,992) and an .rpm
(3,261,151,475). All three were over GitHub's 2 GiB per-asset limit, so the
publish job moved them out of the release without failing (job 128835826760),
and the repositories take no Nix-bundler package (PKG-AREQ1), so no channel
ever carried them. The operator decided on 2026-11-18 (Zahary Karadjov) to
stop building them; the 23 MB `agent-harbor-fs` bundles stay, and the 2 GiB
step becomes a guard that fails the release instead of moving an asset.

The cases read the real release.yml, publish-release.yml and Justfile, and run
the real scripts/bundle-linux-package.sh, scripts/collect-linux-artifacts.sh
and the guard steps' `run:` scripts as extracted from the workflows. The
workflows are read with a narrow reader for their layout (jobs at two spaces,
steps at six), not general YAML, so the test needs only the standard library
(run it as `python3 -I`); each case has a vacuity guard that fails if the
layout stops matching.

Mock justification:
- A fake `nix` first on PATH records its arguments in a marker file and exits
  1. The real call is a multi-hour bundle of a Nix closure, and the property
  under test is that bundle-linux-package.sh refuses before it is reached; the
  one allowed bundle (`deb agent-harbor-fs`) must reach it, which the marker
  shows.
- The bundler result directories handed to collect-linux-artifacts.sh hold
  empty files under the names release run 42434308640 produced. Only their
  names reach the code under test.
- The guard's oversized asset is a sparse file made with truncate(1): its size
  is real, and it uses no disk.
"""

from __future__ import annotations

import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import traceback


ROOT = Path(__file__).resolve().parents[1]
RELEASE = ROOT / ".github/workflows/release.yml"
PUBLISH_RELEASE = ROOT / ".github/workflows/publish-release.yml"
JUSTFILE = ROOT / "Justfile"
BUNDLE_SCRIPT = ROOT / "scripts/bundle-linux-package.sh"
COLLECT_SCRIPT = ROOT / "scripts/collect-linux-artifacts.sh"

# The recipes that bundled the whole `agent-harbor` closure (or the
# `agent-harbor-cli` package, which is no flake output since M2) or the
# Nix-bundler AppImage, and the CLI-AppImage check that only that AppImage fed.
RETIRED_RECIPES = (
    "bundle-appimage",
    "bundle-deb-nix",
    "bundle-rpm-nix",
    "bundle-deb-all-nix",
    "bundle-rpm-all-nix",
    "bundle-deb-cli-nix",
    "bundle-rpm-cli-nix",
)
KEPT_RECIPES = ("bundle-deb-fs-nix", "bundle-rpm-fs-nix")
GITHUB_ASSET_LIMIT = 2 * 1024**3  # 2,147,483,648 bytes: GitHub refuses this and more.
# Names from release run 42434308640 (publish job 128835826760's log).
NIX_APPIMAGE = "k6wd1wv79ifjlbhyqsaj9pib1phv10jj-ah.AppImage"


def workflow_jobs(path: Path) -> dict[str, list[list[str]]]:
    """Map each job of a workflow to its steps, each as its raw lines.

    A narrow reader for this repository's workflow layout: `jobs:` at column
    0, job names at two spaces, steps at six (`      - `), step keys at eight.
    """
    text = path.read_text()
    lines = text[text.index("\njobs:\n"):].splitlines()[2:]
    jobs: dict[str, list[list[str]]] = {}
    current = None
    for line in lines:
        if re.match(r"^  [A-Za-z0-9_-]+:\s*$", line):
            current = jobs.setdefault(line.strip()[:-1], [])
        elif current is None:
            continue
        elif line.startswith("      - "):
            current.append([line])
        elif current and (line.startswith("        ") or not line.strip()):
            current[-1].append(line)
        elif line.strip() and not line.startswith("      "):
            # A job-level key after the steps (or a comment at job level) ends
            # the current step.
            if current and not line.lstrip().startswith("#"):
                current.append(["<job key>"])
    return jobs


def step_name(step: list[str]) -> str:
    for line in step:
        match = re.match(r"^\s*-?\s*name:\s*(.+?)\s*$", line)
        if match:
            return match.group(1)
    return step[0].strip()


def code_lines(step: list[str]) -> list[str]:
    """The step's lines without comments (whole-line `#` comments)."""
    return [line for line in step if line.strip() and not line.lstrip().startswith("#")]


def run_script(step: list[str]) -> str:
    """The step's `run: |` block scalar, dedented."""
    for index, line in enumerate(step):
        match = re.match(r"^(\s*)(?:- )?run:\s*\|\s*$", line)
        if match:
            key_indent = len(match.group(1))
            body = []
            for following in step[index + 1:]:
                if following.strip() and len(following) - len(following.lstrip()) <= key_indent:
                    break
                body.append(following)
            indent = min(len(b) - len(b.lstrip()) for b in body if b.strip())
            return "\n".join(b[indent:] for b in body) + "\n"
    raise AssertionError(f"step {step_name(step)!r} has no `run: |` block")


def runs_recipe(step: list[str], recipe: str) -> bool:
    return any(re.search(rf"\bjust {re.escape(recipe)}(?![\w-])", line) for line in code_lines(step))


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


def build_linux_bundles_only_agent_harbor_fs() -> None:
    jobs = workflow_jobs(RELEASE)
    assert "build-linux" in jobs, f"no build-linux job in {sorted(jobs)}"
    for job, steps in jobs.items():
        for step in steps:
            name = step_name(step)
            for recipe in RETIRED_RECIPES:
                assert not runs_recipe(step, recipe), f"{job} step {name!r} runs 'just {recipe}'"
            for line in code_lines(step):
                assert "toAppImageNS" not in line, f"{job} step {name!r} mentions toAppImageNS"
                call = re.search(r"bundle-linux-package\.sh\b(.*)", line)
                if call:
                    words = call.group(1).split()
                    assert len(words) >= 2 and words[0] in ("deb", "rpm") and words[1] == "agent-harbor-fs", \
                        f"{job} step {name!r} runs bundle-linux-package.sh {' '.join(words)}"
    # Vacuity guard: the reader sees build-linux's two kept bundler steps.
    for recipe in KEPT_RECIPES:
        found = [step_name(step) for step in jobs["build-linux"] if runs_recipe(step, recipe)]
        assert len(found) == 1, f"build-linux: expected one step running 'just {recipe}', found {found}"


def justfile_has_no_retired_recipes() -> None:
    recipes = justfile_recipes()
    for recipe in RETIRED_RECIPES + ("verify-appimage",):
        assert recipe not in recipes, f"the Justfile still defines the recipe {recipe!r}"
    for recipe in KEPT_RECIPES:
        assert recipe in recipes, f"vacuity guard: the Justfile has no {recipe!r} recipe"


def bundle_script_refuses_before_nix() -> None:
    with tempfile.TemporaryDirectory(prefix="nix-bundler-outputs-") as temporary:
        base = Path(temporary)
        fakebin = base / "bin"
        fakebin.mkdir()
        marker = base / "nix-called"
        fake_nix = fakebin / "nix"
        fake_nix.write_text('#!/usr/bin/env bash\nprintf "%s\\n" "$*" >>"$AH_TEST_NIX_MARKER"\nexit 1\n')
        fake_nix.chmod(0o755)
        # BASH_ENV and exported bash functions are dropped: under `just`,
        # scripts/nix-env.sh points BASH_ENV at scripts/nix-override-shim.sh,
        # which exports a `nix` function (`export -f nix`) that would shadow
        # the fake and first run its own `nix eval`. The fake then sees the
        # script's own nix call, which is the subject here.
        environment = {key: value for key, value in os.environ.items()
                       if key != "BASH_ENV" and not key.startswith("BASH_FUNC_")}
        environment.update({"PATH": f"{fakebin}{os.pathsep}{os.environ.get('PATH', '')}",
                            "AH_TEST_NIX_MARKER": str(marker)})

        def bundle(*arguments: str) -> subprocess.CompletedProcess[str]:
            marker.unlink(missing_ok=True)
            return subprocess.run(["bash", str(BUNDLE_SCRIPT), *arguments], cwd=base, env=environment,
                                  text=True, capture_output=True, timeout=60)

        for arguments in (("appimage", "agent-harbor-fs"), ("deb",), ("deb", "agent-harbor"),
                          ("rpm", "agent-harbor"), ("deb", "all"), ("deb", "agent-harbor-cli")):
            result = bundle(*arguments)
            called = marker.read_text() if marker.exists() else ""
            assert not called, f"bundle-linux-package.sh {' '.join(arguments)} ran nix {called.strip()!r}"
            assert result.returncode == 1, \
                f"bundle-linux-package.sh {' '.join(arguments)} exited {result.returncode}: {result.stderr}"
            assert "agent-harbor-fs" in result.stderr, \
                f"bundle-linux-package.sh {' '.join(arguments)} does not name agent-harbor-fs: {result.stderr!r}"
        # Vacuity guard: the one release bundle still reaches nix, so the
        # refusals above are not a blanket one.
        result = bundle("deb", "agent-harbor-fs")
        called = marker.read_text() if marker.exists() else ""
        assert "bundle --bundler .#toDEB .#agent-harbor-fs" in called, \
            f"bundle-linux-package.sh deb agent-harbor-fs did not reach nix ({result.returncode}): " \
            f"{called!r} {result.stderr!r}"


def collect_takes_only_the_fs_bundles() -> None:
    with tempfile.TemporaryDirectory(prefix="nix-bundler-collect-") as temporary:
        base = Path(temporary)
        image = base / "store" / NIX_APPIMAGE
        image.parent.mkdir()
        image.touch()
        (base / "result-appimage-nix").symlink_to(image)
        for directory, name in (("result-deb-nix", "agent-harbor_1.0_amd64.deb"),
                                ("result-rpm-nix", "agent-harbor-1.0-1.x86_64.rpm"),
                                ("result-deb-agent-harbor-fs-nix", "agent-harbor-fs_1.0_amd64.deb")):
            (base / directory).mkdir()
            (base / directory / name).touch()
        result = subprocess.run(["bash", str(COLLECT_SCRIPT)], cwd=base, text=True, capture_output=True,
                                timeout=60)
        assert result.returncode == 0, f"collect-linux-artifacts.sh exited {result.returncode}: {result.stderr}"
        collected = sorted(path.name for path in (base / "dist").iterdir())
        for name in collected:
            assert not name.lower().endswith(".appimage"), f"collect-linux-artifacts.sh put {name} in dist/"
            assert not re.match(r"agent-harbor-nix[_-]", name), f"collect-linux-artifacts.sh put {name} in dist/"
        assert "agent-harbor-fs-nix_1.0_amd64.deb" in collected, f"vacuity guard: dist/ holds {collected}"


def verify_linux_packages_checks_no_appimage() -> None:
    jobs = workflow_jobs(RELEASE)
    assert "verify-linux-packages" in jobs, sorted(jobs)
    lines = [line for step in jobs["verify-linux-packages"] for line in code_lines(step)]
    for line in lines:
        for token in ("AppImage", "appimage", "verify-appimage.sh"):
            assert token not in line, f"verify-linux-packages: {line.strip()!r} mentions {token}"
    for script in ("verify-deb-install.sh", "verify-rpm-install.sh"):
        assert any(script in line for line in lines), f"vacuity guard: verify-linux-packages runs no {script}"


PUBLISHING = re.compile(r"action-gh-release|github-action-benchmark|\bgh release (?:create|upload)\b"
                        r"|upload-[\w-]*cloudflare|Upload release to public repository")


def oversized_guard_fails_and_moves_nothing() -> None:
    for workflow, job in ((RELEASE, "publish"), (PUBLISH_RELEASE, "publish")):
        jobs = workflow_jobs(workflow)
        assert job in jobs, f"{workflow.name}: no {job} job in {sorted(jobs)}"
        steps = jobs[job]
        guards = [index for index, step in enumerate(steps)
                  if any(re.search(r"find dist\b.*-size \+", line) for line in code_lines(step))]
        assert len(guards) == 1, f"{workflow.name}: expected one 2 GiB step in {job}, found {len(guards)}"
        guard = guards[0]
        publishing = [index for index, step in enumerate(steps)
                      if any(PUBLISHING.search(line) for line in code_lines(step))]
        assert publishing, f"vacuity guard: {workflow.name} {job} has no publishing step"
        assert guard < publishing[0], \
            f"{workflow.name}: the 2 GiB step {step_name(steps[guard])!r} runs after " \
            f"{step_name(steps[publishing[0]])!r}"
        script = run_script(steps[guard])
        assert not re.search(r"(^|[\s;&|(])mv\s", script), \
            f"{workflow.name}: the 2 GiB step {step_name(steps[guard])!r} moves files"
        for size, expected in ((GITHUB_ASSET_LIMIT, 1), (GITHUB_ASSET_LIMIT - 1, 0)):
            with tempfile.TemporaryDirectory(prefix="oversized-guard-") as temporary:
                base = Path(temporary)
                dist = base / "dist"
                dist.mkdir()
                big = dist / f"asset-{size}.bin"
                subprocess.run(["truncate", "-s", str(size), str(big)], check=True)
                small = dist / "small.txt"
                small.write_text("ten bytes\n")
                result = subprocess.run(["bash", "-euo", "pipefail", "-c", script], cwd=base, text=True,
                                        capture_output=True, timeout=60)
                assert result.returncode == expected, \
                    f"{workflow.name}: the 2 GiB step exited {result.returncode} on a {size}-byte asset, " \
                    f"not {expected}: {result.stdout}{result.stderr}"
                if expected:
                    assert big.name in result.stdout + result.stderr, \
                        f"{workflow.name}: the 2 GiB step does not name {big.name}: {result.stdout}"
                assert big.exists() and small.exists(), \
                    f"{workflow.name}: the 2 GiB step changed dist/: {sorted(p.name for p in dist.iterdir())}"


CASES = (
    build_linux_bundles_only_agent_harbor_fs,
    justfile_has_no_retired_recipes,
    bundle_script_refuses_before_nix,
    collect_takes_only_the_fs_bundles,
    verify_linux_packages_checks_no_appimage,
    oversized_guard_fails_and_moves_nothing,
)


def main() -> int:
    for tool in ("bash", "truncate"):
        if shutil.which(tool) is None:
            print(f"FAIL: {tool} is not on PATH")
            return 1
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
    print(f"Nix-bundler release outputs {'FAILED' if failed else 'passed'} ({len(CASES) - failed}/{len(CASES)})")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
