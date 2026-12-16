#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""AHE-M1 electron_build_contract: Agent Harbor's Electron build is exact and fail-closed.

specs/Agent-Harbor-Electron.md § Build and Release, AHE-AREQ4. The plan's
verification (milestones/2026-12-06-Agent-Harbor-Electron.milestones.org,
AHE-M1): the workflow builds exactly the tag electron/build.toml names,
applies every patch or fails, never runs inside release.yml, and records each
archive's hash. Each of those is checked twice:

* statically, on the files (electron/build.toml, the workflow, every other
  workflow);
* by behaviour, running the real driver (electron/build.py) as a process on
  scratch trees with real git repositories, real patches, real zip files and
  the real filesystem's free space.

Then every check is proved by mutation: each mutation below is applied to a
scratch copy of the files and the contract must fail on it, while the
unmutated copy passes first (the negative control).

The only stand-in is the symbol zipper: Electron's own
`script/zip-symbols.py` needs a finished multi-hour build, so the package
check puts a small script at that path that writes the same four files.
"""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import zipfile

import yaml


ROOT = Path(__file__).resolve().parents[1]
BUILD_TOML = "electron/build.toml"
DRIVER = "electron/build.py"
PATCHES = "electron/patches"
WORKFLOW = ".github/workflows/electron-build.yml"
RELEASE = ".github/workflows/release.yml"
PERSISTENT_LABEL = "ah-electron-build"
# Runner labels of ephemeral or GitHub-hosted machines; the build runs on none
# of them (§ Build executors and CI: "never on ephemeral runner VMs").
EPHEMERAL_LABEL = re.compile(r"^(eph-|garm|tart|ubuntu-|macos-|windows-|github-hosted)", re.IGNORECASE)
# What would compile Electron: the driver, the workflow, or the tools themselves.
BUILD_REFERENCES = re.compile(
    r"electron-build\.yml|electron/build\.py|\bgclient\b|\be build\b|\bninja\b[^\n]*electron|autoninja"
)


class ContractError(AssertionError):
    """The checked tree admits an inexact or fail-open Electron build."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


# --------------------------------------------------------------------------
# Static checks.


def load_workflow(text: str, where: str) -> dict:
    data = yaml.load(text, Loader=yaml.BaseLoader)
    require(isinstance(data, dict), f"{where}: not a mapping")
    return data


def check_build_toml(root: Path) -> dict:
    cfg = tomllib.loads((root / BUILD_TOML).read_text())
    electron = cfg.get("electron", {})
    version = electron.get("version", "")
    require(re.fullmatch(r"\d+\.\d+\.\d+", version) is not None, f"{BUILD_TOML}: version {version!r} is not X.Y.Z")
    require(electron.get("tag") == f"v{version}", f"{BUILD_TOML}: tag {electron.get('tag')!r} is not v{version}")
    require(re.fullmatch(r"[0-9a-f]{40}", electron.get("commit", "")) is not None,
            f"{BUILD_TOML}: commit must be the tag's full 40-hex commit")
    require(isinstance(electron.get("ah_build"), int) and electron["ah_build"] >= 1,
            f"{BUILD_TOML}: ah_build must be an integer >= 1")
    platform = cfg.get("platform", {}).get("darwin-arm64")
    require(platform is not None, f"{BUILD_TOML}: no [platform.darwin-arm64]")
    sdk = platform.get("sdk", {})
    require(re.fullmatch(r"[0-9a-f]{64}", sdk.get("sha256", "")) is not None,
            f"{BUILD_TOML}: the darwin SDK has no sha256")
    require(cfg.get("store", {}).get("prefix") == "electron", f"{BUILD_TOML}: store prefix must be 'electron'")
    floor = cfg.get("executor", {}).get("min_free_gb")
    require(isinstance(floor, int) and floor >= 250, f"{BUILD_TOML}: executor.min_free_gb must be >= 250 (spec)")
    for record in cfg.get("archive", []):
        for entry in record.get("files", []):
            require(re.fullmatch(r"[0-9a-f]{64}", entry.get("sha256", "")) is not None,
                    f"{BUILD_TOML}: archive {record.get('id')} file {entry.get('name')} has no sha256")
    return cfg


