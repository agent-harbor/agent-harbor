#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The fleet-pin signing workflow does what PKG-AREQ9 says (BPP-M4 (a)).

specs/Packaging.md PKG-AREQ9 (operator decisions of 2026-11-22; its fleet
store approved 2026-11-23; its tag trigger decided 2026-11-24) and PKG-AREQ8
items 1, 9 and 12 specify a workflow, .github/workflows/fleet-pin-sign-macos.yml,
started by a dispatch or by pushing a tag `fleet-sign/<sha>`, that signs a
pinned revision's app and standalone `ah` with the Developer ID, notarizes
them, and publishes two zips and SHA256SUMS to the fleet store. It can only
run on a macOS runner with the signing secrets, so this file checks what can
be checked anywhere:

* `WorkflowContractTests` read the workflow (and release.yml) as YAML: the
  two triggers (a dispatch with one required input, and only tags
  `fleet-sign/*`), the per-revision concurrency group shared by both, the
  revision step's behaviour (it is run with bash for dispatches and tag
  pushes: a tag must name its own commit in full, and nothing but a full SHA
  reaches $GITHUB_ENV), the refusal of a revision that is not on `agents`
  before the store is read or a credential prepared, the Actions artifact off
  by default and never for a tag, the
  runner labels, exactly the secrets item 3 names, the step order (ah signed
  before the app, the record before the app's seal, notarization, stapling,
  verification, SHA256SUMS, the zips uploaded before SHA256SUMS), the
  credentials under RUNNER_TEMP and removed `if: always()`, and that
  release.yml's `build-macos` prepares and removes its credentials through the
  same composite actions instead of a copy. Each check is then re-run on
  mutated copies of the workflow, every one of which must be rejected, so the
  checks cannot pass vacuously.
* `HelperTests` run the decisions of scripts/fleet_sign_macos.py: the
  revision check, the store plan (sign, or only re-verify), the summary the
  pin is copied from, the profile-expiry warning and refusal, the identity
  check, the `ah` wrapper rewrite, the signing order, the component check,
  the same-build record, the notary status and the checksums.
* `RevisionOnAgentsTests` run the helper's `check-on-branch` against real
  git repositories (a bare origin with an `agents` branch and another
  branch): a commit of `agents`' history is accepted, a commit only on another
  branch and an unknown commit are refused, the token never reaches argv.
* `FleetStoreTests` run scripts/fleet-store.sh against a stub rclone.

Why fakes are used (each mock must be justified, shared agent instructions):

* rclone is a stub that records its arguments and environment. The real
  store is reachable only over NetBird with a write key that does not exist
  yet (BPP-M4 (h)), and what is under test is which keys the script writes,
  in which order, and that it refuses to run without the key.
* Provisioning profiles are plain property lists. A real profile is a CMS
  envelope signed by Apple that only macOS's `security cms -D` opens; the
  code under test reads the property list inside it, which the fixtures are.
* Mach-O files for the signing order are files that start with the Mach-O
  magic number, because that is all the order logic reads. The same-build
  record uses the synthetic signed Mach-O of scripts/test_assemble_macos_app.py,
  whose cdhash parser it shares (justified there).
* `security find-identity` and `notarytool` output are recorded text in the
  formats those tools print.

What needs a Mac and the secrets — the build, rcodesign, notarytool,
stapler, codesign/spctl verification and the upload itself — is checked by
the first dispatched run ("fleet signing job run on agents", BPP-M4
Verification).

