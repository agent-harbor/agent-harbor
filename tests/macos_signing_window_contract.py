#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The Developer ID key's time on the runner, and what a dry run keeps.

specs/Packaging.md, "What a dry run may write" and "The macOS signing window".
Checked against release.yml, and by running its two shell scripts:

1. Between "Prepare signing credentials" and "Remove the signing credentials"
   only the app and the DMG are signed, by the tool resolved before, and no
   package manager, `just` recipe or nix command runs. The step before and the
   step after check that no credential is on the runner.
2. Only "Notarize" gets the notarization key, and it never runs in a dry run.
3. In a dry run that signs, no job uploads a signed file: the macOS and
   Windows jobs upload the record instead, kept for a day. Unsigned and ad
   hoc signed files are kept for three days. A release tag uploads as before.
4. scripts/check-no-macos-signing-key.sh fails on each credential, and
   scripts/record-and-remove-signed-macos-files.sh deletes the signed files
   also when the record cannot be written, and refuses names that would reach
   other files.
5. The fleet name gate fails when a job succeeded and its artifact is gone,
   except for the signed files a dry run does not keep.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import traceback
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import yaml  # noqa: E402
from release_linux_arm64_skip_contract import RELEASE, ROOT, holds, jobs, release_context  # noqa: E402

CHECK = ROOT / "scripts/check-no-macos-signing-key.sh"
RECORD = ROOT / "scripts/record-and-remove-signed-macos-files.sh"
RECORD_WINDOWS = ROOT / "scripts/record-and-remove-signed-windows-files.ps1"
PREPARE, REMOVE = "Prepare signing credentials", "Remove the signing credentials"
RUNS_OTHER_CODE = re.compile(r"(?<![-\w])(nix|just|yarn|npm|npx|pnpm|node|cargo|python3?|pip|brew|bash|sh|source|eval|curl)\b"
                             r"|(?:^|[\s\"(;&|])\.{1,2}/|\bscripts/|^\s*\. ", re.MULTILINE)
DRY_RUN = {"inputs.dry_run": "true", "github.ref": "refs/heads/agents", "github.event_name": "workflow_dispatch"}


def code(step: dict) -> str:
    """A step's script without comment lines and echoed messages; an echo that runs a command stays."""
    return "\n".join(line for line in step.get("run", "").splitlines()
                     if not re.match(r"\s*#", line) and not (re.match(r"\s*echo\b", line) and not re.search(r"\$\(|`", line)))


def workflow_env() -> dict:
    return yaml.load(RELEASE.read_text(), Loader=yaml.BaseLoader).get("env") or {}


def macos_steps() -> list[dict]:
    return jobs()["build-macos"]["steps"]


def the_key_is_there_only_while_signing() -> None:
    steps = macos_steps()
    names = [s.get("name", "") for s in steps]
    first, last = names.index(PREPARE), names.index(REMOVE)
    assert names[first + 1:last] == ["Sign App Bundle", "Create DMG"], f"the window holds {names[first + 1:last]}"
    for step in steps[first + 1:last]:
        script = code(step)
        found = RUNS_OTHER_CODE.search(script)
        assert not found, f"{step['name']!r} runs {found.group(0)!r} while the key is on the runner"
        assert '"$RCODESIGN" sign' in script, f"{step['name']!r} does not use the tool resolved before"
        assert "if" not in step, f"{step['name']!r} is conditional"
    assert names.index("Build Electron App") < names.index("Resolve the signing tool") < first
    for index, condition in ((first - 1, None), (last + 1, "always()")):
        assert steps[index].get("run") == "./scripts/check-no-macos-signing-key.sh", f"{names[index]!r} checks no key"
        assert steps[index].get("if") == condition and "continue-on-error" not in steps[index]
    assert steps[last]["uses"] == "./.github/actions/macos-signing-cleanup"
    assert steps[last].get("if") == "always()", "after a signing failure other steps run with the key present"
    resolve = steps[names.index("Resolve the signing tool")]["run"]
    assert '--profile "$AH_NIX_JOB_GC_ROOTS_DIR/' in resolve, "garbage collection can take the signing tool"
    final = steps[names.index("Clean Up Credentials")]
    assert final["uses"] == "./.github/actions/macos-signing-cleanup" and final["if"] == "always()"
    # Every location is the job's own: two jobs may share a home directory.
    prepared = steps[first]["with"]["profile-dir"]
    assert prepared == "${{ runner.temp }}/signing-profiles", prepared
    assert steps[last]["with"]["profile-dir"] == final["with"]["profile-dir"] == prepared
    assert final["with"]["notary-key-path"] == "${{ runner.temp }}/notary/AuthKey.p8"
    holders = [s.get("name") for s in steps if "PROD_MACOS_" in str(s)]
    assert holders == [PREPARE], f"the certificate also reaches {holders}"
    shared = str({k: v for k, v in jobs()["build-macos"].items() if k != "steps"}) + str(workflow_env())
    assert "secrets.PROD_MACOS_" not in shared and "secrets.NOTARY_API_KEY " not in shared, "a key reaches every step"