def check_workflow(root: Path) -> None:
    text = (root / WORKFLOW).read_text()
    wf = load_workflow(text, WORKFLOW)
    triggers = wf.get("on", {})
    require(isinstance(triggers, dict), f"{WORKFLOW}: 'on' must be a mapping")
    require(set(triggers) <= {"workflow_dispatch", "push"},
            f"{WORKFLOW}: triggers {sorted(triggers)}; only workflow_dispatch and electron-build tags are allowed "
            "(no workflow_call, so release.yml cannot run it)")
    push = triggers.get("push") or {}
    require(set(push) == {"tags"} and push["tags"] == ["electron-build/*"],
            f"{WORKFLOW}: push must trigger on electron-build/* tags only, got {push}")
    inputs = (triggers.get("workflow_dispatch") or {}).get("inputs", {})
    require({"version", "revision"} <= set(inputs), f"{WORKFLOW}: dispatch needs the version and revision inputs")
    jobs = wf.get("jobs", {})
    require(len(jobs) >= 1, f"{WORKFLOW}: no jobs")
    for name, job in jobs.items():
        labels = job.get("runs-on")
        labels = labels if isinstance(labels, list) else [labels]
        require("self-hosted" in labels and PERSISTENT_LABEL in labels,
                f"{WORKFLOW}: job {name} must run on [self-hosted, {PERSISTENT_LABEL}], got {labels}")
        bad = [label for label in labels if EPHEMERAL_LABEL.match(str(label))]
        require(not bad, f"{WORKFLOW}: job {name} names ephemeral runner labels {bad}")
        require("continue-on-error" not in job, f"{WORKFLOW}: job {name} must not continue on error")
        runs = [step.get("run", "") for step in job.get("steps", [])]
        for step in job.get("steps", []):
            require("continue-on-error" not in step, f"{WORKFLOW}: step {step.get('name')} must not continue on error")
        joined = "\n".join(runs)
        order = [joined.find(f"electron/build.py {phase}") for phase in ("check-disk", "all", "publish", "record")]
        require(all(i >= 0 for i in order) and order == sorted(order),
                f"{WORKFLOW}: job {name} must run electron/build.py check-disk, all, publish, record in that order")
        require("--expect-version" in joined, f"{WORKFLOW}: job {name} must pass --expect-version to the driver")
        require("heavy-slot" in joined, f"{WORKFLOW}: job {name} must build through heavy-slot")


def check_release_never_builds(root: Path) -> None:
    for path in sorted((root / ".github/workflows").glob("*.y*ml")):
        if path.name == Path(WORKFLOW).name:
            continue
        match = BUILD_REFERENCES.search(path.read_text())
        require(match is None,
                f"{path.relative_to(root)} references the Electron build ({match.group(0) if match else ''}); "
                "it runs only in electron-build.yml, never inside release.yml or another workflow")
    require((root / RELEASE).is_file(), f"{RELEASE} is missing (the check would pass vacuously)")


# --------------------------------------------------------------------------
# Behaviour checks: the real driver, as a process.


def run_driver(root: Path, *args: str, env: dict | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(root / DRIVER), *args],
        capture_output=True, text=True, env={**os.environ, **(env or {})}, timeout=300,
    )


def git(cwd: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-c", "user.name=ahe", "-c", "user.email=ahe@example.invalid", "-c", "commit.gpgsign=false", *args],
        cwd=cwd, check=True, capture_output=True, text=True,
    ).stdout.strip()


def scratch_config(root: Path, tmp: Path, commit: str, extra: str = "") -> Path:
    """A copy of build.toml whose commit is a scratch repository's commit."""
    text = (root / BUILD_TOML).read_text()
    text = re.sub(r'(?m)^commit = "[0-9a-f]{40}"', f'commit = "{commit}"', text, count=1)
    path = tmp / "build.toml"
    path.write_text(text + extra)
    return path


