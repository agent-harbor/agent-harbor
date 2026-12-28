#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Prove tests/agents_branch_ci_contract.py by mutation.

Each entry below is a change the contract exists to reject: the kind that
reads as a harmless edit (one trigger line, one shard count, one `exec`) and
either puts CI back on `agents` against the 2026-09-29 operator policy or
turns the integration-suite coverage of the promotion PR into nothing. The harness copies the files
the contract reads into a scratch tree, applies one mutation, and requires the
contract to fail on exactly that tree; the unmutated copy must pass first, so
a rejection is attributable to the mutation and not to the copy.

Run by tests/agents-branch-ci-contract-test after the contract itself, so the
lint job carries the proof. `python3 tests/agents_branch_ci_contract_mutations.py
<just> --only <name>` runs one mutation and prints the contract's message.
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import shutil
import sys
import tempfile

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agents_branch_ci_contract as contract  # noqa: E402


class RemoveOnKey(str):
    """A mutation's `old` that removes a whole `on:` trigger: the key at two
    spaces of indentation, the comment lines directly above it, and every line
    nested under it, however its inputs grow."""


class HarnessError(SystemExit):
    """The harness, not the contract, failed: a mutation no longer applies to
    the file, or left it unparsable, so it proves nothing."""


ROOT = contract.DEFAULT_ROOT

CI = ".github/workflows/ci.yml"
NIX_CI = ".github/workflows/nix-ci.yml"
DURABLE_HA = ".github/workflows/durable-ha-ci.yml"
JUSTFILE = "Justfile"
WRAPPER = "scripts/in-delegated-cgroup.sh"
PREREQS = "scripts/check-sandbox-isolation-prereqs.sh"
DOC = contract.ZFS_DOC
DEPLOY_SITES = ".github/workflows/deploy-sites.yml"
CI_BADGE = ".github/workflows/ci-badge.yml"
EDITOR_MIRRORS = ".github/workflows/editor-plugin-mirrors.yml"
BACKSTORE = ".github/workflows/backstore-macos.yml"
RELEASE = ".github/workflows/release.yml"
HUB_HOT_PATHS = ".github/workflows/hub-hot-paths.yml"

# Everything the contract reads, relative to the repository root: the policy
# check reads every workflow.
FIXTURE_FILES = (
    *sorted(str(path.relative_to(ROOT)) for path in (ROOT / ".github/workflows").glob("*.y*ml")),
    JUSTFILE, WRAPPER, PREREQS, DOC,
    "tests/agents-branch-ci-contract-test",
    *(f"crates/ah-cli/tests/{suite}.rs" for suite in dict.fromkeys(contract.HOSTED_SUITES + contract.SANDBOXED_SUITES)),
    contract.CAPTURE_SUITE,
)

# The `Rust tests` gate's lines above its condition.
GATE_HEAD = "    needs: [test, commercial-platform-pg, sandbox-isolation]\n    runs-on: [self-hosted, linux, x64]\n    timeout-minutes: 5\n"

CI_PR_TRIGGER = "  pull_request:\n    branches:\n      - dev\n\n  # Run the pipeline"