def only_notarize_gets_the_notarization_key() -> None:
    holders = [s for s in macos_steps() if re.search(r"secrets\.NOTARY_API_KEY\b", str(s))]
    assert [s.get("name") for s in holders] == ["Notarize"], [s.get("name") for s in holders]
    condition = holders[0]["if"]
    assert not holds(condition, release_context("", {}) | DRY_RUN), "a dry run notarizes"
    assert holds(condition, release_context("", {})), "a release does not notarize"
    script = holders[0]["run"]
    assert "trap 'rm -rf \"${KEY_DIR:?}\"' EXIT" in script, "the key file outlives the step"
    assert 'KEY_DIR="$RUNNER_TEMP/notary"' in script and '> "$KEY_DIR/AuthKey.p8"' in script, "the cleanup misses the key"


def uploads(job: str, context: dict[str, str]) -> set[str]:
    return {s["with"]["name"] for s in jobs()[job]["steps"]
            if s.get("uses", "").startswith("actions/upload-artifact@") and holds(s.get("if", "always()"), context)}


def upload_paths(job: str) -> dict[str, str]:
    steps = [s["with"] for s in jobs()[job]["steps"] if s.get("uses", "").startswith("actions/upload-artifact@")]
    paths = {s["name"]: s["path"] for s in steps}
    assert len(paths) == len(steps), f"{job} uploads two artifacts under one name"
    return paths