def make_electron_repo(tmp: Path, version: str) -> tuple[Path, str]:
    """A scratch `src/electron` checkout at a commit, as gclient leaves it."""
    exec_root = tmp / "exec"
    repo = exec_root / "src" / "src" / "electron"
    repo.mkdir(parents=True)
    git(repo, "init", "-q")
    (repo / "ELECTRON_VERSION").write_text(f"{version}\n")
    (repo / "shell.cc").write_text("int main() { return 0; }\n")
    git(repo, "add", ".")
    git(repo, "commit", "-q", "-m", "upstream")
    return exec_root, git(repo, "rev-parse", "HEAD")


def make_patch(repo: Path, edit: str, subject: str) -> str:
    """A real `git format-patch` of one change, then the change undone."""
    base = git(repo, "rev-parse", "HEAD")
    (repo / "shell.cc").write_text(edit)
    git(repo, "commit", "-q", "-am", subject)
    patch = git(repo, "format-patch", "-1", "--stdout", "HEAD")
    git(repo, "reset", "-q", "--hard", base)
    return patch + "\n"


def check_exact_tag(root: Path) -> None:
    cfg = tomllib.loads((root / BUILD_TOML).read_text())
    version = cfg["electron"]["version"]
    commit = cfg["electron"]["commit"]
    plan = run_driver(root, "plan", "--platform", "darwin-arm64", "--expect-version", version)
    require(plan.returncode == 0, f"driver plan failed for its own version: {plan.stderr}")
    require(f"@{commit}" in plan.stdout, "plan does not sync electron at the commit build.toml names")
    require(f"tag v{version}" in plan.stdout, "plan does not name the tag build.toml names")
    with tempfile.TemporaryDirectory() as tmp_name:
        synced = run_driver(root, "sync", "--root", tmp_name, "--dry-run")
        require(synced.returncode == 0, f"sync --dry-run failed: {synced.stderr}")
        require(f'"url": "https://github.com/electron/electron@{commit}"' in synced.stdout,
                "the .gclient sync writes does not pin electron at the commit build.toml names")
        require("gclient sync" in synced.stdout, "sync --dry-run does not show the gclient sync it runs")
    wrong = run_driver(root, "plan", "--platform", "darwin-arm64", "--expect-version", "1.2.3")
    require(wrong.returncode != 0 and "1.2.3" in wrong.stderr,
            "driver accepted a dispatch version other than build.toml's")
    with tempfile.TemporaryDirectory() as tmp_name:
        tmp = Path(tmp_name)
        exec_root, good = make_electron_repo(tmp, version)
        repo = exec_root / "src" / "src" / "electron"
        config = scratch_config(root, tmp, good)
        ok = run_driver(root, "verify-source", "--config", str(config), "--root", str(exec_root))
        require(ok.returncode == 0, f"verify-source refused the commit build.toml names: {ok.stderr}")
        (repo / "shell.cc").write_text("int main() { return 1; }\n")
        git(repo, "commit", "-q", "-am", "moved")
        moved = run_driver(root, "verify-source", "--config", str(config), "--root", str(exec_root))
        require(moved.returncode != 0 and good in moved.stderr,
                "verify-source accepted a checkout at another commit than build.toml's")


