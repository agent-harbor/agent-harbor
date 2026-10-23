#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Prove tests/agents_branch_ci_contract.py by mutation.

Each entry below is a change the contract exists to reject: the kind that
reads as a harmless edit (one `if:` line, one shard count, one `exec`) and
turns the agents-branch coverage into nothing. The harness copies the files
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

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agents_branch_ci_contract as contract  # noqa: E402


ROOT = contract.DEFAULT_ROOT

CI = ".github/workflows/ci.yml"
NIX_CI = ".github/workflows/nix-ci.yml"
DURABLE_HA = ".github/workflows/durable-ha-ci.yml"
JUSTFILE = "Justfile"
WRAPPER = "scripts/in-delegated-cgroup.sh"
PREREQS = "scripts/check-sandbox-isolation-prereqs.sh"
DOC = contract.ZFS_DOC
DEPLOY_SITES = ".github/workflows/deploy-sites.yml"

# Everything the contract reads, relative to the repository root.
FIXTURE_FILES = (
    CI, NIX_CI, DURABLE_HA, JUSTFILE, WRAPPER, PREREQS, DOC, DEPLOY_SITES,
    "tests/agents-branch-ci-contract-test",
    *(f"crates/ah-cli/tests/{suite}.rs" for suite in contract.HOSTED_SUITES + ("sandbox_repository_boundary",)),
)

PUSH_GATE_LINE = f"    if: {contract.PUSH_GATE}\n"