# name -> (file, old, new). `old` must occur exactly once in the file.
MUTATIONS: dict[str, tuple[str, str, str]] = {
    # -- the policy: CI comes back on `agents` --
    "ci-on-push-to-agents-again": (
        CI,
        CI_PR_TRIGGER,
        "  push:\n    branches: [agents]\n" + CI_PR_TRIGGER,
    ),
    "ci-on-pull-requests-into-agents-again": (
        CI,
        CI_PR_TRIGGER,
        "  pull_request:\n    branches:\n      - dev\n      - agents\n\n  # Run the pipeline",
    ),
    "ci-on-push-to-the-promotion-branch": (
        CI,
        CI_PR_TRIGGER,
        "  push:\n    branches: ['agents-to-dev-*']\n" + CI_PR_TRIGGER,
    ),
    "nix-ci-on-push-to-agents": (
        NIX_CI,
        "  push:\n    branches: [dev]\n",
        "  push:\n    branches: [dev, agents]\n",
    ),
    "nix-ci-on-pull-requests-into-agents": (
        NIX_CI,
        "  pull_request:\n    branches: [dev]\n",
        "  pull_request:\n    branches: [dev, agents]\n",
    ),
    "durable-ha-on-push-to-agents": (
        DURABLE_HA,
        "  pull_request:\n    branches:\n      - dev\n  merge_group:\n",
        "  push:\n    branches:\n      - agents\n  pull_request:\n    branches:\n      - dev\n  merge_group:\n",
    ),
    # any workflow, through a glob, a missing filter or a forgotten ignore
    "badge-on-every-branch-push": (
        CI_BADGE,
        "    branches:\n      - dev\n",
        "    branches:\n      - '**'\n",
    ),
    "push-glob-matches-agents": (
        BACKSTORE,
        "  push:\n    branches: [dev]\n",
        "  push:\n    branches: [dev, 'agent*']\n",
    ),
    "negation-undone-by-a-later-pattern": (
        BACKSTORE,
        "  push:\n    branches: [dev]\n",
        "  push:\n    branches: ['!agents', '**']\n",
    ),
    "unfiltered-push-trigger": (
        RELEASE,
        "  push:\n    tags:\n      - 'v*'\n",
        "  push:\n",
    ),
    "branch-push-added-beside-tags": (
        RELEASE,
        "  push:\n    tags:\n      - 'v*'\n",
        "  push:\n    branches-ignore: [dev]\n    tags:\n      - 'v*'\n",
    ),
    "unfiltered-pull-request-target": (
        RELEASE,
        "  push:\n    tags:\n      - 'v*'\n",
        "  push:\n    tags:\n      - 'v*'\n  pull_request_target:\n",
    ),
    "pull-request-without-a-branch-filter": (
        EDITOR_MIRRORS,
        "    branches: [dev, stable]\n",
        "",
    ),
    "pull-request-ignore-misses-agents": (
        EDITOR_MIRRORS,
        "    branches: [dev, stable]\n",
        "    branches-ignore: [stable]\n",
    ),
    # -- the promotion PR and the hand-run stay --
    "ci-not-on-the-promotion-pr": (
        CI,
        CI_PR_TRIGGER,
        "  pull_request:\n    branches:\n      - stable\n\n  # Run the pipeline",
    ),
    "ci-pull-request-path-filtered": (
        CI,
        CI_PR_TRIGGER,
        "  pull_request:\n    branches:\n      - dev\n    paths-ignore:\n      - 'docs/**'\n\n  # Run the pipeline",
    ),
    "ci-not-dispatchable-by-hand": (CI, RemoveOnKey("workflow_dispatch"), ""),
    "hub-perf-gate-on-push-to-agents": (
        HUB_HOT_PATHS,
        "on:\n  pull_request:\n",
        "on:\n  push:\n    branches: [agents]\n  pull_request:\n",
    ),
    "durable-ha-leaves-the-merge-queue": (
        DURABLE_HA,
        "      - dev\n  merge_group:\n",
        "      - dev\n",
    ),
    # -- the gate's result handling --
    "gate-ignores-sandbox-isolation": (
        CI,
        '          if [ "${{ needs.sandbox-isolation.result }}" != "success" ]; then\n'
        '            echo "::error::sandbox-isolation failed (result: ${{ needs.sandbox-isolation.result }})"\n'
        "            exit 1\n"
        "          fi\n",
        '          echo "sandbox-isolation: ${{ needs.sandbox-isolation.result }}"\n',
    ),
    "gate-accepts-a-skipped-shard": (
        CI,
        '          if [ "${{ needs.test.result }}" != "success" ]; then\n',
        '          if [ "${{ needs.test.result }}" = "failure" ]; then\n',
    ),
    "gate-accepts-a-skipped-platform-leg": (
        CI,
        '          if [ "${{ needs.commercial-platform-pg.result }}" != "success" ]; then\n',
        '          if [ "${{ needs.commercial-platform-pg.result }}" = "failure" ]; then\n',
    ),
    "gate-skipped-when-a-leg-fails": (
        CI,
        GATE_HEAD + f"    if: {contract.GATE_IF}\n",
        GATE_HEAD,
    ),
    "gate-drops-the-isolation-dependency": (
        CI,
        GATE_HEAD + f"    if: {contract.GATE_IF}\n",
        "    needs: [test, commercial-platform-pg]\n    runs-on: [self-hosted, linux, x64]\n    timeout-minutes: 5\n"
        f"    if: {contract.GATE_IF}\n",
    ),
    # -- the one condition a coverage job may carry, exactly --
    "lint-condition-changed": (
        CI,
        f"  lint:\n    if: {contract.SAME_REPOSITORY}\n",
        "  lint:\n    if: github.event_name != 'pull_request' || github.event.pull_request.head.repo.owner.login == github.repository_owner\n",
    ),
    "gate-condition-without-always": (
        CI,
        GATE_HEAD + f"    if: {contract.GATE_IF}\n",
        GATE_HEAD + f"    if: {contract.SAME_REPOSITORY}\n",
    ),
    "test-matrix-condition-removed": (
        CI,
        f"  test-matrix:\n    if: {contract.SAME_REPOSITORY}\n",
        "  test-matrix:\n",
    ),
    "isolation-condition-extra-clause": (
        CI,
        f"  sandbox-isolation:\n    if: {contract.SAME_REPOSITORY}\n",
        f"  sandbox-isolation:\n    if: ({contract.SAME_REPOSITORY}) && (github.run_attempt == '1')\n",
    ),
    # -- the shard matrix --
    "no-linux-shard": (CI, "          LINUX_SHARDS=1\n", "          LINUX_SHARDS=0\n"),
    "linux-shard-allowed-to-fail": (
        CI,
        """"total":'$LINUX_SHARDS',"allowedToFail":false},'""",
        """"total":'$LINUX_SHARDS',"allowedToFail":true},'""",
    ),
    "shard-masks-failure-unconditionally": (
        CI,
        "    continue-on-error: ${{ matrix.allowedToFail }}\n",
        "    continue-on-error: true\n",
    ),
    "hosted-step-matches-no-shard": (
        CI,
        "        if: matrix.shard == 1 && matrix.name == 'x86_64-linux'\n        run: |\n          export AH_HOME=$(mktemp -d)\n          trap 'rm -rf \"$AH_HOME\"' EXIT\n          just test-ah-cli-integration-linux --locked --retries 0\n",
        "        if: matrix.shard == 2 && matrix.name == 'x86_64-linux'\n        run: |\n          export AH_HOME=$(mktemp -d)\n          trap 'rm -rf \"$AH_HOME\"' EXIT\n          just test-ah-cli-integration-linux --locked --retries 0\n",
    ),
    "hosted-step-masked": (
        CI,
        "        if: matrix.shard == 1 && matrix.name == 'x86_64-linux'\n        run: |\n          export AH_HOME=$(mktemp -d)\n          trap 'rm -rf \"$AH_HOME\"' EXIT\n          just test-ah-cli-integration-linux --locked --retries 0\n",
        "        if: matrix.shard == 1 && matrix.name == 'x86_64-linux'\n        continue-on-error: true\n        run: |\n          export AH_HOME=$(mktemp -d)\n          trap 'rm -rf \"$AH_HOME\"' EXIT\n          just test-ah-cli-integration-linux --locked --retries 0\n",
    ),
    # -- the isolation job --
    "sandboxed-suites-step-dropped": (
        CI,
        "      - name: Run sandboxed session suites\n        run: just test-sandboxed-session-suites-linux --locked --retries 0\n",
        "",
    ),
    "sandboxed-capture-step-dropped": (
        CI,
        "      - name: Run sandboxed request capture test\n        run: just test-sandboxed-capture-linux --locked --retries 0\n",
        "",
    ),
    "sandboxed-capture-logs-not-uploaded": (
        CI,
        "            crates/ah-command-trace-e2e-tests/target/test-logs/\n",
        "",
    ),
    "isolation-skips-allowed": (CI, "      AH_RUN_CI_SKIPPED_TESTS: '1'\n", ""),
    "zfs-list-without-pipefail": (
        CI,
        "          set -o pipefail\n          just list-sandbox-repository-boundary-zfs-tests | sed -n",
        "          just list-sandbox-repository-boundary-zfs-tests | sed -n",
    ),
    "isolation-upload-drops-the-single-profile-junit": (
        CI,
        "            target/nextest/default/junit.xml\n            target/nextest/single/junit.xml\n          if-no-files-found: ignore\n",
        "            target/nextest/default/junit.xml\n          if-no-files-found: ignore\n",
    ),
    "isolation-skip-records-not-uploaded": (
        CI,
        "          name: skipped-tests-sandbox-isolation\n",
        "          name: isolation-skips\n",
    ),
    "skipped-report-ignores-the-isolation-job": (
        CI,
        "    needs: [test, sandbox-isolation]\n",
        "    needs: [test]\n",
    ),
    # -- deploys and skip records --
    "deploys-follow-agents-ci-again": (
        DEPLOY_SITES,
        "    branches-ignore: [agents]\n",
        "    branches: [dev, '**']\n",
    ),
    "isolation-skips-land-in-the-crate-dir": (
        JUSTFILE,
        '    CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" {{CARGO_DEBUG_ENV}} "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run --no-fail-fast -p sandbox-fs',
        '    {{CARGO_DEBUG_ENV}} "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run --no-fail-fast -p sandbox-fs',
    ),
    "sandboxed-suites-wipe-the-isolation-skips": (
        JUSTFILE,
        "test-sandboxed-session-suites-linux *args:\n",
        "test-sandboxed-session-suites-linux *args: clean-ci-skipped-tests\n",
    ),
    "sandboxed-capture-wipes-the-isolation-skips": (
        JUSTFILE,
        "test-sandboxed-capture-linux *args:\n",
        "test-sandboxed-capture-linux *args: clean-ci-skipped-tests\n",
    ),
    # -- recipes and the ZFS list --
    "sandboxed-capture-may-run-nothing": (
        JUSTFILE,
        "-p ah-command-trace-e2e-tests --profile single --no-tests=fail --test transparent_capture_ahr",
        "-p ah-command-trace-e2e-tests --profile single --no-tests=pass --test transparent_capture_ahr",
    ),
    "sandboxed-capture-test-renamed": (
        contract.CAPTURE_SUITE,
        f"async fn {contract.CAPTURE_TEST}()",
        "async fn a_sandboxed_capture()",
    ),
    "zfs-recipe-without-the-cgroup-wrapper": (
        JUSTFILE,
        'test-sandbox-repository-boundary-zfs *args: clean-ci-skipped-tests\n    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/in-delegated-cgroup.sh" bash -c',
        'test-sandbox-repository-boundary-zfs *args: clean-ci-skipped-tests\n    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c',
    ),
    "sandboxed-recipe-without-the-cgroup-wrapper": (
        JUSTFILE,
        'test-sandboxed-session-suites-linux *args:\n    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" "{{root-dir}}/scripts/in-delegated-cgroup.sh" bash -c',
        'test-sandboxed-session-suites-linux *args:\n    "{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- "{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c',
    ),
    "zfs-list-excludes-one-more-test": (
        JUSTFILE,
        'SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS := "w6f_zfs_whole_workspace_is_writable|',
        'SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS := "w6f_zfs_whole_workspace_is_writable|w6a_git_metadata_is_bound|',
    ),
    "doc-list-drifts-from-the-variable": (
        DOC,
        "- `w6h_saved_branch_survives_source_changes`\n",
        "",
    ),
    # -- the wrapper's behaviour (its comment still says Delegate=yes) --
    "wrapper-is-a-plain-exec": (
        WRAPPER,
        'cgroup_fs="${AH_CGROUP_FS:-/sys/fs/cgroup}"\n',
        'exec "$@"\ncgroup_fs="${AH_CGROUP_FS:-/sys/fs/cgroup}"\n',
    ),
    "wrapper-degrades-instead-of-failing": (
        WRAPPER,
        "MSG\nexit 1\n",
        'MSG\nexec "$@"\n',
    ),
    "wrapper-drops-delegation": (
        WRAPPER,
        '  exec systemd-run --user --scope --quiet -p Delegate=yes -- "$@"\n',
        '  exec systemd-run --user --scope --quiet -- "$@"\n',
    ),
    "wrapper-drops-the-user-manager": (
        WRAPPER,
        '  exec systemd-run --user --scope --quiet -p Delegate=yes -- "$@"\n',
        '  exec systemd-run --scope --quiet -p Delegate=yes -- "$@"\n',
    ),
    "wrapper-rewrites-the-command": (
        WRAPPER,
        '  exec systemd-run --user --scope --quiet -p Delegate=yes -- "$@"\n',
        '  exec systemd-run --user --scope --quiet -p Delegate=yes -- $*\n',
    ),
    # -- the prerequisite script (its comment still names slirp4netns) --
    "prereqs-drop-slirp4netns": (
        PREREQS,
        "for tool in python3 setsid unshare sleep sh slirp4netns; do\n",
        "for tool in python3 setsid unshare sleep sh; do\n",
    ),
    "prereqs-exit-zero": (
        PREREQS,
        '  echo "Linux sandbox isolation prerequisites are missing; see docs/Sandbox-Isolation-Testing.md" >&2\n  exit 1\n',
        '  echo "Linux sandbox isolation prerequisites are missing; see docs/Sandbox-Isolation-Testing.md" >&2\n  exit 0\n',
    ),
    # -- the contract itself is skipped in lint --
    "lint-does-not-run-the-contract": (
        CI,
        "      - name: Verify agents-branch CI policy\n        run: just test-agents-branch-ci-contract\n",
        "      - name: Verify agents-branch CI policy\n        if: false\n        run: just test-agents-branch-ci-contract\n",
    ),
    "wrapper-test-skips-the-mutations": (
        "tests/agents-branch-ci-contract-test",
        'if ! python3 "${root}/tests/agents_branch_ci_contract_mutations.py" "$1"',
        'if false && ! python3 "${root}/tests/agents_branch_ci_contract_mutations.py" "$1"',
    ),
}