def check_every_patch_or_fail(root: Path) -> None:
    cfg = tomllib.loads((root / BUILD_TOML).read_text())
    version = cfg["electron"]["version"]
    with tempfile.TemporaryDirectory() as tmp_name:
        tmp = Path(tmp_name)
        exec_root, base = make_electron_repo(tmp, version)
        repo = exec_root / "src" / "src" / "electron"
        config = scratch_config(root, tmp, base)
        patches = tmp / "patches"
        patches.mkdir()
        (patches / "README.md").write_text("series\n")
        first = make_patch(repo, "int main() { return 2; }\n", "ahe: first")
        (patches / "0001-first.patch").write_text(first)
        git(repo, "checkout", "-q", "-b", "side")
        (repo / "shell.cc").write_text("int main() { return 2; }\n")
        git(repo, "commit", "-q", "-am", "side")
        second = make_patch(repo, "int main() { return 3; }\n", "ahe: second")
        git(repo, "checkout", "-q", "--detach", base)
        (patches / "0002-second.patch").write_text(second)

        applied = run_driver(root, "patch", "--config", str(config), "--root", str(exec_root), "--patches", str(patches))
        require(applied.returncode == 0, f"a clean two-patch series did not apply: {applied.stderr}")
        require(git(repo, "rev-list", "--count", f"{base}..HEAD") == "2", "not every patch was applied")
        require((repo / "shell.cc").read_text() == "int main() { return 3; }\n", "the series' result is wrong")

        # Re-running resets to the commit first: still exactly two patches.
        again = run_driver(root, "patch", "--config", str(config), "--root", str(exec_root), "--patches", str(patches))
        require(again.returncode == 0 and git(repo, "rev-list", "--count", f"{base}..HEAD") == "2",
                "a second patch run did not start from the upstream commit")

        broken = make_patch(repo, "int main() { return 9; }\n", "ahe: conflicting")
        # Its context line names a source the series never produces.
        conflicting = re.sub(r"(?m)^-int main\(\) \{ return \d; \}$", "-int main() { return 7; }", broken)
        require(conflicting != broken, "the conflicting-patch fixture is not a conflict (vacuous)")
        (patches / "0003-broken.patch").write_text(conflicting)
        failed = run_driver(root, "patch", "--config", str(config), "--root", str(exec_root), "--patches", str(patches))
        require(failed.returncode != 0, "a patch that does not apply was skipped and the build went on")
        require("0003-broken.patch" in failed.stderr, "the failure does not name the patch that did not apply")
        require(not (repo / ".git" / "rebase-apply").exists(), "a failed git am was left in progress")
        (patches / "0003-broken.patch").unlink()

        (patches / "0003-misnamed.diff").write_text(first)
        stray = run_driver(root, "patch", "--config", str(config), "--root", str(exec_root), "--patches", str(patches))
        require(stray.returncode != 0 and "0003-misnamed.diff" in stray.stderr,
                "a file in the series that is not a NNNN-*.patch was ignored instead of refused")


def check_patch_set_bumps_build_number(root: Path) -> None:
    cfg = tomllib.loads((root / BUILD_TOML).read_text())
    version = cfg["electron"]["version"]
    n = cfg["electron"]["ah_build"]
    stale = (
        "\n[[archive]]\n"
        f'id = "{version}-ah.{n}"\nplatform = "darwin-arm64"\n'
        f'patch_set = "{"0" * 64}"\nsource_commit = "{cfg["electron"]["commit"]}"\n'
        f'files = [{{ name = "x.zip", sha256 = "{"1" * 64}", size = 1, key = "electron/{version}-ah.{n}/x.zip" }}]\n'
    )
    with tempfile.TemporaryDirectory() as tmp_name:
        config = scratch_config(root, Path(tmp_name), cfg["electron"]["commit"], stale)
        result = run_driver(root, "plan", "--config", str(config), "--platform", "darwin-arm64")
        require(result.returncode != 0 and "ah_build" in result.stderr,
                "a changed patch set kept the build number of an archive built from another one")


def make_out_dir(exec_root: Path, version: str) -> Path:
    out = exec_root / "src" / "src" / "out" / "Release-darwin-arm64"
    out.mkdir(parents=True)
    with zipfile.ZipFile(out / "dist.zip", "w") as dist:
        dist.writestr("version", version)
        dist.writestr("Electron.app/Contents/Info.plist", "<plist/>")
    script = exec_root / "src" / "src" / "electron" / "script"
    script.mkdir(parents=True, exist_ok=True)
    (script / "zip-symbols.py").write_text(
        "import argparse, pathlib\n"
        "p = argparse.ArgumentParser(); p.add_argument('-b'); a = p.parse_args()\n"
        "out = pathlib.Path(a.b)\n"
        "for name in ('symbols.zip', 'dsym.tar.xz', 'dsym-snapshot.zip'):\n"
        "    (out / name).write_bytes(name.encode() * 3)\n"
    )
    return out