def a_dry_run_keeps_no_signed_file() -> None:
    log = "macos-first-launch-unified-log"
    dry, release = release_context("", {}) | DRY_RUN, release_context("", {})
    assert uploads("build-macos", dry) == {log, "macos-cli-tarball", "macos-signing-record"}
    assert uploads("build-macos", release) == {log, "macos-cli-tarball", "macos-dmg"}
    # What each artifact holds, so that none takes a signed file along.
    paths = upload_paths("build-macos")
    assert paths["macos-cli-tarball"] == "ah-macos-*.tar.gz" and paths["macos-signing-record"] == "macos-signing-record/"
    assert not re.search(r"dmg|\.app|electron-app|\*", paths[log]), paths[log]
    for arch in ("x64", "arm64"):
        assert upload_paths(f"build-windows-{arch}") == {
            f"windows-{arch}-signing-record": "windows-signing-record/", f"electron-windows-{arch}": "dist/*"}
        step = next(s for s in jobs()[f"build-windows-{arch}"]["steps"]
                    if s.get("name") == "Keep only a record of the signed files (dry run)")
        assert step["if"] == "${{ always() && inputs.dry_run && steps.signing-gate.outputs.sign == 'true' }}"
        assert step["run"].strip().endswith("record-and-remove-signed-windows-files.ps1 -Record windows-signing-record")
        job, signs = f"build-windows-{arch}", {"steps.signing-gate.outputs.sign": "true"}
        unsigned = {"steps.signing-gate.outputs.sign": "false"}
        assert uploads(job, dry | signs) == {f"windows-{arch}-signing-record"}
        for context in (dry | unsigned, release | signs, release | unsigned):
            assert uploads(job, context) == {f"electron-windows-{arch}"}
        names = [s.get("name", "") for s in jobs()[job]["steps"]]
        assert names.index("Verify the installers and the binaries inside them are signed") \
            < names.index("Keep only a record of the signed files (dry run)")
    names = [s.get("name", "") for s in macos_steps()]
    record = names.index("Keep only a record of the signed files (dry run)")
    assert names.index("Verify Signatures (dry-run, skip notarization)") < record
    assert macos_steps()[record]["run"] == "./scripts/record-and-remove-signed-macos-files.sh macos-signing-record"
    removed = re.search(r"^\$signed = @\((.*)\)$", RECORD_WINDOWS.read_text(), re.MULTILINE)
    assert removed and removed.group(1) == '"dist", "electron-app/release"', "a signed Windows file stays"
    assert macos_steps()[record]["if"] == "${{ always() && inputs.dry_run }}", "a failed dry run keeps its signed files"
    for job in ("build-macos", "build-windows-x64", "build-windows-arm64"):
        for step in jobs()[job]["steps"]:
            name = (step.get("with") or {}).get("name", "")
            if step.get("uses", "").startswith("actions/upload-artifact@") and name not in (log, "macos-dmg"):
                days = "1" if name.endswith("-signing-record") else "${{ inputs.dry_run && 3 || 7 }}"
                assert step["with"]["retention-days"] == days, name
                # always() and failure() would upload what an earlier check refused.
                assert name.endswith("-signing-record") or not re.search(
                    r"always|failure|cancelled", step.get("if", "")), f"{name} is uploaded after a failed step"
    staging = jobs()["stage-windows-dry-run"]["if"]
    asked = release_context("", {}) | DRY_RUN | {"inputs.stage_windows_feed": "true"}
    assert holds(staging, asked | {"needs.build-windows-x64.outputs.signed": ""})
    assert not holds(staging, asked | {"needs.build-windows-x64.outputs.signed": "true"}), "signed files are staged"


def the_key_check_finds_each_credential() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        home, temp = Path(tmp, "home"), Path(tmp, "temp")
        temp.mkdir()
        profiles = temp / "signing-profiles"
        env = dict(os.environ, HOME=str(home), RUNNER_TEMP=str(temp))

        def run() -> int:
            return subprocess.run([str(CHECK)], env=env, capture_output=True, timeout=30).returncode

        assert run() == 0, "the check fails on a clean runner"
        for path in (temp / "codesign/cert-and-key.pem", temp / "notary/AuthKey.p8", home / "private_keys/AuthKey.p8",
                     profiles / "AgentHarbor.provisionprofile", profiles / "AgentHarborFS.provisionprofile"):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("x")
            assert run() == 1, f"the check misses {path.name}"
            path.unlink()
            if path.parent.name == "codesign":
                path.parent.rmdir()
        assert run() == 0