# Mutations that must be refused for one specific reason: the contract's message must contain this text, so a
# refusal for an unrelated reason does not count as proof.
EXPECTED_REFUSALS: dict[str, str] = {
    "lint-condition-changed": "lint: cannot conditionally skip coverage; the only condition allowed is exactly ",
    "gate-condition-without-always": "rust-tests: the gate inspects failed legs, so its condition is exactly ",
    "isolation-condition-extra-clause": (
        "sandbox-isolation: cannot conditionally skip coverage; the only condition allowed is exactly "
    ),
    "test-matrix-condition-removed": "test-matrix: cannot conditionally skip coverage; the only condition allowed is exactly ",
}


def copy_fixture(root: Path, into: Path) -> None:
    for relative in FIXTURE_FILES:
        source = root / relative
        target = into / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)


def remove_on_key(text: str, key: str) -> str | None:
    lines = text.splitlines(keepends=True)
    starts = [index for index, line in enumerate(lines) if line.rstrip("\n") == f"  {key}:"]
    if len(starts) != 1:
        return None
    start = end = starts[0]
    while start > 0 and lines[start - 1].startswith("  #"):
        start -= 1
    end += 1
    while end < len(lines) and (not lines[end].strip() or len(lines[end]) - len(lines[end].lstrip(" ")) > 2):
        end += 1
    return "".join(lines[:start] + lines[end:])