Run: `just test-macos-fleet-signing-contract`.
"""

from __future__ import annotations

import copy
import datetime as dt
import hashlib
import importlib.util
import os
import plistlib
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/fleet-pin-sign-macos.yml"
RELEASE = ROOT / ".github/workflows/release.yml"
HELPER = ROOT / "scripts/fleet_sign_macos.py"
STORE_SCRIPT = ROOT / "scripts/fleet-store.sh"
CREDENTIALS_ACTION = "./.github/actions/macos-signing-credentials"
CLEANUP_ACTION = "./.github/actions/macos-signing-cleanup"

REVISION = "0123456789abcdef0123456789abcdef01234567"
OTHER_REVISION = "89abcdef0123456789abcdef0123456789abcdef"
# PKG-AREQ9 item 2 (operator decision D1 (b), 2026-11-24): a push runs the
# workflow only for these tags, and a dispatch and a tag for one revision
# share one concurrency group.
TAG_PATTERN = "fleet-sign/*"
CONCURRENCY_GROUP = "fleet-pin-sign-macos-${{ inputs.revision && format('fleet-sign/{0}', inputs.revision) || github.ref_name }}"
REV12 = REVISION[:12]

# PKG-AREQ9 item 3, by name.
SIGNING_SECRETS = {
    "PROD_MACOS_CERTIFICATE",
    "PROD_MACOS_CERTIFICATE_PWD",
    "PROD_MACOS_SIGNING_IDENTITY",
    "APPLE_TEAM_ID",
    "PROVISION_PROFILE_APP",
    "PROVISION_PROFILE_EXTENSION",
    "NOTARY_API_KEY",
    "NOTARY_API_KEY_ID",
    "NOTARY_API_ISSUER_ID",
}
STORE_SECRETS = {"FLEET_S3_ACCESS_KEY_ID", "FLEET_S3_SECRET_ACCESS_KEY"}
# What build-macos reads besides signing (the submodule token and the Nix
# cache); item 1 allows the secrets build-macos already uses.
INFRASTRUCTURE_SECRETS = {"CI_TOKEN_PROVIDER_APP_ID", "CI_TOKEN_PROVIDER_PRIVATE_KEY", "ATTIC_PULL_TOKEN"}

# The first step while the workflow is paused: it fails every run.
PAUSE_STEP = "Refuse to run while fleet pin signing is paused"

# The steps whose relative order PKG-AREQ9 items 2 to 7 fix.
ORDERED_STEPS = [
    "Refuse a revision that is not a full commit SHA",
    "Check out the revision to sign",
    "Refuse a revision that is not on agents",
    "Read the fleet store",
    "Prepare signing credentials",
    "Check the signing identity",
    "Check provisioning profile expiry",
    "Build the FSKit extension at the revision",
    "Build the app, ah and the AI agents at the revision",
    "Sign the standalone ah",
    "Sign the app",
    "Notarize and staple",
    "Verify the signed app and ah",
    "Package the app and write SHA256SUMS",
    "Summarize",
    "Upload the signed set as an Actions artifact",
    "Publish to the fleet store",
    "Clean Up Credentials",
]
SIGN_ONLY_STEPS = ORDERED_STEPS[
    ORDERED_STEPS.index("Prepare signing credentials") : ORDERED_STEPS.index("Publish to the fleet store")
]


def load_helper():
    spec = importlib.util.spec_from_file_location("fleet_sign_macos", HELPER)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    sys.modules["fleet_sign_macos"] = module
    spec.loader.exec_module(module)
    return module


fsm = load_helper()


def load_workflow(text: str) -> dict:
    # BaseLoader keeps `on:` a string key and every scalar a string.
    return yaml.load(text, Loader=yaml.BaseLoader)


def secrets_in(text: str) -> set[str]:
    return set(re.findall(r"secrets\.([A-Z0-9_]+)", text))


def steps_of(workflow: dict) -> list[dict]:
    return workflow["jobs"]["sign"]["steps"]


def step(steps: list[dict], name: str) -> dict:
    found = [s for s in steps if s.get("name") == name]
    if len(found) != 1:
        raise AssertionError(f"expected one step named {name!r}, found {len(found)}")
    return found[0]


def run_revision_step(script: str, event: str, *, ref: str = "", sha: str = "", input_revision: str = "") -> tuple[int, str, str]:
    """Run the workflow's first step as the runner does (`bash -e -o pipefail`).

    Returns its exit code, its output and what it appended to $GITHUB_ENV.
    The runner's environment is reproduced by the variables the step reads:
    GITHUB_EVENT_NAME, GITHUB_REF and GITHUB_SHA (set by the runner for every
    job) and INPUT_REVISION (the step's `env:`, empty for a push).
    """
    with tempfile.TemporaryDirectory(prefix="fleet-revision-step-") as tmp:
        script_path = Path(tmp) / "step.sh"
        script_path.write_text(script)
        env_file = Path(tmp) / "github_env"
        env_file.write_text("")
        result = subprocess.run(
            ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", str(script_path)],
            capture_output=True, text=True, check=False,
            env={
                "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
                "GITHUB_EVENT_NAME": event,
                "GITHUB_REF": ref,
                "GITHUB_SHA": sha,
                "INPUT_REVISION": input_revision,
                "GITHUB_ENV": str(env_file),
            },
        )
        return result.returncode, result.stdout + result.stderr, env_file.read_text()


# (label, event, ref, sha, input revision, the REVISION it must export or None
# for a refusal). The tag cases are D1 (b); the dispatch cases are the rules
# item 2 had before it, which still hold.
REVISION_STEP_CASES = [
    ("dispatch of a full SHA", "workflow_dispatch", "refs/heads/agents", OTHER_REVISION, REVISION, REVISION),
    ("dispatch of a short SHA", "workflow_dispatch", "refs/heads/agents", OTHER_REVISION, REVISION[:12], None),
    ("dispatch of a branch", "workflow_dispatch", "refs/heads/agents", OTHER_REVISION, "agents", None),
    ("dispatch of an uppercase SHA", "workflow_dispatch", "refs/heads/agents", OTHER_REVISION, REVISION.upper(), None),
    ("dispatch smuggling a line into GITHUB_ENV", "workflow_dispatch", "refs/heads/agents", OTHER_REVISION, f"{REVISION}\nX=1", None),
    ("tag naming its commit", "push", f"refs/tags/fleet-sign/{REVISION}", REVISION, "", REVISION),
    ("tag naming another commit", "push", f"refs/tags/fleet-sign/{REVISION}", OTHER_REVISION, "", None),
    ("tag with a short SHA", "push", f"refs/tags/fleet-sign/{REVISION[:12]}", REVISION, "", None),
    ("tag with a suffix", "push", f"refs/tags/fleet-sign/{REVISION}/x", REVISION, "", None),
    ("tag outside the namespace", "push", f"refs/tags/v{REVISION}", REVISION, "", None),
    ("push of a branch", "push", "refs/heads/agents", REVISION, "", None),
    ("another event", "schedule", "refs/heads/stable", REVISION, REVISION, None),
]


def violations(text: str) -> list[str]:
    """Every way the workflow text departs from PKG-AREQ9; empty when it conforms."""
    found: list[str] = []

    def need(condition: bool, message: str) -> None:
        if not condition:
            found.append(message)

    try:
        workflow = load_workflow(text)
        steps = steps_of(workflow)
    except Exception as error:  # noqa: BLE001 - any shape error is a violation
        return [f"unreadable workflow: {error}"]

    # Item 2 (D1 (b), 2026-11-24): a dispatch with one required input
    # `revision`, and a push of a tag fleet-sign/<sha> and of nothing else.
    triggers = workflow.get("on")
    need(
        isinstance(triggers, dict) and sorted(triggers) == ["push", "workflow_dispatch"],
        "the triggers must be workflow_dispatch and a push of a fleet-sign/<sha> tag",
    )
    triggers = triggers if isinstance(triggers, dict) else {}
    need(
        triggers.get("push") == {"tags": [TAG_PATTERN]},
        f"a push must run the workflow only for tags {TAG_PATTERN!r} (no branch, path or other tag filter)",
    )
    inputs = ((triggers or {}).get("workflow_dispatch") or {}).get("inputs") or {}
    revision = inputs.get("revision") or {}
    need(revision.get("required") == "true" and revision.get("type") == "string", "input `revision` must be a required string")
    need(
        [k for k, v in inputs.items() if v.get("required") == "true"] == ["revision"],
        "`revision` must be the only required input",
    )
    artifact = inputs.get("upload-actions-artifact") or {}
    need(artifact.get("default") == "false", "the Actions artifact must be off by default (the fleet store is the specified store)")

    # Item 2: serialized per revision, on build-macos's runner labels.
    concurrency = workflow.get("concurrency") or {}
    need(
        concurrency.get("group") == CONCURRENCY_GROUP,
        "the concurrency group must be keyed on the revision, the same for a dispatch and a tag",
    )
    need(concurrency.get("cancel-in-progress") == "false", "a run for a revision must not cancel another")
    job = workflow["jobs"]["sign"]
    need(job.get("runs-on") == ["self-hosted", "nix-darwin", "aarch64-darwin"], "runs-on must be build-macos's labels")

    # Item 3: exactly the named secrets (plus build-macos's infrastructure ones).
    read = secrets_in(text)
    need(SIGNING_SECRETS | STORE_SECRETS <= read, f"secrets not read: {sorted((SIGNING_SECRETS | STORE_SECRETS) - read)}")
    need(
        read <= SIGNING_SECRETS | STORE_SECRETS | INFRASTRUCTURE_SECRETS,
        f"secrets item 3 does not name: {sorted(read - SIGNING_SECRETS - STORE_SECRETS - INFRASTRUCTURE_SECRETS)}",
    )

    names = [s.get("name") for s in steps]
    for name in ORDERED_STEPS:
        need(names.count(name) == 1, f"missing or repeated step {name!r}")
    if found:
        return found
    index = {name: names.index(name) for name in ORDERED_STEPS}
    for before, after in zip(ORDERED_STEPS, ORDERED_STEPS[1:]):
        need(index[before] < index[after], f"{before!r} must come before {after!r}")
    need(names[:2] == [PAUSE_STEP, ORDERED_STEPS[0]], "the pause, then the revision check, must come before any other step")

    # Paused: the first step fails whatever the trigger, and nothing lets the
    # job go on after it. Only the two clean-up steps still run.
    pause = steps[0]
    need(set(pause) == {"name", "shell", "run"} and "${{" not in pause.get("run", ""), "the pause must be unconditional and read nothing")
    for event in ("workflow_dispatch", "push"):
        code, output, exported = run_revision_step(
            pause.get("run", ""), event, ref=f"refs/tags/fleet-sign/{REVISION}", sha=REVISION, input_revision=REVISION
        )
        need(code != 0 and exported == "" and "::error::" in output, f"the pause must fail a run started by {event}")
    need("continue-on-error" not in job, "the job must stop at the pause")
    need(list(workflow["jobs"]) == ["sign"], "no other job may run beside the paused one")
    after_failure = [s.get("name") for s in steps if re.search(r"always|failure|cancelled", s.get("if", ""))]
    need(after_failure == ["Clean Up Credentials", "Remove the work directory"], f"steps that run after the pause: {after_failure}")

    first = step(steps, ORDERED_STEPS[0])
    need("^[0-9a-f]{40}$" in first.get("run", "") and "${{" not in first.get("run", ""), "the first step must refuse a non-40-hex revision, read from the environment")
    need((first.get("env") or {}).get("INPUT_REVISION") == "${{ inputs.revision }}", "the first step must read the dispatched revision as INPUT_REVISION")
    need("REVISION" not in (workflow["jobs"]["sign"].get("env") or {}), "REVISION must come from the first step's checks, not straight from an input")
    for label, event, ref, sha, input_revision, expected in REVISION_STEP_CASES:
        code, output, exported = run_revision_step(first.get("run", ""), event, ref=ref, sha=sha, input_revision=input_revision)
        if expected is None:
            need(code != 0 and exported == "" and "::error::" in output, f"the first step must refuse a {label}")
        else:
            need(code == 0 and exported == f"REVISION={expected}\n", f"the first step must accept a {label} as REVISION={expected}")
    # The regex alone would refuse a branch push too; the refusal must say
    # why, naming the only refs a push may run for.
    _, output, _ = run_revision_step(first.get("run", ""), "push", ref="refs/heads/agents", sha=REVISION)
    need("only for a tag fleet-sign/<sha>" in output, "a push of anything but a fleet-sign tag must be refused naming the namespace")

    checkout = step(steps, "Check out the revision to sign").get("with") or {}
    need(checkout.get("ref") == "${{ env.REVISION }}", "the pinned checkout must be of the checked REVISION")
    setup = step(steps, "Set up the work directory").get("run", "")
    need(
        '"$GITHUB_EVENT_NAME" == push' in setup and '"$(git rev-parse HEAD)" != "$REVISION"' in setup,
        "for a tag, the workflow's own checkout (the tag) must be the revision signed",
    )

    # Item 2: a revision outside agents' history is refused before the store
    # is read or a credential is prepared, for a dispatch and a tag alike.
    on_agents = step(steps, "Refuse a revision that is not on agents")
    need("if" not in on_agents, "the agents check must run for every revision, whatever the store plan")
    need(
        all(n in on_agents.get("run", "") for n in ("check-on-branch", '--revision "$REVISION"', "--branch agents")),
        "the agents check must run the helper's check-on-branch on REVISION against agents",
    )
    need(
        (on_agents.get("env") or {}).get("FLEET_GIT_TOKEN") == "${{ steps.submodule-token.outputs.token }}",
        "the agents check must fetch with the read-only submodule token",
    )
    need(checkout.get("persist-credentials") == "false", "the pinned checkout must not persist its token")

    for name in SIGN_ONLY_STEPS:
        need("steps.plan.outputs.action == 'sign'" in step(steps, name).get("if", ""), f"{name!r} must run only when the store plan says sign")
    need(
        step(steps, "Re-verify the published set").get("if") == "${{ steps.plan.outputs.action == 'verify' }}",
        "a complete published set must be re-verified, not signed again",
    )

    # Item 3: credentials under RUNNER_TEMP, both profiles required, removed always.
    credentials = step(steps, "Prepare signing credentials")
    with_ = credentials.get("with") or {}
    need(credentials.get("uses") == CREDENTIALS_ACTION, "credentials must come from the shared composite action")
    need(with_.get("require-profiles") == "true", "a missing provisioning profile must fail the run")
    for key in ("cert-dir", "profile-dir", "notary-key-path"):
        need(str(with_.get(key, "")).startswith("${{ runner.temp }}/"), f"{key} must be under RUNNER_TEMP")
    cleanup = step(steps, "Clean Up Credentials")
    need(cleanup.get("uses") == CLEANUP_ACTION and cleanup.get("if") == "always()", "credentials must be removed by the cleanup action, if: always()")
    need(
        all((cleanup.get("with") or {}).get(k) == with_.get(k) for k in ("cert-dir", "profile-dir", "notary-key-path")),
        "the cleanup must remove the paths the credentials step wrote",
    )
    need(names.index("Clean Up Credentials") >= len(names) - 2, "the cleanup must be among the last steps")

    # Item 4: built at the revision, with the extension through its override.
    build = step(steps, "Build the app, ah and the AI agents at the revision").get("run", "")
    for needle in ("?rev=$REVISION", "ah-release", "ai-coding-agents", "agent-harbor-macos-app-release.override", "fskitExtension"):
        need(needle in build, f"the build step must use {needle!r}")

    # Item 5: ah staged, then signed; the app prepared (record), then signed.
    sign_ah = step(steps, "Sign the standalone ah").get("run", "")
    need(0 <= sign_ah.find("stage-ah") < sign_ah.find("sign-ah"), "the ah must be staged before it is signed")
    sign_app = step(steps, "Sign the app").get("run", "")
    need(0 <= sign_app.find("prepare-app") < sign_app.find("sign-app"), "the record must be written before the app is signed")
    need("--source-root \"$FLEET_PINNED\"" in sign_app, "the app's entitlements must come from the pinned revision")

    # Item 6: both zips notarized; the app stapled after its notarization.
    notarize = step(steps, "Notarize and staple").get("run", "")
    ah_zip = notarize.find("notarize \"$FLEET_WORK/publish/ah-")
    app_zip = notarize.find("notarize \"$out/app-for-notarization.zip\"")
    staple = notarize.find("stapler staple")
    need(0 <= ah_zip and 0 <= app_zip < staple, "both zips must be notarized and the app stapled after its notarization")
    need("verify" in step(steps, "Verify the signed app and ah").get("run", ""), "the verify step must run the helper's verify")

    # Item 7: SHA256SUMS written, then the store upload (zips first is the script's).
    need("sha256sums" in step(steps, "Package the app and write SHA256SUMS").get("run", ""), "SHA256SUMS must be written")
    need("fleet-store.sh upload" in step(steps, "Publish to the fleet store").get("run", ""), "the set must be published with fleet-store.sh")
    upload = step(steps, "Upload the signed set as an Actions artifact")
    need(
        "github.event_name == 'workflow_dispatch' && inputs.upload-actions-artifact" in upload.get("if", ""),
        "the Actions artifact must be opt-in, and off for a tag (D2 (b), 2026-11-24)",
    )
    need((upload.get("with") or {}).get("name") == "fleet-macos-${{ env.REVISION }}", "the Actions artifact must be named by REVISION")
    need((upload.get("with") or {}).get("retention-days") == "7", "the Actions artifact must expire with the store's seven days")
    return found


def mutate(text: str, old: str, new: str) -> str:
    assert old in text, f"mutation anchor not found: {old!r}"
    return text.replace(old, new, 1)


class WorkflowContractTests(unittest.TestCase):
    def setUp(self) -> None:
        self.assertTrue(WORKFLOW.is_file(), f"{WORKFLOW.relative_to(ROOT)} does not exist (PKG-AREQ9 item 1)")
        self.text = WORKFLOW.read_text()

    def test_workflow_conforms(self) -> None:
        self.assertEqual(violations(self.text), [])

    def test_each_mutation_is_rejected(self) -> None:
        t = self.text
        sign_ah_block = t[t.index("      - name: Sign the standalone ah") : t.index("      - name: Sign the app\n")]
        pause_block = t[t.index(f"      - name: {PAUSE_STEP}\n") : t.index("      # Item 2: before anything else")]
        mutations = {
            "no pause": t.replace(pause_block, ""),
            "pause passes": mutate(t, "nothing was built or signed\"\n          exit 1", "nothing was built or signed\"\n          exit 0"),
            "pause conditional": mutate(t, f"- name: {PAUSE_STEP}\n", f"- name: {PAUSE_STEP}\n        if: github.event_name == 'push'\n"),
            "pause ignored": mutate(t, f"- name: {PAUSE_STEP}\n", f"- name: {PAUSE_STEP}\n        continue-on-error: true\n"),
            "pause not first": mutate(t.replace(pause_block, ""), "      # As in build-macos: a previous", pause_block + "      # As in build-macos: a previous"),
            "a later step despite the pause": mutate(t, "        id: credentials\n        if: ${{ steps", "        id: credentials\n        if: ${{ always() && steps"),
            "push of a branch": mutate(t, "  push:\n    tags:", "  push:\n    branches:\n      - agents\n    tags:"),
            "every tag": mutate(t, "      - 'fleet-sign/*'", "      - '*'"),
            "no dispatch": mutate(t, "\n  workflow_dispatch:\n", "\n  workflow_call:\n"),
            "no regex": mutate(t, 'if [[ ! "$revision" =~ ^[0-9a-f]{40}$ ]]', 'if [[ ! "$revision" =~ ^[0-9a-f]+$ ]]'),
            "tag not compared with its commit": mutate(t, 'if [[ "$GITHUB_EVENT_NAME" == push && "$revision" != "$GITHUB_SHA" ]]', "if false"),
            "any pushed ref": mutate(t, 'if [[ "$GITHUB_REF" != refs/tags/fleet-sign/* ]]', "if false"),
            "revision straight from the input": mutate(t, "    env:\n      AH_BUILD_CHANNEL", "    env:\n      REVISION: ${{ inputs.revision }}\n      AH_BUILD_CHANNEL"),
            "checkout of the input": mutate(t, "ref: ${{ env.REVISION }}", "ref: ${{ inputs.revision }}"),
            "tag checkout not compared": mutate(t, 'if [[ "$GITHUB_EVENT_NAME" == push && "$(git rev-parse HEAD)" != "$REVISION" ]]', "if false"),
            "no agents check": mutate(t, "check-on-branch", "check-revision"),
            "another branch": mutate(t, "--branch agents", "--branch dev"),
            "agents check only when signing": mutate(
                t,
                "      - name: Refuse a revision that is not on agents\n",
                "      - name: Refuse a revision that is not on agents\n        if: ${{ steps.plan.outputs.action == 'sign' }}\n",
            ),
            "no concurrency key": mutate(t, "group: fleet-pin-sign-macos-${{", "group: fleet-pin-sign-macos-x-${{"),
            "artifact default on": mutate(t, "        type: boolean\n        default: false", "        type: boolean\n        default: true"),
            "artifact on a tag": mutate(t, "github.event_name == 'workflow_dispatch' && inputs.upload-actions-artifact", "inputs.upload-actions-artifact || github.event_name == 'push'"),
            "profiles optional": mutate(t, "require-profiles: 'true'", "require-profiles: 'false'"),
            "credentials in home": mutate(t, "notary-key-path: ${{ runner.temp }}/fleet-notary/AuthKey.p8\n\n", "notary-key-path: ~/private_keys/AuthKey.p8\n\n"),
            "cleanup not always": mutate(t, "      - name: Clean Up Credentials\n        if: always()", "      - name: Clean Up Credentials\n        if: success()"),
            "extra secret": mutate(t, "APPLE_TEAM_ID: ${{ secrets.APPLE_TEAM_ID }}", "APPLE_TEAM_ID: ${{ secrets.APPLE_TEAM_ID }}\n          X: ${{ secrets.SOME_OTHER_SECRET }}"),
            "app before ah": mutate(
                t.replace(sign_ah_block, ""),
                "      # Item 6: the ah zip",
                sign_ah_block + "      # Item 6: the ah zip",
            ),
            "record after seal": mutate(
                t,
                'helper sign-app --app "$FLEET_WORK/out/Agent Harbor.app" --pem "$PEM" --source-root "$FLEET_PINNED"',
                'helper sign-app --app "$FLEET_WORK/out/Agent Harbor.app" --pem "$PEM" --source-root "$FLEET_PINNED"\n          helper prepare-app',
            ).replace("          helper prepare-app --revision", "          true --revision", 1),
            "no staple": mutate(t, '/usr/bin/xcrun stapler staple "$out/Agent Harbor.app"', "true"),
            "artifact always": mutate(t, " && github.event_name == 'workflow_dispatch' && inputs.upload-actions-artifact }}", " }}"),
            "built from the dispatch ref": mutate(t, 'flake="git+file://$FLEET_PINNED?rev=$REVISION"', 'flake="git+file://$GITHUB_WORKSPACE"'),
            "no extension": mutate(t, "fskitExtension = builtins.path", "dummy = builtins.path"),
            "signs a complete set": mutate(t, "if: ${{ steps.plan.outputs.action == 'sign' }}\n        uses: ./.github/actions/macos-signing-credentials", "uses: ./.github/actions/macos-signing-credentials"),
        }
        for label, mutated in mutations.items():
            with self.subTest(mutation=label):
                self.assertNotEqual(mutated, t)
                self.assertNotEqual(violations(mutated), [], f"mutation {label!r} was accepted")

    def test_release_shares_the_credential_actions(self) -> None:
        """release.yml's build-macos uses the same composite actions, not a copy."""
        release = load_workflow(RELEASE.read_text())
        steps = release["jobs"]["build-macos"]["steps"]
        names = [s.get("name") for s in steps]
        credentials = step(steps, "Prepare signing credentials")
        self.assertEqual(credentials.get("uses"), CREDENTIALS_ACTION)
        self.assertEqual(
            {k: v for k, v in (credentials.get("with") or {}).items()},
            {
                "certificate": "${{ secrets.PROD_MACOS_CERTIFICATE }}",
                "certificate-password": "${{ secrets.PROD_MACOS_CERTIFICATE_PWD }}",
                "profile-dir": "${{ runner.temp }}/signing-profiles",
                "profile-app": "${{ secrets.PROVISION_PROFILE_APP }}",
                "profile-extension": "${{ secrets.PROVISION_PROFILE_EXTENSION }}",
            },
            "the release keeps its profiles in the job's own directory, and optional",
        )
        # When they are on the runner: tests/macos_signing_window_contract.py.
        self.assertLess(names.index("Build Electron App"), names.index("Prepare signing credentials"))
        cleanup = step(steps, "Clean Up Credentials")
        self.assertEqual((cleanup.get("uses"), cleanup.get("if")), (CLEANUP_ACTION, "always()"))
        job_text = yaml.safe_dump(release["jobs"]["build-macos"])
        self.assertNotIn("create-keychain", job_text, "release.yml must not keep a copy of the credential steps")

    def test_credential_action_defaults(self) -> None:
        action = yaml.load((ROOT / ".github/actions/macos-signing-credentials/action.yml").read_text(), Loader=yaml.BaseLoader)
        cleanup = yaml.load((ROOT / ".github/actions/macos-signing-cleanup/action.yml").read_text(), Loader=yaml.BaseLoader)
        for inputs in (action["inputs"], cleanup["inputs"]):
            self.assertEqual(inputs["profile-dir"]["default"], "~/Library/Developer/Xcode/UserData/Provisioning Profiles")
            self.assertEqual(inputs["notary-key-path"]["default"], "~/private_keys/AuthKey.p8")
            self.assertEqual(inputs["cert-dir"]["default"], "")
        self.assertEqual(action["inputs"]["require-profiles"]["default"], "false")
        text = (ROOT / ".github/actions/macos-signing-credentials/action.yml").read_text()
        self.assertIn('echo "MACOS_SIGNING_IDENTITY=$SIGNING_IDENTITY"', text)
        self.assertIn("find-identity.txt", text, "check-identity reads the listing the action saves")


# --- the helper's decisions --------------------------------------------------


def profile(path: Path, name: str, expires: dt.datetime) -> Path:
    path.write_bytes(plistlib.dumps({"Name": name, "ExpirationDate": expires.replace(tzinfo=None)}))
    return path


MAKE_WRAPPER = """#! /nix/store/aaaa-bash-5.3p3/bin/bash -e
export AH_SANDBOX_TOOLS_DIR=${AH_SANDBOX_TOOLS_DIR-'/nix/store/bbbb-sandbox-tools'}
exec -a "$0" "/nix/store/cccc-agent-harbor-cli-0.6.17/bin/.ah-wrapped"  "$@"
"""
STORE = "/nix/store/cccc-agent-harbor-cli-0.6.17"


class HelperTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="fleet-sign-test-"))
        self.names = fsm.Names(REVISION)

    def tearDown(self) -> None:
        subprocess.run(["chmod", "-R", "u+w", str(self.tmp)], check=False)
        subprocess.run(["rm", "-rf", str(self.tmp)], check=False)

    def cli(self, *args: str, env: dict | None = None) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "-I", str(HELPER), *args],
            capture_output=True, text=True, check=False, env={**os.environ, **(env or {})},
        )

    def test_revision_must_be_a_full_lowercase_sha(self) -> None:
        self.assertEqual(fsm.check_revision(REVISION), REVISION)
        for bad in ("agents", "v0.7.0", REVISION[:12], REVISION.upper(), REVISION + "0", "", "g" * 40):
            with self.subTest(revision=bad), self.assertRaises(fsm.FleetSignError):
                fsm.check_revision(bad)
        self.assertEqual(self.cli("check-revision", "agents").returncode, 1)

    def test_names_follow_the_store_layout(self) -> None:
        self.assertEqual(
            [self.names.key(n) for n in self.names.files],
            [
                f"macos/{REVISION}/AgentHarbor-{REV12}-arm64.zip",
                f"macos/{REVISION}/ah-{REV12}-arm64.zip",
                f"macos/{REVISION}/SHA256SUMS",
            ],
        )
        self.assertEqual(self.names.files[-1], "SHA256SUMS", "SHA256SUMS is uploaded last")
        self.assertEqual(
            self.names.same_build_executable,
            f"/Library/Application Support/Agent Harbor/fleet-cli/{REVISION}/bin/.ah-wrapped",
        )

    def test_store_plan(self) -> None:
        complete = [f"AgentHarbor-{REV12}-arm64.zip", f"ah-{REV12}-arm64.zip", "SHA256SUMS"]
        self.assertEqual(fsm.store_plan(self.names, complete).action, "verify")
        self.assertEqual(fsm.store_plan(self.names, ["SHA256SUMS", f"ah-{REV12}-arm64.zip"]).action, "sign")
        self.assertEqual(fsm.store_plan(self.names, []).action, "sign")
        self.assertEqual(fsm.store_plan(self.names, ["", "unrelated"]).action, "sign")
        unconfigured = fsm.store_plan(self.names, None)
        self.assertEqual((unconfigured.action, unconfigured.store), ("sign", "unconfigured"))
        out = self.tmp / "out"
        result = self.cli("store-plan", "--revision", REVISION, env={"GITHUB_OUTPUT": str(out)})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("action=sign\nstore=unconfigured\n", out.read_text())
        self.assertIn("::warning", result.stdout)

    def write_set(self) -> Path:
        directory = self.tmp / "publish"
        directory.mkdir()
        (directory / self.names.app_zip).write_bytes(b"app")
        (directory / self.names.ah_zip).write_bytes(b"ah")
        (directory / "SHA256SUMS").write_text(fsm.sums_text(directory, self.names.files[:2]))
        return directory

    def test_sha256sums_round_trip_and_tampering(self) -> None:
        directory = self.write_set()
        sums = fsm.check_sums(directory, self.names)
        self.assertEqual(sums[self.names.app_zip], hashlib.sha256(b"app").hexdigest())
        self.assertRegex((directory / "SHA256SUMS").read_text(), rf"^[0-9a-f]{{64}}  AgentHarbor-{REV12}-arm64.zip\n")
        (directory / self.names.ah_zip).write_bytes(b"other")
        with self.assertRaisesRegex(fsm.FleetSignError, "SHA256SUMS says"):
            fsm.check_sums(directory, self.names)

    def test_summary_says_when_the_pin_must_be_re_recorded(self) -> None:
        directory = self.write_set()
        sums = fsm.check_sums(directory, self.names)
        signed = fsm.summary(self.names, sums, signed=True, store="configured")
        self.assertIn("the hashes changed, and the pin must be re-recorded", signed)
        self.assertIn(f'revision = "{REVISION}"', signed)
        self.assertIn(f'app_zip_sha256 = "{hashlib.sha256(b"app").hexdigest()}"', signed)
        self.assertIn(f'ah_zip_sha256 = "{hashlib.sha256(b"ah").hexdigest()}"', signed)
        self.assertNotIn("Not published", signed)
        verified = fsm.summary(self.names, sums, signed=False, store="configured")
        self.assertIn("nothing was signed", verified)
        self.assertNotIn("re-recorded", verified)
        self.assertIn("Not published", fsm.summary(self.names, sums, signed=True, store="unconfigured"))

    def test_profile_expiry_warns_from_30_days_and_refuses_expired(self) -> None:
        now = dt.datetime(2026, 11, 23, 12, tzinfo=dt.timezone.utc)
        soon = profile(self.tmp / "soon.provisionprofile", "Agent Harbor", now + dt.timedelta(days=29, hours=1))
        later = profile(self.tmp / "later.provisionprofile", "AgentHarborFS", now + dt.timedelta(days=31, hours=1))
        gone = profile(self.tmp / "gone.provisionprofile", "Old", now - dt.timedelta(days=1))
        summary = self.tmp / "summary.md"

        result = self.cli("profile-expiry", "--profile", f"host app={soon}", "--profile", f"FSKit extension={later}",
                          "--now", now.isoformat(), "--summary", str(summary))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count("::warning"), 1)
        self.assertIn("'Agent Harbor' expires on 2026-12-22, in 29 days", result.stdout)
        self.assertIn("## Provisioning profiles expiring", summary.read_text())
        self.assertIn("| host app | Agent Harbor | 2026-12-22 | 29 |", summary.read_text())

        quiet = self.cli("profile-expiry", "--profile", f"FSKit extension={later}", "--now", now.isoformat(), "--summary", str(self.tmp / "q.md"))
        self.assertEqual((quiet.returncode, quiet.stdout), (0, ""))
        self.assertFalse((self.tmp / "q.md").exists())

        refused = self.cli("profile-expiry", "--profile", f"host app={gone}", "--now", now.isoformat(), "--summary", str(self.tmp / "r.md"))
        self.assertEqual(refused.returncode, 1)
        self.assertIn("::error::the host app provisioning profile 'Old' expired on 2026-11-22", refused.stderr)

        missing = self.cli("profile-expiry", "--profile", f"host app={self.tmp / 'absent'}", "--now", now.isoformat())
        self.assertEqual(missing.returncode, 1)
        self.assertIn("missing", missing.stderr)

    def test_identity_must_be_the_named_one(self) -> None:
        sha1 = "A" * 40
        listing = f'  1) {sha1} "Developer ID Application: Example Inc (22N368X833)"\n     1 valid identities found\n'
        name = "Developer ID Application: Example Inc (22N368X833)"
        self.assertEqual(fsm.check_identity(listing, name), name)
        self.assertEqual(fsm.check_identity(listing, sha1.lower()), name)
        for expected in ("Developer ID Application: Someone Else (XXXXXXXXXX)", " "):
            with self.subTest(expected=expected), self.assertRaises(fsm.FleetSignError):
                fsm.check_identity(listing, expected)
        two = listing + f'  2) {"B" * 40} "Apple Development: x (Y)"\n'
        with self.assertRaisesRegex(fsm.FleetSignError, "exactly one"):
            fsm.check_identity(two, name)

    def test_wrapper_is_relocated_to_the_fleet_install(self) -> None:
        text = fsm.relocate_ah_wrapper(MAKE_WRAPPER, STORE, self.names)
        self.assertNotIn("/nix/store", text)
        self.assertTrue(text.startswith("#!/bin/bash -e\n"))
        self.assertIn(
            "export AH_SANDBOX_TOOLS_DIR=${AH_SANDBOX_TOOLS_DIR-'/Applications/Agent Harbor.app/Contents/Resources/sandbox-tools'}",
            text,
        )
        self.assertIn(f'exec -a "$0" "/Library/Application Support/Agent Harbor/fleet-cli/{REVISION}/bin/.ah-wrapped"  "$@"', text)
        # The rewritten wrapper is valid shell and runs the installed path.
        script = self.tmp / "ah"
        script.write_text(text)
        self.assertEqual(subprocess.run(["bash", "-n", str(script)], check=False).returncode, 0)
        for broken, why in (
            (MAKE_WRAPPER.replace("/nix/store/aaaa-bash-5.3p3/bin/bash", "/bin/sh"), "Nix bash"),
            (MAKE_WRAPPER.replace(".ah-wrapped", ".other"), "exactly once"),
            (MAKE_WRAPPER.replace("AH_SANDBOX_TOOLS_DIR=${AH_SANDBOX_TOOLS_DIR-", "X=${X-"), "AH_SANDBOX_TOOLS_DIR"),
            (MAKE_WRAPPER + "export PATH=/nix/store/dddd-tools/bin:$PATH\n", "still names the Nix store"),
        ):
            with self.subTest(why=why), self.assertRaisesRegex(fsm.FleetSignError, why):
                fsm.relocate_ah_wrapper(broken, STORE, self.names)

    def test_ah_is_signed_inside_out_with_fixed_identifiers(self) -> None:
        root = self.tmp / f"ah-{REV12}-arm64"
        for rel in ("bin/.ah-wrapped", "bin/llm-api-proxy", "bin/ah-command-relay", "lib/libssl.3.dylib", "lib/libah_command_trace_shim.dylib"):
            (root / rel).parent.mkdir(parents=True, exist_ok=True)
            (root / rel).write_bytes(bytes.fromhex("cffaedfe") + bytes(60))
        (root / "bin/ah").write_text("#!/bin/bash\n")
        (root / "libexec").mkdir()
        (root / "libexec/ah-remote-session-daemon").write_bytes(b"\x7fELF" + bytes(60))
        order = [(p.relative_to(root).as_posix(), ident) for p, ident in fsm.ah_signing_order(root)]
        self.assertEqual(
            order,
            [
                ("lib/libah_command_trace_shim.dylib", None),
                ("lib/libssl.3.dylib", None),
                ("bin/.ah-wrapped", "com.agentharbor.ah"),
                ("bin/ah-command-relay", "com.agentharbor.ah-command-relay"),
                ("bin/llm-api-proxy", "com.agentharbor.llm-api-proxy"),
            ],
        )
        (root / "bin/.ah-wrapped").unlink()
        with self.assertRaisesRegex(fsm.FleetSignError, ".ah-wrapped"):
            fsm.ah_signing_order(root)

    def complete_app(self) -> Path:
        app = self.tmp / "Agent Harbor.app"
        for rel, _ in fsm.REQUIRED_COMPONENTS:
            path = app / rel
            if rel.endswith((".app", ".appex")):
                path.mkdir(parents=True, exist_ok=True)
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"x")
        return app

    def test_every_component_is_required(self) -> None:
        app = self.complete_app()
        self.assertEqual(fsm.missing_components(app), [])
        required = {rel for rel, _ in fsm.REQUIRED_COMPONENTS}
        for rel in (
            "Contents/Extensions/AgentHarborFSKitExtension.appex",
            "Contents/Library/LoginItems/Agent Harbor Background Process.app",
            "Contents/Resources/cli/ah-fs-snapshots-daemon",
            "Contents/Resources/daemons/com.agentharbor.daemon.plist",
            "Contents/embedded.provisionprofile",
            *(f"Contents/Resources/cli/{a}" for a in ("codex", "codex-code-mode-host", "codex-acp", "claude-code-acp")),
        ):
            self.assertIn(rel, required)
        for rel in sorted(required, key=len, reverse=True):
            with self.subTest(component=rel):
                app = self.complete_app()
                target = app / rel
                subprocess.run(["rm", "-rf", str(target)], check=True)
                self.assertTrue(any(rel in m for m in fsm.missing_components(app)), rel)

    def test_entitlements_come_from_the_source_root(self) -> None:
        args = fsm.app_entitlement_args(ROOT)
        self.assertEqual(args[0], f"--entitlements-xml-file={ROOT / 'electron-app/build-resources/entitlements.mac.plist'}")
        scoped = {a.split("=", 1)[1].rsplit(":", 1)[0]: a.rsplit(":", 1)[1] for a in args[1:]}
        inherit = str(ROOT / "electron-app/build-resources/entitlements.mac.inherit.plist")
        self.assertEqual(
            scoped,
            {
                "Contents/Frameworks/Agent Harbor Helper.app": inherit,
                "Contents/Frameworks/Agent Harbor Helper (GPU).app": inherit,
                "Contents/Frameworks/Agent Harbor Helper (Plugin).app": inherit,
                "Contents/Frameworks/Agent Harbor Helper (Renderer).app": inherit,
                "Contents/Library/LoginItems/Agent Harbor Background Process.app": str(ROOT / "crates/ah-background/macos/entitlements.plist"),
                "Contents/Extensions/AgentHarborFSKitExtension.appex": str(
                    ROOT / "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements"
                ),
                "Contents/Resources/cli/claude-code-acp-runtime/claude": str(
                    ROOT / "electron-app/build-resources/entitlements.mac.claude-code.plist"
                ),
            },
        )
        # release.yml applies the same files to the DMG's app.
        sign = RELEASE.read_text()
        for rel in (fsm.MAIN_ENTITLEMENTS, fsm.LOGIN_ITEM_ENTITLEMENTS, fsm.EXTENSION_ENTITLEMENTS, fsm.CLAUDE_CODE_ENTITLEMENTS):
            self.assertIn(rel, sign)
        with self.assertRaisesRegex(fsm.FleetSignError, "missing at the pinned revision"):
            fsm.app_entitlement_args(self.tmp)

    def test_same_build_record_names_the_install_path_and_signed_cdhash(self) -> None:
        sys.path.insert(0, str(ROOT))
        try:
            from scripts.test_assemble_macos_app import code_directory, signed_macho
        finally:
            sys.path.pop(0)
        directory = code_directory(2)
        wrapped = self.tmp / ".ah-wrapped"
        wrapped.write_bytes(signed_macho([(0, directory)]))
        record = fsm.same_build_record(self.names, wrapped)
        self.assertIn(f"\nexecutable=/Library/Application Support/Agent Harbor/fleet-cli/{REVISION}/bin/.ah-wrapped\n", record)
        cdhash = hashlib.sha256(directory).digest()[:20].hex()
        self.assertIn(f"\ncdhash={cdhash}\n", record)
        self.assertEqual(fsm.record_cdhash(record), cdhash)
        self.assertIn("format=1\n", record)

    def test_notary_status_is_read_not_the_exit_code(self) -> None:
        self.assertEqual(fsm.notary_outcome('{"id": "abc", "status": "Accepted", "message": "ok"}'), ("abc", "Accepted"))
        self.assertEqual(fsm.notary_outcome('{"id": "abc", "status": "Invalid"}')[1], "Invalid")
        with self.assertRaises(fsm.FleetSignError):
            fsm.notary_outcome("Error: HTTP status code: 401")

    def test_codesign_fields(self) -> None:
        details = "Executable=/x\nIdentifier=com.agentharbor.ah\nCDHash=ABCDEF0123\nTeamIdentifier=22N368X833\n"
        self.assertEqual(fsm.codesign_field(details, "TeamIdentifier"), "22N368X833")
        self.assertEqual(fsm.codesign_field(details, "CDHash"), "ABCDEF0123")
        self.assertIsNone(fsm.codesign_field("TeamIdentifier not set\n", "TeamIdentifier"))