def the_record_replaces_the_signed_files() -> None:
    def case(dmg: str, version: str, record_is_a_file: bool = False) -> tuple[int, Path]:
        work = Path(tempfile.mkdtemp(prefix="signing-record-"))
        tool = work / "codesign"
        tool.write_text("#!/bin/sh\necho Authority=Test\n")
        tool.chmod(0o755)
        (work / "AgentHarbor-0.0.0-dev-arm64.dmg").write_bytes(b"dmg")
        app = work / "electron-app/release/0.0.0-dev/mac-arm64/Agent Harbor.app"
        app.mkdir(parents=True)
        (app.parent / "keep").write_text("x")
        if record_is_a_file:
            (work / "record").write_text("x")
        env = dict(os.environ, DMG_FILENAME=dmg, MAC_VERSION=version, SIGNATURES="success", FLEET_NAMES="success",
                   AH_MACOS_CODESIGN_BIN=str(tool))
        done = subprocess.run([str(RECORD), "record"], cwd=work, env=env, capture_output=True, timeout=30)
        return done.returncode, work

    left = ("AgentHarbor-0.0.0-dev-arm64.dmg", "electron-app/release/0.0.0-dev/mac-arm64/Agent Harbor.app")
    code_, work = case(left[0], "0.0.0-dev")
    assert code_ == 0 and not any((work / p).exists() for p in left), "the signed files stay"
    assert (work / "electron-app/release/0.0.0-dev/mac-arm64/keep").exists(), "more than the app was deleted"
    assert left[0] in (work / "record/SHA256SUMS").read_text()
    text = (work / "record/verification.txt").read_text()
    assert "signature check: success" in text and text.count("Authority=Test") == 2, text
    code_, work = case(left[0], "0.0.0-dev", record_is_a_file=True)
    assert code_ != 0 and not any((work / p).exists() for p in left), "a failed record keeps the signed files"
    code_, work = case(left[0], "1.2.3+build.4")
    assert code_ == 0 and not (work / left[0]).exists(), "build metadata in the version keeps the signed files"
    code_, _ = case("", "")
    assert code_ == 0, "a job that failed before signing fails here too"
    for dmg, version in (("../AgentHarbor-1.dmg", "0.0.0-dev"), (left[0], "../../x"), ("*", "0.0.0-dev")):
        code_, work = case(dmg, version)
        assert code_ != 0 and all((work / p).exists() for p in left), f"{dmg!r} {version!r} was accepted"


def the_gate_fails_when_a_built_artifact_is_gone() -> None:
    """Runs the gate's own script, with the scanner's command replaced by one that prints its arguments."""
    gate = jobs()["release-fleet-names-gate"]
    step = next(s for s in gate["steps"] if "check-release-fleet-names" in s.get("run", ""))
    names = re.search(r"for name in ([a-z0-9_ -]+); do", step["run"]).group(1).split()

    def run(absent: str = "", **env: str) -> int:
        with tempfile.TemporaryDirectory() as tmp:
            for name in names:
                if name != absent:
                    Path(tmp, "all-artifacts", name).mkdir(parents=True)
            Path(tmp, "bin").mkdir()
            nix = Path(tmp, "bin/nix")
            nix.write_text("#!/bin/sh\nexit 0\n")
            nix.chmod(0o755)
            values = {k: "success" for k in step["env"]} | {"DRY_RUN": "false", "WINDOWS_X64_SIGNED": "",
                                                               "WINDOWS_ARM64_SIGNED": ""} | env
            return subprocess.run(["bash", "-eo", "pipefail", "-c", step["run"]], cwd=tmp, capture_output=True, timeout=30,
                                  env=dict(os.environ, PATH=f"{tmp}/bin:{os.environ['PATH']}", **values)).returncode

    assert run() == 0, "the gate fails with every artifact there"
    for name in names:
        assert run(name) != 0, f"a release passes with {name} gone"
        want = 0 if name == "macos-dmg" else 1
        assert (run(name, DRY_RUN="true") != 0) == bool(want), f"dry run, {name} gone"
    for arch in ("x64", "arm64"):
        signed = {f"WINDOWS_{arch.upper()}_SIGNED": "true"}
        assert run(f"electron-windows-{arch}", DRY_RUN="true", **signed) == 0, "a signed dry run fails the gate"
        assert run(f"electron-windows-{arch}", **signed) != 0
    assert run("electron-windows-arm64", WINDOWS_ARM64="failure") == 0, "the best-effort arm64 build blocks the release"


def main() -> int:
    failed = 0
    for case in (the_key_is_there_only_while_signing, only_notarize_gets_the_notarization_key,
                 a_dry_run_keeps_no_signed_file, the_key_check_finds_each_credential,
                 the_record_replaces_the_signed_files, the_gate_fails_when_a_built_artifact_is_gone):
        try:
            case()
        except Exception:
            failed += 1
            traceback.print_exc()
            print(f"FAIL {case.__name__}")
        else:
            print(f"PASS {case.__name__}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