# name -> (file, old, new). `old` must occur exactly once in the file.
MUTATIONS: dict[str, tuple[str, str, str]] = {
    # -- triggers: the branch is untested again --
    "ci-not-on-push-to-agents": (
        CI,
        "  push:\n    branches:\n      - agents\n",
        "",
    ),
    "ci-not-on-pull-requests-into-agents": (
        CI,
        "  pull_request:\n    branches:\n      - dev\n      - agents\n",
        "  pull_request:\n    branches:\n      - dev\n",
    ),
    "ci-push-path-filtered": (
        CI,
        "  push:\n    branches:\n      - agents\n",
        "  push:\n    branches:\n      - agents\n    paths-ignore:\n      - 'docs/**'\n",
    ),
    # -- the other workflows are pulled onto push (deploy, kvm) --
    "nix-ci-deploys-on-push-to-agents": (
        NIX_CI,
        "  push:\n    branches: [dev]\n",
        "  push:\n    branches: [dev, agents]\n",
    ),
    "nix-ci-not-on-pull-requests-into-agents": (
        NIX_CI,
        "  pull_request:\n    branches: [dev, agents]\n",
        "  pull_request:\n    branches: [dev]\n",
    ),
    "durable-ha-kvm-on-push-to-agents": (
        DURABLE_HA,
        "  pull_request:\n    branches:\n      - dev\n      - agents\n  merge_group:\n",
        "  push:\n    branches:\n      - agents\n  pull_request:\n    branches:\n      - dev\n      - agents\n  merge_group:\n",
    ),
    # -- attribution: push runs cancel each other --
    "ci-cancels-push-runs": (
        CI,
        "  cancel-in-progress: ${{ github.event_name != 'push' }}\n",
        "  cancel-in-progress: true\n",
    ),
    "ci-push-runs-share-the-branch-group": (
        CI,
        "${{ github.event.pull_request.number || (github.event_name == 'push' && github.sha) || github.ref }}",
        "${{ github.event.pull_request.number || github.ref }}",
    ),
    # -- cost: an expensive job joins the push set --
    "webui-on-push": (
        CI,
        "  webui:\n    # Not on pushes to `agents`; see the `push` trigger above.\n" + PUSH_GATE_LINE,
        "  webui:\n",
    ),
    "platform-leg-on-push": (
        CI,
        "    # skipped on push and requires it everywhere else.\n" + PUSH_GATE_LINE,
        "    # skipped on push and requires it everywhere else.\n",
    ),
    "typescript-on-push": (
        CI,
        "  typescript:\n    # Not on pushes to `agents`; see the `push` trigger above.\n" + PUSH_GATE_LINE,
        "  typescript:\n",
    ),
    "new-job-without-a-gate": (
        CI,
        "  commitlint:\n",
        "  nightly-soak:\n    runs-on: [self-hosted, linux, x64]\n    steps:\n      - run: just test-all\n\n  commitlint:\n",
    ),
    "dependent-job-overrides-the-skip": (
        CI,
        "  verify-deb-packages:\n",
        "  verify-deb-packages:\n    if: always()\n",
    ),
    # -- the always-on set is gated after all --
    "sandbox-isolation-off-push": (
        CI,
        "  sandbox-isolation:\n",
        "  sandbox-isolation:\n" + PUSH_GATE_LINE,
    ),
    # Anchored on the job key alone, as `sandbox-isolation` above is: the
    # `runs-on` line used to be part of this fixture, and when `lint` gained
    # the `bare-metal` capacity label the fixture stopped matching, so the
    # harness raised instead of testing that an `if:`-gated `lint` is
    # rejected. The labels are a capacity decision and will change again.
    "lint-off-push": (
        CI,
        "  lint:\n",
        "  lint:\n" + PUSH_GATE_LINE,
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
    "gate-accepts-a-skipped-platform-leg-on-pull-requests": (
        CI,
        '          elif [ "$platform" != "success" ]; then\n',
        '          elif [ "$platform" = "failure" ]; then\n',
    ),
    "gate-accepts-a-failed-platform-leg-on-push": (
        CI,
        '            if [ "$platform" != "success" ] && [ "$platform" != "skipped" ]; then\n',
        '            if [ "$platform" = "cancelled" ]; then\n',
    ),
    "gate-drops-the-isolation-dependency": (
        CI,
        "    needs: [test, commercial-platform-pg, sandbox-isolation]\n    runs-on: [self-hosted, linux, x64]\n    timeout-minutes: 5\n    if: always()\n",
        "    needs: [test, commercial-platform-pg]\n    runs-on: [self-hosted, linux, x64]\n    timeout-minutes: 5\n    if: always()\n",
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
        '    CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run --no-fail-fast -p sandbox-fs',
        '    "{{root-dir}}/scripts/run-test-suite.sh" cargo nextest run --no-fail-fast -p sandbox-fs',
    ),
    "sandboxed-suites-wipe-the-isolation-skips": (
        JUSTFILE,
        "test-sandboxed-session-suites-linux *args:\n",
        "test-sandboxed-session-suites-linux *args: clean-ci-skipped-tests\n",
    ),
    # -- recipes and the ZFS list --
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
        "      - name: Verify agents-branch CI coverage\n        run: just test-agents-branch-ci-contract\n",
        "      - name: Verify agents-branch CI coverage\n        if: false\n        run: just test-agents-branch-ci-contract\n",
    ),
    "wrapper-test-skips-the-mutations": (
        "tests/agents-branch-ci-contract-test",
        'if ! python3 "${root}/tests/agents_branch_ci_contract_mutations.py" "$1"',
        'if false && ! python3 "${root}/tests/agents_branch_ci_contract_mutations.py" "$1"',
    ),
}


def copy_fixture(root: Path, into: Path) -> None:
    for relative in FIXTURE_FILES:
        source = root / relative
        target = into / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, target)


def mutate(tree: Path, name: str) -> None:
    relative, old, new = MUTATIONS[name]
    path = tree / relative
    text = path.read_text(encoding="utf-8")
    if text.count(old) != 1:
        raise RuntimeError(f"{name}: mutation fixture expected one occurrence of {old!r} in {relative}, found {text.count(old)}")
    path.write_text(text.replace(old, new, 1), encoding="utf-8")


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