def check_records_hashes(root: Path) -> None:
    cfg = tomllib.loads((root / BUILD_TOML).read_text())
    version = cfg["electron"]["version"]
    with tempfile.TemporaryDirectory() as tmp_name:
        tmp = Path(tmp_name)
        exec_root, commit = make_electron_repo(tmp, version)
        config = scratch_config(root, tmp, commit)
        make_out_dir(exec_root, version)
        packaged = run_driver(root, "package", "--config", str(config), "--root", str(exec_root),
                              "--platform", "darwin-arm64")
        require(packaged.returncode == 0, f"package failed: {packaged.stderr}")
        build_id = f"{version}-ah.{cfg['electron']['ah_build']}"
        dist = exec_root / "dist" / build_id / "darwin-arm64"
        archive = dist / f"electron-v{version}-darwin-arm64.zip"
        require(archive.is_file(), f"package did not write the dist archive in upstream's name ({archive.name})")
        names = sorted(p.name for p in dist.iterdir())
        expected = sorted([
            archive.name, f"electron-v{version}-darwin-arm64-symbols.zip",
            f"electron-v{version}-darwin-arm64-dsym.tar.xz",
            f"electron-v{version}-darwin-arm64-dsym-snapshot.zip", "SHA256SUMS", "record.toml",
        ])
        require(names == expected, f"package wrote {names}, expected {expected}")
        sums = {}
        for line in (dist / "SHA256SUMS").read_text().splitlines():
            digest, name = line.split("  ", 1)
            sums[name] = digest
        require(len(sums) == 4, f"SHA256SUMS lists {len(sums)} files, expected 4")
        for name, digest in sums.items():
            real = hashlib.sha256((dist / name).read_bytes()).hexdigest()
            require(digest == real, f"SHA256SUMS records {digest} for {name}; the file's SHA-256 is {real}")

        before = config.read_text()
        recorded = run_driver(root, "record", "--config", str(config), "--root", str(exec_root),
                              "--platform", "darwin-arm64")
        require(recorded.returncode == 0, f"record failed: {recorded.stderr}")
        after = tomllib.loads(config.read_text())
        records = [r for r in after.get("archive", []) if r["id"] == build_id and r["platform"] == "darwin-arm64"]
        require(len(records) == 1, f"build.toml has {len(records)} records for {build_id}, expected 1")
        files = {f["name"]: f for f in records[0]["files"]}
        require(set(files) == set(sums), "the recorded files are not the packaged ones")
        for name, entry in files.items():
            require(entry["sha256"] == sums[name], f"build.toml records another hash for {name}")
            require(entry["key"] == f"electron/{build_id}/{name}", f"{name}: store key {entry['key']}")
        require(records[0]["source_commit"] == commit, "the record does not name the source commit")

        # A second record of the same build is idempotent; another hash is refused.
        again = run_driver(root, "record", "--config", str(config), "--root", str(exec_root), "--platform", "darwin-arm64")
        require(again.returncode == 0 and config.read_text().count("[[archive]]") == before.count("[[archive]]") + 1,
                "recording the same build twice duplicated its record")
        # A rebuild under the same id whose dist.zip has other bytes.
        rebuilt = exec_root / "src" / "src" / "out" / "Release-darwin-arm64" / "dist.zip"
        with zipfile.ZipFile(rebuilt, "a") as dist_zip:
            dist_zip.writestr("rebuilt", "other bytes")
        repackaged = run_driver(root, "package", "--config", str(config), "--root", str(exec_root),
                                "--platform", "darwin-arm64")
        require(repackaged.returncode == 0, f"package of the rebuild failed: {repackaged.stderr}")
        require(hashlib.sha256(archive.read_bytes()).hexdigest() != sums[archive.name],
                "the rebuild fixture did not change the archive (vacuous)")
        conflict = run_driver(root, "record", "--config", str(config), "--root", str(exec_root), "--platform", "darwin-arm64")
        require(conflict.returncode != 0 and "immutable" in conflict.stderr,
                "a rebuilt archive with another hash replaced the recorded one under the same build id")
        require(config.read_text().count("[[archive]]") == before.count("[[archive]]") + 1,
                "the refused record still changed build.toml")

        wrong_version = exec_root / "src" / "src" / "out" / "Release-darwin-arm64" / "dist.zip"
        with zipfile.ZipFile(wrong_version, "w") as dist_zip:
            dist_zip.writestr("version", "1.2.3")
        shutil.rmtree(exec_root / "dist")
        mismatch = run_driver(root, "package", "--config", str(config), "--root", str(exec_root), "--platform", "darwin-arm64")
        require(mismatch.returncode != 0 and "1.2.3" in mismatch.stderr,
                "package accepted a dist.zip whose version is not build.toml's")


