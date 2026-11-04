#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Exercise the real x64 portable selector, Nix wrapper and derivation closures.

The Linux CLI stager's Background Process selection is checked the same way,
for x64 and arm64 (BPP-M2).

An isolated, genuinely committed Git snapshot includes the current working-tree
changes and the exact platform gitlink/checkout. No source revision, Nix command,
derivation, channel-bearing Cargo graph or recipe is mocked. Inspection uses the
production selector's non-building mode; it does not claim release binaries were
compiled or executed. All Git writes are confined to the disposable snapshot.
It is a separate git-init repository, not a product worktree. Its fixture-only
commits use an owned empty hooks directory; product Git hooks are unchanged.
"""

from __future__ import annotations

from contextlib import contextmanager
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import traceback


ROOT = Path(__file__).resolve().parents[1]
BASE_OUTPUTS = ("ah-portable", "ah-fs-snapshots-daemon-portable", "llm-api-proxy-portable")
SELECTOR = "scripts/stage-electron-linux-portable-cli.sh"
SHIM = "scripts/nix-override-shim.sh"
RECIPE = "stage-electron-linux-portable-cli-x64"


class Harness:
    def __init__(self, temporary: Path, log):
        self.snapshot = temporary / "snapshot"
        self.metadata = temporary / "cargo-metadata.json"
        self.fixture_hooks = temporary / "empty-fixture-hooks"
        self.fixture_hooks.mkdir()
        self.log = log
        self.environment = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        self.environment.update({"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull})
        self.environment.pop("AH_BUILD_CHANNEL", None)

    def run(self, command, *, cwd=None, env=None, expected=0):
        self.log.write(f"command: {shlex.join(map(str, command))}\n")
        self.log.flush()
        result = subprocess.run(command, cwd=cwd or self.snapshot, env=env or self.environment,
                                text=True, capture_output=True, timeout=180)
        self.log.write(result.stdout + result.stderr + f"\nexit: {result.returncode}\n")
        self.log.flush()
        if expected is not None and result.returncode != expected:
            raise AssertionError(f"command exited {result.returncode}, expected {expected}; see retained log")
        return result

    def git(self, *arguments):
        return self.run(["git", "-c", "user.name=BPP channel regression",
                         "-c", "user.email=bpp-channel-regression@localhost",
                         # Just may install product hooks in this disposable
                         # repository. Fixture commits deliberately contain bad
                         # locks; the real Nix source guard must reject them,
                         # rather than an unrelated commit hook stopping setup.
                         "-c", f"core.hooksPath={self.fixture_hooks}",
                         "-c", "commit.gpgsign=false", *arguments])

    def commit(self, message):
        self.git("add", "--all", "--force", ".")
        self.git("commit", "--quiet", "--allow-empty", "-m", message)

    def prepare(self):
        self.snapshot.mkdir()
        tracked = self.run(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=ROOT)
        for name in tracked.stdout.split("\0"):
            if not name:
                continue
            source = ROOT / name
            destination = self.snapshot / name
            if source.is_symlink():
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.symlink_to(os.readlink(source))
            elif source.is_file():
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(source, destination)
        self.git("init", "--quiet", "--initial-branch=bpp-channel-regression")
        self.run(["git", "clone", "--quiet", "--shared", "--no-checkout", str(ROOT / "platform"),
                  str(self.snapshot / "platform")])
        revision = json.loads((ROOT / "flake.lock").read_text())["nodes"]["platform"]["locked"]["rev"]
        self.run(["git", "checkout", "--quiet", "--detach", revision], cwd=self.snapshot / "platform")
        self.commit("Snapshot current packaging sources for channel regression")
        assert self.git("rev-parse", "HEAD:platform").stdout.strip() == revision
        self.environment.update({"AH_PLATFORM_DIR": str(self.snapshot / "platform"),
                                 "BASH_ENV": str(self.snapshot / SHIM)})
        metadata = self.run(["cargo", "metadata", "--locked", "--offline", "--format-version", "1", "--all-features"], cwd=ROOT)
        self.metadata.write_text(metadata.stdout)

    def inspect(self, channel=None, *, expected=0):
        environment = self.environment.copy()
        if channel is not None:
            environment["AH_BUILD_CHANNEL"] = channel
        return self.run(["just", RECIPE, "--print-derivations"], env=environment, expected=expected)

    def records(self, output):
        records = {}
        for line in output.splitlines():
            parts = line.split("\t")
            if len(parts) == 2 and parts[0].startswith(BASE_OUTPUTS):
                assert parts[0] not in records, "duplicate selected output"
                assert parts[1].startswith("/nix/store/") and parts[1].endswith(".drv")
                records[parts[0]] = parts[1]
        assert len(records) == 3, "selector must evaluate all three required outputs"
        return records

    def check_closure(self, label, derivation, channel, *, expected=0):
        return self.run([sys.executable, str(ROOT / "tests/nix_package_channel_closure.py"),
                         "--drv", derivation, "--label", label, "--expect", channel,
                         "--cargo-metadata", str(self.metadata)], expected=expected)

    @contextmanager
    def changed(self, name, transform, *, commit=True):
        file = self.snapshot / name
        original = file.read_text()
        altered = transform(original)
        assert altered != original, "negative control did not change its input"
        file.write_text(altered)
        try:
            if commit:
                self.commit(f"Negative control: {name}")
            yield
        finally:
            file.write_text(original)
            if commit:
                self.commit(f"Restore production source: {name}")


def clean_recipe_and_closures(h):
    expanded = h.run(["just", "--dry-run", "build-electron-linux-x64"])
    commands = expanded.stdout + expanded.stderr
    assert commands.count(f"just {RECIPE}") == 1, "installer must invoke the tested portable stage"
    assert commands.index(f"just {RECIPE}") < commands.index("yarn generate-build-info") < commands.index("yarn electron-builder")
    release = h.records(h.inspect("release").stdout)
    assert set(release) == {name + "-release" for name in BASE_OUTPUTS}
    for label, derivation in release.items():
        h.check_closure(label, derivation, "release")
    dev = h.records(h.inspect().stdout)
    assert set(dev) == set(BASE_OUTPUTS)
    assert h.records(h.inspect("dev").stdout) == dev, "default dev selection changed"
    for label, derivation in dev.items():
        h.check_closure(label, derivation, "dev")
    assert not h.git("status", "--porcelain").stdout, "evaluation changed the committed source/lock"


HELPER_STAGER = "scripts/stage-linux-cli-binaries.sh"
HELPER_OUTPUT = "ah-background-portable"


def helper_selection(h, architecture, channel=None):
    """The Background Process output the real Linux CLI stager selects."""
    environment = h.environment.copy()
    if channel is not None:
        environment["AH_BUILD_CHANNEL"] = channel
    output = h.run(["bash", HELPER_STAGER, architecture, "--print-derivation"], env=environment).stdout
    records = [line.split("\t") for line in output.splitlines() if line.startswith(HELPER_OUTPUT)]
    assert len(records) == 1 and len(records[0]) == 2, "the stager must select exactly one helper output"
    attribute, derivation = records[0]
    assert derivation.startswith("/nix/store/") and derivation.endswith(".drv")
    return attribute, derivation


def background_helper_follows_channel(h):
    # BPP-M2: build-cli-linux-{x64,arm64} stage the portable Background Process
    # beside the BPP-M2c CLI outputs, so a release installer must not bundle a
    # dev-channel helper. The closure check reads .drv files only, so the
    # arm64 selection is checked here too, although this host cannot build it.
    for architecture in ("x64", "arm64"):
        attribute, derivation = helper_selection(h, architecture, "release")
        assert attribute == HELPER_OUTPUT + "-release"
        h.check_closure(f"{attribute} ({architecture})", derivation, "release")
        dev_attribute, dev_derivation = helper_selection(h, architecture)
        assert dev_attribute == HELPER_OUTPUT
        assert helper_selection(h, architecture, "dev") == (dev_attribute, dev_derivation), "default dev selection changed"
        h.check_closure(f"{dev_attribute} ({architecture})", dev_derivation, "dev")
    with h.changed(HELPER_STAGER, lambda source: source.replace("channel_suffix=-release", "channel_suffix=", 1)):
        attribute, derivation = helper_selection(h, "x64", "release")
        assert attribute == HELPER_OUTPUT
        failure = h.check_closure(attribute, derivation, "release", expected=1)
        assert "a release output must build it with AH_BUILD_CHANNEL=release" in failure.stdout
    assert not h.git("status", "--porcelain").stdout, "evaluation changed the committed source/lock"


def rejects_old_dev_selection(h):
    with h.changed(SELECTOR, lambda source: source.replace("suffix=-release", "suffix=", 1)):
        selected = h.records(h.inspect("release").stdout)
        assert set(selected) == set(BASE_OUTPUTS)
        for label, derivation in selected.items():
            failure = h.check_closure(label, derivation, "release", expected=1)
            assert "a release output must build it with AH_BUILD_CHANNEL=release" in failure.stdout


def rejects_unwritten_override(h):
    with h.changed(SHIM, lambda source: source.replace('[[ "${AH_BUILD_CHANNEL:-}" == release ]]', 'false', 1)):
        failure = h.inspect("release", expected=None)
        assert failure.returncode != 0
        assert "refuses a source without a committed revision" in failure.stderr


def rejects_dirty_tree(h):
    with h.changed("Cargo.toml", lambda source: source + "\n# BPP dirty-source negative control\n", commit=False):
        failure = h.inspect("release", expected=None)
        assert failure.returncode != 0
        assert "refuses a dirty tree" in failure.stderr
        assert set(h.records(h.inspect().stdout)) == set(BASE_OUTPUTS)


def rejects_missing_revision(h):
    environment = {**h.environment, "AH_BUILD_CHANNEL": "release"}
    for attribute in BASE_OUTPUTS:
        reference = f"path:{h.snapshot}#{attribute}-release.drvPath"
        failure = h.run(["bash", "-euo", "pipefail", "-c", 'nix eval --raw "$1"', "bpp-path-source", reference],
                        env=environment, expected=None)
        assert failure.returncode != 0
        assert "refuses a source without a committed revision" in failure.stderr


def rejects_dirty_platform(h):
    marker = h.snapshot / "platform/bpp-untracked-source-negative-control"
    marker.write_text("uncommitted platform content\n")
    try:
        failure = h.inspect("release", expected=None)
        assert failure.returncode != 0
        assert "Nix platform source identity failed: gitlink, lock, checkout, or clean-tree identity differs" in failure.stderr
    finally:
        marker.unlink()


def rejects_wrong_platform_nar(h):
    def wrong_nar(source):
        lock = json.loads(source)
        lock["nodes"]["platform"]["locked"]["narHash"] = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
        return json.dumps(lock)
    with h.changed("flake.lock", wrong_nar):
        failure = h.inspect("release", expected=None)
        assert failure.returncode != 0
        assert "Nix platform source identity failed: local platform Git NAR or modification time differs from lock" in failure.stderr


def rejects_invalid_channel(h):
    for channel in ("", "invalid-channel"):
        failure = h.inspect(channel, expected=None)
        assert failure.returncode != 0
        assert "Unsupported AH_BUILD_CHANNEL:" in failure.stderr


def main():
    log_root = Path(os.environ.get("AH_TEST_LOG_DIR", ROOT / ".result/test-logs"))
    log_root.mkdir(parents=True, exist_ok=True)
    logs = Path(tempfile.mkdtemp(prefix="electron-linux-release-channels-", dir=log_root))
    cases = (clean_recipe_and_closures, background_helper_follows_channel, rejects_old_dev_selection,
             rejects_unwritten_override,
             rejects_dirty_tree, rejects_missing_revision, rejects_dirty_platform, rejects_wrong_platform_nar,
             rejects_invalid_channel)
    with tempfile.TemporaryDirectory(prefix="bpp-linux-channels-") as temporary:
        try:
            with (logs / "setup.log").open("w") as log:
                h = Harness(Path(temporary), log)
                h.prepare()
        except Exception:
            with (logs / "setup.log").open("a") as log:
                traceback.print_exc(file=log)
            cases = ()
            failed = 1
        else:
            failed = 0
        for case in cases:
            with (logs / f"{case.__name__}.log").open("w") as log:
                h.log = log
                try:
                    case(h)
                except Exception:
                    failed += 1
                    traceback.print_exc(file=log)
                    print(f"FAIL {case.__name__}")
                else:
                    print(f"PASS {case.__name__}")
    if failed:
        for log in sorted(logs.glob("*.log")):
            print(f"{log} ({log.stat().st_size} bytes)")
    print(f"Electron Linux release channels {'FAILED' if failed else 'passed'}; logs: {logs}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