# --- the revision must be on agents ------------------------------------------


def git(*args: str, cwd: Path | None = None) -> str:
    result = subprocess.run(
        ["git", *args], cwd=cwd, capture_output=True, text=True, check=True,
        env={**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull,
             "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
             "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid"},
    )
    return result.stdout.strip()


class RevisionOnAgentsTests(unittest.TestCase):
    """PKG-AREQ9 item 2 (D1 (b), 2026-11-24): only a commit of agents' history is signed.

    A real bare origin, served over file:// with partial-clone filters
    allowed as GitHub allows them, holds `agents` (two commits) and `side`
    (one commit off the first). No git behaviour is stubbed.
    """

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="fleet-agents-test-"))
        origin = self.tmp / "origin.git"
        git("init", "-q", "--bare", "-b", "agents", str(origin))
        git("config", "uploadpack.allowFilter", "true", cwd=origin)
        work = self.tmp / "work"
        git("init", "-q", "-b", "agents", str(work))
        (work / "f").write_text("1")
        git("add", "f", cwd=work)
        git("commit", "-q", "-m", "first", cwd=work)
        self.first = git("rev-parse", "HEAD", cwd=work)
        (work / "f").write_text("2")
        git("commit", "-q", "-am", "second", cwd=work)
        self.tip = git("rev-parse", "HEAD", cwd=work)
        git("checkout", "-q", "-b", "side", self.first, cwd=work)
        (work / "f").write_text("side")
        git("commit", "-q", "-am", "side", cwd=work)
        self.side = git("rev-parse", "HEAD", cwd=work)
        git("push", "-q", str(origin), "agents", "side", cwd=work)
        self.url = origin.as_uri()

    def tearDown(self) -> None:
        subprocess.run(["rm", "-rf", str(self.tmp)], check=False)

    def check(self, revision: str, **kwargs) -> str:
        return fsm.check_on_branch(revision, self.url, "agents", work_root=self.tmp, **kwargs)

    def test_a_commit_of_agents_history_is_accepted(self) -> None:
        self.assertEqual(self.check(self.tip), self.tip)
        self.assertEqual(self.check(self.first), self.tip, "an ancestor of agents' tip is on agents")

    def test_a_commit_only_on_another_branch_is_refused(self) -> None:
        with self.assertRaisesRegex(fsm.FleetSignError, f"{self.side} is not on agents"):
            self.check(self.side)

    def test_an_unknown_commit_is_refused(self) -> None:
        with self.assertRaisesRegex(fsm.FleetSignError, "is not on agents"):
            self.check(REVISION)

    def test_a_short_sha_is_refused_before_fetching(self) -> None:
        with self.assertRaisesRegex(fsm.FleetSignError, "full 40-hex"):
            fsm.check_on_branch(self.tip[:12], str(self.tmp / "absent.git"), "agents", work_root=self.tmp)

    def test_an_unreachable_repository_is_refused(self) -> None:
        with self.assertRaisesRegex(fsm.FleetSignError, "could not fetch agents"):
            fsm.check_on_branch(self.tip, (self.tmp / "absent.git").as_uri(), "agents", work_root=self.tmp)

    def test_the_work_directory_is_removed(self) -> None:
        before = set(self.tmp.iterdir())
        self.check(self.tip)
        with self.assertRaises(fsm.FleetSignError):
            self.check(self.side)
        self.assertEqual(set(self.tmp.iterdir()), before)

    def test_cli_exit_codes(self) -> None:
        def cli(revision: str) -> subprocess.CompletedProcess:
            return subprocess.run(
                [sys.executable, "-I", str(HELPER), "check-on-branch", "--revision", revision,
                 "--repository", self.url, "--branch", "agents", "--work-root", str(self.tmp)],
                capture_output=True, text=True, check=False,
            )
        self.assertEqual(cli(self.first).returncode, 0)
        refused = cli(self.side)
        self.assertEqual(refused.returncode, 1)
        self.assertIn(f"::error::revision {self.side} is not on agents", refused.stderr)

    def test_the_token_goes_through_the_environment_not_argv(self) -> None:
        argv, env = fsm.git_fetch_command("https://github.com/agent-harbor/agent-harbor", "agents", "s3cret")
        self.assertNotIn("s3cret", " ".join(argv))
        self.assertEqual(env["GIT_CONFIG_COUNT"], "1")
        self.assertEqual(env["GIT_CONFIG_KEY_0"], "http.https://github.com/agent-harbor/agent-harbor.extraheader")
        self.assertIn("AUTHORIZATION: basic ", env["GIT_CONFIG_VALUE_0"])
        self.assertNotIn("s3cret", env["GIT_CONFIG_VALUE_0"], "the token is sent base64-encoded, as actions/checkout sends it")
        self.assertNotIn("GIT_CONFIG_COUNT", fsm.git_fetch_command(self.url, "agents", None)[1])