def check_disk_floor(root: Path) -> None:
    with tempfile.TemporaryDirectory() as tmp_name:
        tmp = Path(tmp_name)
        free_gb = shutil.disk_usage(tmp).free // 10**9
        refused = run_driver(root, "check-disk", "--root", str(tmp), "--min-free-gb", str(free_gb + 1000))
        require(refused.returncode != 0 and "free" in refused.stderr,
                "check-disk let a build start below its free-disk floor")
        allowed = run_driver(root, "check-disk", "--root", str(tmp), "--min-free-gb", "0")
        require(allowed.returncode == 0, f"check-disk refused with a zero floor: {allowed.stderr}")
        default = run_driver(root, "check-disk", "--root", str(tmp), "--dry-run")
        require(default.returncode == 0 and "250" in default.stdout,
                "check-disk does not take its floor from build.toml (executor.min_free_gb)")


CHECKS = (
    ("build.toml", lambda root: check_build_toml(root)),
    ("workflow", check_workflow),
    ("release never builds", check_release_never_builds),
    ("exact tag", check_exact_tag),
    ("every patch or fail", check_every_patch_or_fail),
    ("patch set bumps build number", check_patch_set_bumps_build_number),
    ("records hashes", check_records_hashes),
    ("disk floor", check_disk_floor),
)


def validate(root: Path) -> int:
    for name, check in CHECKS:
        try:
            check(root)
        except FileNotFoundError as error:
            raise ContractError(f"{name}: missing {error.filename}") from error
        except (KeyError, subprocess.CalledProcessError) as error:
            raise ContractError(f"{name}: {error!r}") from error
    return len(CHECKS)


# --------------------------------------------------------------------------
# Mutations: each must turn the contract red.