def mutate(tree: Path, name: str) -> None:
    relative, old, new = MUTATIONS[name]
    path = tree / relative
    text = path.read_text(encoding="utf-8")
    if isinstance(old, RemoveOnKey):
        mutated = remove_on_key(text, old)
        if mutated is None:
            raise HarnessError(f"harness error: mutation {name!r}: no single `on:` key {old!r} in {relative}")
    elif text.count(old) != 1:
        raise HarnessError(
            f"harness error: mutation {name!r}: expected one occurrence of {old!r} in {relative}, found {text.count(old)}"
        )
    else:
        mutated = text.replace(old, new, 1)
    if relative.endswith((".yml", ".yaml")):
        try:
            yaml.load(mutated, Loader=yaml.BaseLoader)
        except yaml.YAMLError as error:
            first = str(error).splitlines()[0]
            raise HarnessError(
                f"harness error: mutation {name!r} leaves {relative} unparsable YAML ({first}); "
                "it must change what the workflow means, not break its syntax"
            ) from error
    path.write_text(mutated, encoding="utf-8")


def main(argv: list[str]) -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("just", help="path to the just executable")
    parser.add_argument("--root", type=Path, default=ROOT, help="repository root whose files are mutated")
    parser.add_argument("--only", action="append", default=[], help="run only this mutation (repeatable)")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    unknown = set(args.only) - set(MUTATIONS)
    if unknown:
        parser.error(f"unknown mutation(s): {sorted(unknown)}")
    names = args.only or list(MUTATIONS)

    scratch = Path(tempfile.mkdtemp(prefix="mutations.", dir=contract.scratch_parent(root)))
    try:
        pristine = scratch / "pristine"
        copy_fixture(root, pristine)
        contract.check(pristine, args.just)

        rejected = 0
        for name in names:
            tree = scratch / name
            copy_fixture(root, tree)
            mutate(tree, name)
            try:
                contract.check(tree, args.just)
            except contract.ContractError as error:
                expected = EXPECTED_REFUSALS.get(name)
                if expected is not None and expected not in str(error):
                    raise SystemExit(
                        f"mutation {name!r} was refused for another reason: {str(error).splitlines()[0]}"
                    ) from error
                rejected += 1
                print(f"rejected {name}: {str(error).splitlines()[0]}")
                shutil.rmtree(tree, ignore_errors=True)
                continue
            raise SystemExit(f"mutation {name!r} was accepted by the contract")
        print(f"{rejected} hostile mutations rejected, the unmutated copy accepted")
    finally:
        if "AH_KEEP_MUTATION_TREES" not in os.environ:
            shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    main(sys.argv[1:])