# --- the fleet store script --------------------------------------------------

STUB_RCLONE = """#!/usr/bin/env bash
printf '%s\\n' "$*" >> "$STUB_LOG"
env | grep '^RCLONE_CONFIG_FLEET_' | grep -v SECRET | sort >> "$STUB_LOG"
case "$1" in
  lsf) [[ -n "${STUB_FAIL:-}" ]] && exit 3; printf 'SHA256SUMS\\n' ;;
esac
"""


class FleetStoreTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="fleet-store-test-"))
        self.stub = self.tmp / "rclone"
        self.stub.write_text(STUB_RCLONE)
        self.stub.chmod(0o755)
        self.log = self.tmp / "calls.log"

    def tearDown(self) -> None:
        subprocess.run(["rm", "-rf", str(self.tmp)], check=False)

    def run_store(self, *args: str, keys: bool = True, **env: str) -> subprocess.CompletedProcess:
        environment = {k: v for k, v in os.environ.items() if not k.startswith("FLEET_S3_")}
        environment.update({"RCLONE": str(self.stub), "STUB_LOG": str(self.log), **env})
        if keys:
            environment.update({"FLEET_S3_ACCESS_KEY_ID": "id", "FLEET_S3_SECRET_ACCESS_KEY": "secret"})
        return subprocess.run(["bash", str(STORE_SCRIPT), *args], capture_output=True, text=True, check=False, env=environment)

    def calls(self) -> list[str]:
        return [line for line in self.log.read_text().splitlines() if not line.startswith("RCLONE_")] if self.log.exists() else []

    def test_missing_key_fails_loudly_and_touches_nothing(self) -> None:
        publish = self.tmp / "publish"
        publish.mkdir()
        for command in ("list", "download", "upload"):
            with self.subTest(command=command):
                result = self.run_store(command, REVISION, str(publish), keys=False)
                self.assertEqual(result.returncode, 1)
                self.assertIn("::error::", result.stderr)
                self.assertIn("FLEET_S3_ACCESS_KEY_ID and FLEET_S3_SECRET_ACCESS_KEY", result.stderr)
                self.assertEqual(self.calls(), [])

    def test_upload_puts_the_zips_then_sha256sums(self) -> None:
        publish = self.tmp / "publish"
        publish.mkdir()
        names = [f"AgentHarbor-{REV12}-arm64.zip", f"ah-{REV12}-arm64.zip", "SHA256SUMS"]
        for name in names:
            (publish / name).write_text(name)
        result = self.run_store("upload", REVISION, str(publish))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            self.calls(),
            [f"copyto {publish}/{n} fleet:agent-harbor-fleet/macos/{REVISION}/{n}" for n in names],
        )
        config = self.log.read_text()
        for line in (
            "RCLONE_CONFIG_FLEET_ENDPOINT=https://s3.metacraft-labs.com/",
            "RCLONE_CONFIG_FLEET_REGION=garage",
            "RCLONE_CONFIG_FLEET_TYPE=s3",
            "RCLONE_CONFIG_FLEET_ACCESS_KEY_ID=id",
        ):
            self.assertIn(line, config)

    def test_partial_set_is_not_uploaded(self) -> None:
        publish = self.tmp / "publish"
        publish.mkdir()
        (publish / f"AgentHarbor-{REV12}-arm64.zip").write_text("x")
        result = self.run_store("upload", REVISION, str(publish))
        self.assertEqual(result.returncode, 1)
        self.assertIn("refusing a partial upload", result.stderr)
        self.assertEqual(self.calls(), [])

    def test_list_writes_the_names_and_fails_on_errors(self) -> None:
        listing = self.tmp / "listing.txt"
        result = self.run_store("list", REVISION, str(listing))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(listing.read_text(), "SHA256SUMS\n")
        self.assertEqual(self.calls(), [f"lsf --files-only fleet:agent-harbor-fleet/macos/{REVISION}/"])
        failed = self.run_store("list", REVISION, str(self.tmp / "l2"), STUB_FAIL="1")
        self.assertEqual(failed.returncode, 1)
        self.assertIn("could not list", failed.stderr)

    def test_revision_is_checked(self) -> None:
        result = self.run_store("list", REVISION[:12], str(self.tmp / "l"))
        self.assertEqual(result.returncode, 1)
        self.assertIn("full 40-hex", result.stderr)


if __name__ == "__main__":
    unittest.main()