# name -> (file, old, new). `old` must occur exactly once in the file.
MUTATIONS: dict[str, tuple[str, str, str]] = {
    "toml-tag-drifts": (BUILD_TOML, 'tag = "v44.12.1"', 'tag = "v44.12.0"'),
    "toml-floor-lowered": (BUILD_TOML, "min_free_gb = 250", "min_free_gb = 100"),
    "workflow-callable-from-release": (WORKFLOW, "\non:\n", "\non:\n  workflow_call:\n"),
    "workflow-on-branch-push": (WORKFLOW, "    tags:\n      - 'electron-build/*'\n",
                                "    branches:\n      - agents\n    tags:\n      - 'electron-build/*'\n"),
    "workflow-ephemeral-runner": (WORKFLOW, "runs-on: [self-hosted, macOS, ARM64, ah-electron-build]",
                                  "runs-on: [self-hosted, macOS, ARM64, ah-electron-build, eph-macos]"),
    "workflow-shared-runner": (WORKFLOW, "runs-on: [self-hosted, macOS, ARM64, ah-electron-build]",
                               "runs-on: [self-hosted, nix-darwin, aarch64-darwin]"),
    "workflow-skips-disk-check": (WORKFLOW, "electron/build.py check-disk", "electron/build.py plan"),
    "workflow-drops-expected-version": (WORKFLOW, '--expect-version "$VERSION"', ""),
    "workflow-build-fails-open": (WORKFLOW, "    timeout-minutes: 1440\n",
                                  "    timeout-minutes: 1440\n    continue-on-error: true\n"),
    "release-runs-the-build": (RELEASE, "jobs:\n", "jobs:\n  electron:\n    uses: ./.github/workflows/electron-build.yml\n"),
    "driver-ignores-expected-version": (DRIVER, "if expect_version is not None and expect_version != version:",
                                        "if False:"),
    "driver-syncs-the-tag-name": (DRIVER, 'url = f"{SOURCE_URL}@{commit}"', 'url = f"{SOURCE_URL}@refs/heads/main"'),
    "driver-skips-source-check": (DRIVER, "    if head != commit:\n", "    if False:\n"),
    "driver-skips-failed-patch": (DRIVER, "\n            raise BuildError(f\"{patch.name} does not apply",
                                  "\n            continue\n            raise BuildError(f\"{patch.name} does not apply"),
    "driver-ignores-misnamed-patch": (DRIVER, "\n            raise BuildError(\n                f\"{path.name}: not a series patch",
                                      "\n            continue\n            raise BuildError(\n                f\"{path.name}: not a series patch"),
    "driver-patch-set-not-checked": (DRIVER, "        if record.get(\"patch_set\") != patch_set:", "        if False:"),
    "driver-hashes-wrong-file": (DRIVER, "digest = sha256_file(target)", "digest = sha256_file(source.parent / 'dist.zip')"),
    "driver-record-overwrites": (DRIVER, "            if existing != fresh:", "            if False:"),
    "driver-skips-version-check": (DRIVER, "    if built_version != version:", "    if False:"),
    "driver-disk-check-inverted": (DRIVER, "    if free < floor:", "    if free > floor:"),
}


def mutation_suite(root: Path, only: str | None = None) -> int:
    files = [BUILD_TOML, DRIVER, WORKFLOW]
    files += [str(p.relative_to(root)) for p in sorted((root / ".github/workflows").glob("*.y*ml"))]
    files += [str(p.relative_to(root)) for p in sorted((root / PATCHES).iterdir())]
    with tempfile.TemporaryDirectory() as tmp_name:
        base = Path(tmp_name) / "base"
        for rel in dict.fromkeys(files):
            (base / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(root / rel, base / rel)
        validate(base)  # negative control: the unmutated copy passes.
        selected = {only: MUTATIONS[only]} if only else MUTATIONS
        for name, (rel, old, new) in selected.items():
            tree = Path(tmp_name) / name
            shutil.copytree(base, tree)
            text = (tree / rel).read_text()
            count = text.count(old)
            if count != 1:
                raise ContractError(f"mutation {name}: {old!r} occurs {count} times in {rel}, expected once")
            (tree / rel).write_text(text.replace(old, new))
            try:
                validate(tree)
            except ContractError as error:
                if only:
                    print(f"mutation {name} rejected: {error}")
                shutil.rmtree(tree)
                continue
            raise ContractError(f"mutation {name} was not rejected: the contract does not discriminate it")
    return len(selected)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--no-mutations", action="store_true", help="run the contract only")
    parser.add_argument("--only", help="run one mutation and print the contract's message")
    args = parser.parse_args()
    try:
        if args.only:
            mutation_suite(args.root, args.only)
            return 0
        checks = validate(args.root)
        print(f"ok: electron_build_contract, {checks} checks")
        if not args.no_mutations:
            mutations = mutation_suite(args.root)
            print(f"ok: {mutations} mutations rejected")
    except ContractError as error:
        print(f"electron_build_contract: FAIL: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
