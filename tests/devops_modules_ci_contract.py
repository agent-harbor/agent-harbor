#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Contract tests for the shared CI source and benchmark workflow."""

from __future__ import annotations

import ast
import copy
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_DIR = ROOT / ".github" / "workflows"
BENCHMARK_WORKFLOW = WORKFLOW_DIR / "benchmarks.yml"
CI_WORKFLOW = WORKFLOW_DIR / "ci.yml"
FLAKE = ROOT / "flake.nix"
FLAKE_LOCK = ROOT / "flake.lock"
JUSTFILE = ROOT / "Justfile"
BENCHMARK_RUNNER = ROOT / "scripts" / "run-ci-benchmarks.sh"
CONTRACT_RUNNER = ROOT / "tests" / "devops-modules-ci-contract-test"
RECLAIM_SCRIPT = ROOT / "scripts" / "ci-reclaim-nix-store.sh"
PLATFORM_IDENTITY_ORACLES = (
    ROOT / "tests" / "ah_migrate_reproducibility_contract.py",
    ROOT / "tests" / "nix_flake_output_contract.py",
)

SETUP_ACTION = "uses: metacraft-labs/devops-modules/.github/setup-nix@dev"
OLD_ACTION_PREFIX = "metacraft-labs/nixos-modules/.github/"
# Kept in step with tests/attic_workflow_contract.py's EXPECTED_CALLERS, which
# owns the reviewed per-workflow breakdown of these calls.
# 59 since TPWI M28 unit 4 added sdk-release.yml, whose one `measure` job needs
# the devshell to run `just sdk-release` (yarn + cargo).
# 60 since the migration dev-promotion gate added migration-promotion-gate.yml,
# whose one job needs the devshell for the range check. Reviewed as the sibling
# contract requires: it passes only `attic-token` (the PULL-only
# ATTIC_PULL_TOKEN), `trusted-public-keys` and `substituters` -- plus
# `devshell`, which is not an attic input and which 17 reviewed calls already
# pass -- neither `attic-cache` nor `attic-endpoint`, and no retired Cachix
# marker.
# 59 since IS-M2: release.yml's generate-install-script only bundles install/
# (bash and sed, no store paths to evaluate) and no longer sets up Nix.
# 57 since the end-user Docker image was discontinued (19179fda70c3): release.yml
# lost build-docker-amd64 and build-docker-arm64, one setup-nix call each.
# Removing calls narrows the reviewed surface; nothing new needs review.
# 58 since BPP-M4 (a): fleet-pin-sign-macos.yml (PKG-AREQ9) sets up Nix once,
# with the read-only attic inputs, nix-github-token and devshell, as
# release.yml's build-macos does.
# 59 since hub-hot-paths.yml (69b801123b2, "ci(hub-hot-paths): report-only p99
# regression gate for the hub harness") sets up Nix once. Reviewed as the
# sibling contract requires: its single call passes only `attic-token` (the
# PULL-only ATTIC_PULL_TOKEN), `trusted-public-keys`, `substituters` and
# `devshell` -- no `attic-cache`, no `attic-endpoint`, and no retired Cachix
# marker, i.e. the same read-only shape the reviewed calls above pass. That
# workflow landed 2026-11-25 without moving this constant, so `expected 58
# exact setup-nix calls, found 59` was red on BOTH `agents` (cfb6ad19b8) and
# `origin/agents` (ad93664c45), measured 2026-11-26. Adding a caller widens the
# reviewed surface, which is why the input set is recorded here rather than the
# count alone.
# 60 since ct-test-kit.yml (the CodeTracer test kit) sets up Nix once. Reviewed
# as the sibling contract requires: its single call passes only `attic-token`
# (the PULL-only ATTIC_PULL_TOKEN), `trusted-public-keys`, `substituters` and
# `devshell` -- no `attic-cache`, no `attic-endpoint`, and no retired Cachix
# marker.
# 61 since release.yml's `verify-linux-repo-signing` sets up Nix once. Reviewed in
# the same way: its call passes the same four read-only inputs and nothing else.
EXPECTED_SETUP_CALLS = 61

# The runner housekeeping steps reclaim the store through
# scripts/ci-reclaim-nix-store.sh, which calls `nix-collect-garbage` only when
# the disk is low and never lets a failed reclamation fail the build. No
# workflow calls it directly: the runners share their host's store, so an
# unconditional per-job GC walked the whole host store on every job (see the
# script's header). The script tolerates a failed collection by design. That resilience has a cost: a MISSPELLED FLAG is swallowed
# too, so the garbage collection silently never happens and the runners slowly
# fill up while CI still reports the step green. That is exactly what happened
# with `--older-than`, which no Nix release has ever accepted -- the runners
# (Nix 2.32.8) answered `error: unrecognised flag '--older-than'` on every
# build for as long as the typo survived, with no red signal anywhere.
#
# So the accepted flags are pinned here from the documented synopsis:
#   nix-collect-garbage [--delete-old] [-d] [--delete-older-than period]
#                       [--max-freed bytes] [--dry-run]
# https://nix.dev/manual/nix/2.32/command-ref/nix-collect-garbage
GC_COMMAND = "nix-collect-garbage"
GC_ALLOWED_FLAGS = frozenset(
    {"--delete-old", "-d", "--delete-older-than", "--max-freed", "--dry-run"}
)
EXPECTED_PLATFORM_REV = "bb4b31a1c9e79f932232b2ec17efaca1dd2e25b7"
EXPECTED_PLATFORM_LOCKED_IDENTITY = {
    "lastModified": 1797595570,
    "narHash": "sha256-JTRjcCdPopBbYQbcra0HOicXX6QNDdKPgwjrQjIaiAw=",
    "owner": "agent-harbor",
    "repo": "platform",
    "rev": EXPECTED_PLATFORM_REV,
    "type": "github",
}
EXPECTED_PLATFORM_ORIGINAL_IDENTITY = {
    "owner": "agent-harbor",
    "ref": "dev",
    "repo": "platform",
    "type": "github",
}
EXPECTED_LOCKED_IDENTITY = {
    "lastModified": 1791708017,
    "narHash": "sha256-s4penoPeF3ue7CYvkZErsBLencaUdApfAK2ml/mHgW8=",
    "owner": "metacraft-labs",
    "repo": "devops-modules",
    "rev": "43536112b2ac7d4eced68a8104fd6f5cd7915dd9",
    "type": "github",
}
EXPECTED_ORIGINAL_IDENTITY = {
    "owner": "metacraft-labs",
    "repo": "devops-modules",
    "type": "github",
}
# The benchmark workflow must route every toolchain call through a Just recipe
# instead of invoking Cargo or Python itself. The token may not be PRECEDED by a
# word character or a hyphen, so a hyphenated *recipe name* such as
# `just sweep-cargo-target` -- which is the routing this contract demands -- is
# not mistaken for a bare invocation, while `cargo`, `cargo build`,
# `cargo-nextest`, `./cargo`, `/usr/bin/python3`, `python` and `python3` all
# still match and are still rejected. The trailing `\b` is what keeps
# `cargo-nextest` caught: a command may END in a hyphenated suffix, it may not
# BEGIN with one.
BARE_TOOLCHAIN_INVOCATION = re.compile(r"(?<![\w-])(?:cargo|python3?)\b")
EXPECTED_SETUP_INPUTS = {
    "attic-token": "${{ secrets.ATTIC_PULL_TOKEN }}",
    "trusted-public-keys": "${{ vars.ATTIC_TRUSTED_PUBLIC_KEY }}",
    "substituters": "${{ vars.ATTIC_SUBSTITUTER }}",
    "devshell": "default",
}
EXPECTED_BENCHMARK_ENV = {
    "AH_BENCHMARK_RUNS": "${{ inputs.runs || '5' }}",
    "AH_BENCHMARK_PROJECTS": "${{ inputs.projects || '' }}",
    "AH_BENCHMARK_CONFIGS": "${{ inputs.configs || '' }}",
}


class ContractError(AssertionError):
    """Raised when a source or executable contract is violated."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def indentation(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def job_block(text: str, name: str, source: str) -> str:
    lines = text.splitlines()
    starts = [
        index
        for index, line in enumerate(lines)
        if indentation(line) == 2 and line.strip() == f"{name}:"
    ]
    require(len(starts) == 1, f"{source}: expected exactly one {name!r} job")
    start = starts[0]
    end = start + 1
    while end < len(lines):
        line = lines[end]
        if line.strip() and indentation(line) <= 2:
            break
        end += 1
    return "\n".join(lines[start:end])


def step_block(text: str, name: str, source: str) -> str:
    lines = text.splitlines()
    marker = f"- name: {name}"
    starts = [index for index, line in enumerate(lines) if line.strip() == marker]
    require(len(starts) == 1, f"{source}: expected exactly one step named {name!r}")
    start = starts[0]
    step_indent = indentation(lines[start])
    end = start + 1
    while end < len(lines):
        line = lines[end]
        if line.strip().startswith("- ") and indentation(line) == step_indent:
            break
        end += 1
    return "\n".join(lines[start:end])


def mapping_from_section(block: str, section: str, source: str) -> dict[str, str]:
    lines = block.splitlines()
    starts = [
        index for index, line in enumerate(lines) if line.strip() == f"{section}:"
    ]
    require(len(starts) == 1, f"{source}: expected exactly one {section!r} mapping")
    start = starts[0]
    base_indent = indentation(lines[start])
    result: dict[str, str] = {}
    for line in lines[start + 1 :]:
        if line.strip() and indentation(line) <= base_indent:
            break
        if line.strip() and indentation(line) == base_indent + 2:
            key, separator, value = line.strip().partition(":")
            require(separator == ":", f"{source}: malformed {section} entry")
            require(key not in result, f"{source}: duplicate {section} key {key}")
            result[key] = value.strip()
    return result


def recipe_body(text: str, name: str) -> list[str]:
    lines = text.splitlines()
    starts = [index for index, line in enumerate(lines) if line == f"{name}:"]
    require(len(starts) == 1, f"Justfile: expected exactly one {name!r} recipe")
    body: list[str] = []
    for line in lines[starts[0] + 1 :]:
        if line and not line[0].isspace():
            break
        if line.strip():
            body.append(line.strip())
    require(body, f"Justfile: {name!r} recipe is empty")
    return body


def source_for(path: Path, overrides: dict[Path, str]) -> str:
    return overrides.get(path, read(path))


def effective_platform_revision() -> str:
    """Bind the committed gitlink and, when present, its exact checkout HEAD."""

    def git_revision(command: list[str], diagnostic: str) -> str:
        try:
            result = subprocess.run(
                command,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )
        except OSError as error:
            raise ContractError(diagnostic) from error
        revision = result.stdout.strip()
        require(
            result.returncode == 0 and re.fullmatch(r"[0-9a-f]{40}", revision) is not None,
            diagnostic,
        )
        return revision

    gitlink = git_revision(
        ["git", "-C", str(ROOT), "rev-parse", "HEAD:platform"],
        "cannot resolve committed platform gitlink",
    )
    require(
        gitlink == EXPECTED_PLATFORM_REV,
        "committed platform gitlink differs from reviewed lock revision",
    )
    platform = ROOT / "platform"
    if (platform / ".git").exists():
        checkout_head = git_revision(
            ["git", "-C", str(platform), "rev-parse", "HEAD"],
            "cannot resolve platform checkout HEAD",
        )
        require(
            checkout_head == gitlink,
            "platform checkout HEAD differs from committed gitlink",
        )
    return gitlink


def validate_sources(overrides: dict[Path, str] | None = None) -> None:
    overrides = overrides or {}
    workflow_sources = {
        path: source_for(path, overrides) for path in WORKFLOW_DIR.glob("*.yml")
    }
    benchmark = workflow_sources[BENCHMARK_WORKFLOW]
    ci = workflow_sources[CI_WORKFLOW]
    flake = source_for(FLAKE, overrides)
    lock_text = source_for(FLAKE_LOCK, overrides)
    justfile = source_for(JUSTFILE, overrides)
    benchmark_runner = source_for(BENCHMARK_RUNNER, overrides)
    contract_runner = source_for(CONTRACT_RUNNER, overrides)

    require(
        all(OLD_ACTION_PREFIX not in text for text in workflow_sources.values()),
        "an executable workflow still references the retired shared repository",
    )
    setup_calls = sum(text.count(SETUP_ACTION) for text in workflow_sources.values())
    require(
        setup_calls == EXPECTED_SETUP_CALLS,
        f"expected {EXPECTED_SETUP_CALLS} exact setup-nix calls, found {setup_calls}",
    )

    # Workflows reclaim through the script, never by calling the GC
    # themselves: on a shared host store a direct call is a full walk of the
    # host's store on every job.
    for path, text in sorted(workflow_sources.items(), key=lambda item: item[0].name):
        for number, line in enumerate(text.splitlines(), start=1):
            require(
                not re.search(rf"(?<![\w-]){GC_COMMAND}(?![\w-])", line),
                f"{path.name}:{number}: calls {GC_COMMAND} directly; reclaim "
                f"through {RECLAIM_SCRIPT.relative_to(ROOT)}, which collects "
                f"only when the shared store is short of space",
            )

    # The reclaim script tolerates a failed `nix-collect-garbage`, so a bogus
    # flag cannot fail the step -- it just silently turns reclamation into a
    # no-op. Validate the flags statically instead, naming the offender and the
    # accepted set so the fix is obvious from the message alone.
    reclaim_script = source_for(RECLAIM_SCRIPT, overrides)
    gc_calls = 0
    for number, line in enumerate(reclaim_script.splitlines(), start=1):
        if line.lstrip().startswith("#"):
            continue
        # Only the command itself: at the start of a command, not a mention
        # inside a message such as the script's own warning.
        match = re.search(
            rf"(?:^|[;&|!]|\bif|\bthen)\s*{GC_COMMAND}\s(?P<args>[^;|&]*)", line
        )
        if match is None:
            continue
        gc_calls += 1
        for token in match.group("args").split():
            if not token.startswith("-"):
                continue
            flag = token.split("=", 1)[0]
            require(
                flag in GC_ALLOWED_FLAGS,
                f"{RECLAIM_SCRIPT.name}:{number}: {GC_COMMAND} got unsupported "
                f"flag {flag!r}; Nix accepts only "
                f"{', '.join(sorted(GC_ALLOWED_FLAGS))}. The script tolerates "
                f"a failed collection, so Nix's own 'unrecognised flag' "
                f"error CANNOT fail the step -- reclamation would silently "
                f"become a no-op. Did you mean '--delete-older-than'?",
            )
    require(
        gc_calls >= 1,
        f"{RECLAIM_SCRIPT.name} must call {GC_COMMAND}, or nothing reclaims a full store",
    )

    # Both spellings of ONE declaration, because the property is about the input
    # and not about its formatting. `flake.nix` declares it as an attribute set
    #
    #     nixos-modules = {
    #       url = "github:metacraft-labs/devops-modules";
    #       inputs.reprobuild.follows = "";
    #     };
    #
    # which is semantically identical to `nixos-modules.url = "...";` -- the key
    # is still `nixos-modules`, which is what every `follows` and call site is
    # keyed on, and it still selects devops-modules once. The single-line literal
    # alone was red on `agents` AND on `origin/agents` (measured 2026-11-27 at
    # ad93664c45: flake.nix:105 carries the attribute-set form upstream too), so
    # this check was reporting a formatting change as a lost input. Counting both
    # forms and still requiring EXACTLY ONE keeps the property intact: a second
    # declaration, or a renamed key, still fails.
    nixos_modules_selections = flake.count(
        'nixos-modules.url = "github:metacraft-labs/devops-modules";'
    ) + len(
        re.findall(
            r'nixos-modules\s*=\s*\{[^{}]*?url\s*=\s*'
            r'"github:metacraft-labs/devops-modules";',
            flake,
            re.S,
        )
    )
    require(
        nixos_modules_selections == 1,
        "flake input must retain its key while selecting devops-modules exactly once",
    )
    require(
        "github:metacraft-labs/nixos-modules" not in flake,
        "flake still names the retired repository",
    )
    require(
        'nixpkgs.follows = "nixos-modules/nixpkgs-unstable";' in flake,
        "shared input rename must not change the established flake input key",
    )
    try:
        lock = json.loads(lock_text)
        node = lock["nodes"]["nixos-modules"]
    except (KeyError, TypeError, json.JSONDecodeError) as error:
        raise ContractError(
            f"flake.lock lost its nixos-modules input node: {error}"
        ) from error
    require(
        lock["nodes"]["root"]["inputs"]["nixos-modules"] == "nixos-modules",
        "flake.lock root must retain the established nixos-modules input key",
    )
    actual_locked = {key: node["locked"].get(key) for key in EXPECTED_LOCKED_IDENTITY}
    require(
        actual_locked == EXPECTED_LOCKED_IDENTITY,
        f"shared locked identity drifted: {actual_locked}",
    )
    require(
        node.get("original") == EXPECTED_ORIGINAL_IDENTITY,
        f"shared original identity drifted: {node.get('original')}",
    )
    platform_node = lock["nodes"].get("platform")
    require(isinstance(platform_node, dict), "flake.lock lost its platform input node")
    require(
        platform_node.get("locked") == EXPECTED_PLATFORM_LOCKED_IDENTITY,
        f"platform locked identity drifted: {platform_node.get('locked')}",
    )
    require(
        platform_node.get("original") == EXPECTED_PLATFORM_ORIGINAL_IDENTITY,
        f"platform original identity drifted: {platform_node.get('original')}",
    )
    require(
        lock["nodes"]["root"]["inputs"].get("platform") == "platform",
        "flake.lock root must retain the established platform input key",
    )
    require(
        effective_platform_revision() == EXPECTED_PLATFORM_REV,
        "platform submodule and Nix input must consume the exact landed dev revision",
    )
    # A lock/gitlink-only bump previously stranded the executable Nix fixture
    # oracle. Parse literal review constants, never execute or trust whatever
    # identity a candidate lock or module computes for itself.
    for oracle in PLATFORM_IDENTITY_ORACLES:
        assignments = {}
        for node in ast.parse(source_for(oracle, overrides)).body:
            if isinstance(node, ast.Assign) and len(node.targets) == 1:
                target = node.targets[0]
                if isinstance(target, ast.Name) and target.id in (
                    "PLATFORM_REV", "PLATFORM_NAR", "PLATFORM_LAST_MODIFIED"
                ):
                    require(target.id not in assignments, "duplicate platform review constant")
                    require(isinstance(node.value, ast.Constant), "platform review constant must be literal")
                    assignments[target.id] = node.value.value
        require(
            assignments == {
                "PLATFORM_REV": EXPECTED_PLATFORM_REV,
                "PLATFORM_NAR": EXPECTED_PLATFORM_LOCKED_IDENTITY["narHash"],
                "PLATFORM_LAST_MODIFIED": EXPECTED_PLATFORM_LOCKED_IDENTITY["lastModified"],
            },
            f"platform executable review identity drifted: {oracle.name}",
        )

    bench_job = job_block(benchmark, "bench", "benchmarks.yml")
    token = step_block(
        bench_job, "Generate token for internal submodules", "benchmarks.yml/bench"
    )
    checkout = step_block(
        bench_job, "Checkout code with internal submodules", "benchmarks.yml/bench"
    )
    setup = step_block(bench_job, "Setup Nix", "benchmarks.yml/bench")
    build = step_block(bench_job, "Build release binaries", "benchmarks.yml/bench")
    throughput = step_block(
        bench_job, "Run Rust throughput contracts", "benchmarks.yml/bench"
    )
    run_benchmarks = step_block(bench_job, "Run benchmarks", "benchmarks.yml/bench")
    require(
        bench_job.index(token)
        < bench_job.index(checkout)
        < bench_job.index(setup)
        < bench_job.index(build)
        < bench_job.index(throughput)
        < bench_job.index(run_benchmarks),
        "checkout, Nix setup, build, throughput test, and benchmark steps are "
        "out of order",
    )
    token_lines = [line.strip() for line in token.splitlines() if line.strip()]
    required_token_lines = (
        "id: submodule-token",
        "uses: actions/create-github-app-token@v3",
        "app-id: ${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}",
        "private-key: ${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}",
        "owner: ${{ github.repository_owner }}",
        "repositories: |",
        "agent-harbor",
        "agent-harbor-public",
        "platform",
        "permission-contents: read",
    )
    for line in required_token_lines:
        require(
            token_lines.count(line) == 1,
            f"benchmark submodule token step must contain {line!r} exactly once",
        )
    repositories_index = token_lines.index("repositories: |")
    permission_index = token_lines.index("permission-contents: read")
    require(
        token_lines[repositories_index + 1 : permission_index]
        == ["agent-harbor", "agent-harbor-public", "platform"],
        "benchmark submodule token repository scope changed",
    )
    require(
        [line.strip() for line in checkout.splitlines() if line.strip()]
        == [
            "- name: Checkout code with internal submodules",
            "uses: actions/checkout@v5",
            "with:",
            "submodules: recursive",
            "token: ${{ steps.submodule-token.outputs.token }}",
            "persist-credentials: false",
        ],
        "benchmark checkout must consume and discard the read-only submodule token",
    )
    require(
        bench_job.count("${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}") == 1
        and bench_job.count("${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}") == 1
        and bench_job.count("${{ steps.submodule-token.outputs.token }}") == 1,
        "benchmark submodule credentials escaped their token and checkout steps",
    )
    require(setup.count(SETUP_ACTION) == 1, "benchmark must use the exact setup action")
    require(
        mapping_from_section(setup, "with", "benchmarks.yml/Setup Nix")
        == EXPECTED_SETUP_INPUTS,
        "benchmark Setup Nix inputs were weakened",
    )
    require(
        [line.strip() for line in build.splitlines() if line.strip()]
        == ["- name: Build release binaries", "run: just ci-benchmark-build"],
        "benchmark build must enter through its canonical Just recipe",
    )
    require(
        [line.strip() for line in throughput.splitlines() if line.strip()]
        == [
            "- name: Run Rust throughput contracts",
            "run: just test-benchmark-throughput-contracts",
        ],
        "throughput contract must enter through its guarded Just recipe",
    )
    require(
        mapping_from_section(run_benchmarks, "env", "benchmarks.yml/Run benchmarks")
        == EXPECTED_BENCHMARK_ENV,
        "benchmark inputs must cross the workflow boundary through the exact env map",
    )
    require(
        [
            line.strip()
            for line in run_benchmarks.splitlines()
            if line.strip().startswith("run:")
        ]
        == ["run: just ci-benchmark-run"],
        "benchmark execution must enter through its canonical Just recipe",
    )
    require(
        "${{ inputs."
        not in "\n".join(
            line for line in run_benchmarks.splitlines() if "AH_BENCHMARK_" not in line
        ),
        "workflow input expression reached benchmark command text",
    )
    require(
        BARE_TOOLCHAIN_INVOCATION.search(benchmark) is None,
        "benchmark workflow must not invoke bare Cargo or Python",
    )
    require(
        "continue-on-error" not in bench_job,
        "benchmark job must fail closed without continue-on-error",
    )
    require(
        benchmark.count("      - 'scripts/run-ci-benchmarks.sh'") == 1,
        "benchmark runner changes must trigger the benchmark workflow",
    )

    require(
        recipe_body(justfile, "ci-benchmark-build")
        == [
            "cargo build --release -p ah-cli",
            "cargo build --release -p llm-api-proxy",
        ],
        "benchmark release build recipe changed or requested non-current features",
    )
    test_body = recipe_body(justfile, "test-benchmark-throughput-contracts")
    require(
        test_body
        == [
            '"{{root-dir}}/scripts/run-test-suite.sh" env '
            'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" cargo test --release '
            "-p ah-cli --lib cloud_coding::performance_tests -- "
            "--test-threads=1 --nocapture"
        ],
        "release throughput contract must remain inside the resource guard",
    )
    require(
        recipe_body(justfile, "ci-benchmark-run")
        == ['"{{root-dir}}/scripts/run-ci-benchmarks.sh"'],
        "benchmark runner recipe changed or bypassed its argv-safe script",
    )
    for obsolete in (
        '--features "agentharborfs zfs git btrfs"',
        "--features agentharborfs",
    ):
        require(
            obsolete not in benchmark + justfile,
            f"obsolete feature request remains: {obsolete}",
        )

    required_runner_fragments = (
        'runs="${AH_BENCHMARK_RUNS:-5}"',
        'projects="${AH_BENCHMARK_PROJECTS:-}"',
        'configs="${AH_BENCHMARK_CONFIGS:-}"',
        '[[ ! "$runs" =~ ^[1-9][0-9]*$ ]]',
        "benchmark_args=(",
        '--runs "$runs"',
        'benchmark_args+=(--projects "$projects")',
        'benchmark_args+=(--configs "$configs")',
        'exec python3 bench/ah_bench.py "${benchmark_args[@]}"',
    )
    for fragment in required_runner_fragments:
        require(
            benchmark_runner.count(fragment) == 1,
            f"benchmark argv runner must retain {fragment!r} exactly once",
        )
    require(
        "eval " not in benchmark_runner,
        "benchmark runner must not evaluate inputs",
    )
    require("ARGS=" not in benchmark_runner, "benchmark runner must not flatten argv")

    lint_job = job_block(ci, "lint", "ci.yml")
    # An explicit interpreter also avoids a leading quoted executable being
    # misparsed by the native Windows Just -> Git Bash command-line boundary.
    require(
        recipe_body(justfile, "test-devops-modules-ci-contract")
        == ['@bash "{{root-dir}}/tests/devops-modules-ci-contract-test"'],
        "shared CI contract must retain its native-safe, fail-closed Just entry",
    )
    gate = step_block(
        lint_job, "Verify shared CI source and benchmark workflow", "ci.yml/lint"
    )
    require(
        [line.strip() for line in gate.splitlines() if line.strip()]
        == [
            "- name: Verify shared CI source and benchmark workflow",
            "run: just test-devops-modules-ci-contract",
        ],
        "CI lint must execute this contract as an unmasked standalone step",
    )
    require(
        "set -euo pipefail" in contract_runner
        and 'python3 "${root}/tests/devops_modules_ci_contract.py"'
        ' >"$log_file" 2>&1 || fail'
        in contract_runner,
        "contract runner must fail closed and capture a unique diagnostic log",
    )


def expect_rejected(overrides: dict[Path, str], label: str) -> None:
    try:
        validate_sources(overrides)
    except (ContractError, KeyError, TypeError):
        return
    raise ContractError(f"hostile source mutation was accepted: {label}")


def source_mutation_tests() -> int:
    mutations = 0
    benchmark = read(BENCHMARK_WORKFLOW)
    ci = read(CI_WORKFLOW)
    flake = read(FLAKE)
    justfile = read(JUSTFILE)
    runner = read(BENCHMARK_RUNNER)
    contract_runner = read(CONTRACT_RUNNER)

    for replacement, label in (
        (
            "uses: metacraft-labs/nixos-modules/.github/setup-nix@main",
            "restore old setup action",
        ),
        ("uses: actions/setup-node@v4", "delete benchmark setup action"),
    ):
        expect_rejected(
            {BENCHMARK_WORKFLOW: benchmark.replace(SETUP_ACTION, replacement, 1)},
            label,
        )
        mutations += 1

    all_workflow_overrides = {
        path: read(path).replace(SETUP_ACTION, "uses: actions/setup-node@v4")
        for path in WORKFLOW_DIR.glob("*.yml")
    }
    expect_rejected(all_workflow_overrides, "delete all setup actions")
    mutations += 1

    # The garbage-collection flag guard. `--older-than` is the exact historical
    # typo: it is `|| true`-guarded, so it produced a green step while Nix
    # rejected the flag and reclaimed nothing. Each mutation must be caught
    # STATICALLY, because no runtime signal exists to catch it.
    gc_workflow = RECLAIM_SCRIPT
    gc_text = read(gc_workflow)
    require(
        gc_text.count(f"if ! {GC_COMMAND} --delete-older-than") == 1,
        f"{RECLAIM_SCRIPT.name} must retain its reclamation call for this mutation to bite",
    )
    for bogus, label in (
        ("--older-than", "the historical unrecognised-flag typo"),
        ("--delete-older", "a truncated reclamation flag"),
        ("--remove-older-than", "an invented reclamation flag"),
    ):
        expect_rejected(
            {
                gc_workflow: gc_text.replace(
                    f"if ! {GC_COMMAND} --delete-older-than",
                    f"if ! {GC_COMMAND} {bogus}",
                    1,
                )
            },
            f"nix-collect-garbage {bogus} ({label})",
        )
        mutations += 1

    # Positive control: the guard must not be a blanket flag ban. A legitimate
    # documented flag on the same line has to keep passing, otherwise the three
    # rejections above would prove nothing about flag VALIDITY.
    validate_sources(
        {
            gc_workflow: gc_text.replace(
                f'{GC_COMMAND} --delete-older-than "$generations_older_than"',
                f'{GC_COMMAND} --delete-older-than "$generations_older_than" '
                "--max-freed 1000000 --dry-run",
                1,
            )
        }
    )

    # A workflow that goes back to collecting unconditionally, the way every
    # job did before the shared-store walks were found, is refused; so is a
    # script that no longer collects at all.
    nix_ci = WORKFLOW_DIR / "nix-ci.yml"
    nix_ci_text = read(nix_ci)
    reclaim_call = "scripts/ci-reclaim-nix-store.sh --min-free-gib 15"
    require(
        reclaim_call in nix_ci_text,
        "nix-ci.yml must reclaim through the script for this mutation to bite",
    )
    expect_rejected(
        {
            nix_ci: nix_ci_text.replace(
                reclaim_call,
                f"{GC_COMMAND} --delete-older-than 2d || true\n          {reclaim_call}",
                1,
            )
        },
        "a workflow calling nix-collect-garbage directly",
    )
    mutations += 1
    expect_rejected(
        {
            gc_workflow: gc_text.replace(
                f"if ! {GC_COMMAND} --delete-older-than", "if ! true --delete-older-than", 1
            )
        },
        "a reclaim script that never collects",
    )
    mutations += 1

    bench_job = job_block(benchmark, "bench", "benchmarks.yml")
    token = step_block(
        bench_job, "Generate token for internal submodules", "benchmarks.yml/bench"
    )
    checkout = step_block(
        bench_job, "Checkout code with internal submodules", "benchmarks.yml/bench"
    )
    setup = step_block(bench_job, "Setup Nix", "benchmarks.yml/bench")
    build = step_block(bench_job, "Build release binaries", "benchmarks.yml/bench")
    placeholder = "__HOSTILE_SETUP_REORDER__"
    reordered = benchmark.replace(setup, placeholder, 1)
    reordered = reordered.replace(build, setup, 1).replace(placeholder, build, 1)
    expect_rejected({BENCHMARK_WORKFLOW: reordered}, "move setup after build")
    mutations += 1

    placeholder = "__HOSTILE_CHECKOUT_REORDER__"
    reordered = benchmark.replace(checkout, placeholder, 1)
    reordered = reordered.replace(setup, checkout, 1).replace(placeholder, setup, 1)
    expect_rejected({BENCHMARK_WORKFLOW: reordered}, "move setup before checkout")
    mutations += 1

    for step, label in (
        (token, "remove submodule token step"),
        (checkout, "remove authenticated recursive checkout"),
    ):
        expect_rejected(
            {BENCHMARK_WORKFLOW: benchmark.replace(step, "", 1)},
            label,
        )
        mutations += 1

    placeholder = "__HOSTILE_TOKEN_REORDER__"
    reordered = benchmark.replace(token, placeholder, 1)
    reordered = reordered.replace(checkout, token, 1).replace(placeholder, checkout, 1)
    expect_rejected({BENCHMARK_WORKFLOW: reordered}, "move token after checkout")
    mutations += 1

    for needle, replacement, label in (
        ("permission-contents: read", "permission-contents: write", "widen token"),
        (
            "persist-credentials: false",
            "persist-credentials: true",
            "retain checkout credential",
        ),
        ("submodules: recursive", "submodules: false", "bypass recursive checkout"),
        (
            "token: ${{ steps.submodule-token.outputs.token }}",
            "token: ${{ secrets.GITHUB_TOKEN }}",
            "bypass short-lived submodule token",
        ),
        ("            platform\n", "", "remove platform token repository scope"),
    ):
        expect_rejected(
            {BENCHMARK_WORKFLOW: benchmark.replace(needle, replacement, 1)}, label
        )
        mutations += 1

    for needle, label in (
        ("          devshell: default\n", "remove benchmark devshell"),
        (
            "          substituters: ${{ vars.ATTIC_SUBSTITUTER }}\n",
            "remove benchmark substituter",
        ),
    ):
        require(needle in benchmark, f"mutation fixture missing: {label}")
        expect_rejected({BENCHMARK_WORKFLOW: benchmark.replace(needle, "", 1)}, label)
        mutations += 1

    runner_trigger = "      - 'scripts/run-ci-benchmarks.sh'\n"
    require(runner_trigger in benchmark, "benchmark runner trigger fixture missing")
    expect_rejected(
        {BENCHMARK_WORKFLOW: benchmark.replace(runner_trigger, "", 1)},
        "remove benchmark runner path trigger",
    )
    mutations += 1

    for needle, replacement, label in (
        (
            "run: just ci-benchmark-build",
            "run: cargo build --release -p ah-cli --features "
            '"agentharborfs zfs git btrfs"',
            "restore bare Cargo and obsolete features",
        ),
        (
            "run: just test-benchmark-throughput-contracts",
            "run: true",
            "bypass throughput contract",
        ),
        (
            "run: just ci-benchmark-run",
            "run: python3 bench/ah_bench.py --runs ${{ inputs.runs }}",
            "inject input expression into bare Python shell",
        ),
    ):
        expect_rejected(
            {BENCHMARK_WORKFLOW: benchmark.replace(needle, replacement, 1)}, label
        )
        mutations += 1

    # Pin the exact boundary semantics of BARE_TOOLCHAIN_INVOCATION. The
    # reclaim step is free-form shell, so these mutants are caught by the
    # bare-toolchain oracle itself rather than by a neighbouring structural
    # assertion. The unmutated line -- `just sweep-cargo-target ...` -- is the
    # positive control: validate_sources() above accepts it.
    sweep_line = "          just sweep-cargo-target --max-age-hours=0 --orphans || true"
    require(
        benchmark.count(sweep_line) == 1,
        "benchmark reclaim-step fixture missing",
    )
    for replacement, label in (
        (
            "          cargo sweep --max-age-hours=0 --orphans || true",
            "bare Cargo in the reclaim step",
        ),
        (
            "          cargo-nextest sweep --orphans || true",
            "hyphen-SUFFIXED Cargo wrapper in the reclaim step",
        ),
        (
            "          ./cargo sweep --orphans || true",
            "path-qualified Cargo in the reclaim step",
        ),
        (
            "          /usr/bin/python3 scripts/sweep.py || true",
            "absolute-path Python in the reclaim step",
        ),
        (
            "          python scripts/sweep.py || true",
            "bare Python 2-style invocation in the reclaim step",
        ),
    ):
        expect_rejected(
            {BENCHMARK_WORKFLOW: benchmark.replace(sweep_line, replacement, 1)}, label
        )
        mutations += 1

    throughput = step_block(
        bench_job, "Run Rust throughput contracts", "benchmarks.yml/bench"
    )
    run_benchmarks = step_block(bench_job, "Run benchmarks", "benchmarks.yml/bench")
    placeholder = "__HOSTILE_THROUGHPUT_REORDER__"
    reordered = benchmark.replace(throughput, placeholder, 1)
    reordered = reordered.replace(run_benchmarks, throughput, 1).replace(
        placeholder, run_benchmarks, 1
    )
    expect_rejected(
        {BENCHMARK_WORKFLOW: reordered}, "move throughput contract after benchmarks"
    )
    mutations += 1

    for needle, replacement, label in (
        ("ci-benchmark-build:", "ci-benchmark-build-removed:", "remove build recipe"),
        (
            "cargo build --release -p ah-cli",
            'cargo build --release -p ah-cli --features "agentharborfs zfs git btrfs"',
            "restore obsolete build features",
        ),
        (
            '"{{root-dir}}/scripts/run-test-suite.sh" env '
            'CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" cargo test --release '
            "-p ah-cli --lib cloud_coding::performance_tests -- "
            "--test-threads=1 --nocapture",
            'env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" cargo test '
            "--release -p ah-cli --lib cloud_coding::performance_tests -- "
            "--test-threads=1 --nocapture",
            "bypass test resource guard",
        ),
        ("ci-benchmark-run:", "ci-benchmark-run-removed:", "remove run recipe"),
    ):
        expect_rejected({JUSTFILE: justfile.replace(needle, replacement, 1)}, label)
        mutations += 1

    expect_rejected(
        {
            BENCHMARK_RUNNER: runner.replace(
                '"${benchmark_args[@]}"', "${benchmark_args[@]}", 1
            )
        },
        "weaken benchmark array quoting",
    )
    mutations += 1

    expect_rejected(
        {
            BENCHMARK_RUNNER: runner.replace(
                'exec python3 bench/ah_bench.py "${benchmark_args[@]}"',
                'eval "python3 bench/ah_bench.py ${benchmark_args[*]}"',
                1,
            )
        },
        "evaluate benchmark inputs as shell source",
    )
    mutations += 1

    expect_rejected(
        {
            FLAKE: flake.replace(
                "github:metacraft-labs/devops-modules",
                "github:metacraft-labs/nixos-modules",
                1,
            )
        },
        "restore old flake URL",
    )
    mutations += 1

    lock = json.loads(read(FLAKE_LOCK))
    for section, key, value, label in (
        ("locked", "repo", "nixos-modules", "restore locked repo"),
        ("original", "repo", "nixos-modules", "restore original repo"),
        ("locked", "rev", "0" * 40, "drift locked revision"),
        ("locked", "narHash", "sha256-hostile", "drift locked narHash"),
        ("locked", "lastModified", 0, "drift locked timestamp"),
    ):
        mutant = copy.deepcopy(lock)
        mutant["nodes"]["nixos-modules"][section][key] = value
        expect_rejected({FLAKE_LOCK: json.dumps(mutant)}, label)
        mutations += 1

    for key, value, label in (
        ("rev", "0" * 40, "drift platform locked revision"),
        ("narHash", "sha256-hostile", "drift platform locked narHash"),
        ("lastModified", 0, "drift platform locked timestamp"),
        ("rev", "78b084a7a85c651dc0c85d5496bab895e844c7c1",
         "restore concrete previous platform locked revision"),
        ("narHash", "sha256-IxpHrfDxXQMGXyY3HjilfTwqEJQvWaqiH9xtv5/A6R8=",
         "restore concrete previous platform locked NAR"),
        ("lastModified", 1789412384,
         "restore concrete previous platform locked timestamp"),
    ):
        mutant = copy.deepcopy(lock)
        mutant["nodes"]["platform"]["locked"][key] = value
        expect_rejected({FLAKE_LOCK: json.dumps(mutant)}, label)
        mutations += 1

    previous_lock = copy.deepcopy(lock)
    previous_lock["nodes"]["platform"]["locked"].update({
        "rev": "78b084a7a85c651dc0c85d5496bab895e844c7c1",
        "narHash": "sha256-IxpHrfDxXQMGXyY3HjilfTwqEJQvWaqiH9xtv5/A6R8=",
        "lastModified": 1789412384,
    })
    expect_rejected(
        {FLAKE_LOCK: json.dumps(previous_lock)},
        "restore concrete previous platform lock and NAR metadata",
    )
    mutations += 1

    expect_rejected(
        {
            CI_WORKFLOW: ci.replace(
                "run: just test-devops-modules-ci-contract", "run: true", 1
            )
        },
        "remove CI contract execution",
    )
    mutations += 1
    for addition, label in (
        ("        if: false\n", "conditionally bypass CI contract"),
        ("        continue-on-error: true\n", "mask CI contract failure"),
    ):
        expect_rejected(
            {
                CI_WORKFLOW: ci.replace(
                    "        run: just test-devops-modules-ci-contract\n",
                    addition + "        run: just test-devops-modules-ci-contract\n",
                    1,
                )
            },
            label,
        )
        mutations += 1
    expect_rejected(
        {
            CONTRACT_RUNNER: contract_runner.replace(
                'python3 "${root}/tests/devops_modules_ci_contract.py"', "true", 1
            )
        },
        "disable contract runner",
    )
    mutations += 1
    for hostile, label in (
        ('@"{{root-dir}}/tests/devops-modules-ci-contract-test"',
         "restore native-unsafe leading quoted executable"),
        ("@true", "bypass shared CI contract Just entry"),
    ):
        expect_rejected(
            {
                JUSTFILE: justfile.replace(
                    '@bash "{{root-dir}}/tests/devops-modules-ci-contract-test"',
                    hostile,
                    1,
                )
            },
            label,
        )
        mutations += 1
    for oracle in PLATFORM_IDENTITY_ORACLES:
        source = read(oracle)
        for original, hostile in (
            (f'PLATFORM_REV = "{EXPECTED_PLATFORM_REV}"',
             'PLATFORM_REV = "2c915bc5e06dfcdbd0bd65eca83fc806d89ba7b8"'),
            (f'PLATFORM_NAR = "{EXPECTED_PLATFORM_LOCKED_IDENTITY["narHash"]}"',
             'PLATFORM_NAR = "sha256-INCOMPATIBLE"'),
            (f'PLATFORM_LAST_MODIFIED = {EXPECTED_PLATFORM_LOCKED_IDENTITY["lastModified"]}',
             'PLATFORM_LAST_MODIFIED = 1789531230'),
        ):
            require(source.count(original) == 1, "cross-oracle mutation requires one literal")
            expect_rejected(
                {oracle: source.replace(original, hostile, 1)},
                f"stale executable review constant in {oracle.name}: {original}",
            )
            mutations += 1
    return mutations


def platform_git_binding_tests() -> int:
    """Fake Git proves neither a stale checkout nor a moved gitlink can mask drift."""

    require((ROOT / "platform" / ".git").exists(),
            "current recursive checkout is required for platform Git binding tests")
    current = EXPECTED_PLATFORM_REV
    previous = "78b084a7a85c651dc0c85d5496bab895e844c7c1"
    gitlink_argv = ["git", "-C", str(ROOT), "rev-parse", "HEAD:platform"]
    checkout_argv = ["git", "-C", str(ROOT / "platform"), "rev-parse", "HEAD"]
    sensitive_stderr = "FAKE_GIT_ERROR_SENTINEL_MUST_NOT_APPEAR"
    scenarios = (
        ("current-identities", current, current, 0, 0, None,
         [gitlink_argv, checkout_argv]),
        ("previous-checkout-current-gitlink", current, previous, 0, 0,
         "platform checkout HEAD differs from committed gitlink",
         [gitlink_argv, checkout_argv]),
        ("moved-gitlink-current-checkout", previous, current, 0, 0,
         "committed platform gitlink differs from reviewed lock revision",
         [gitlink_argv]),
        ("self-consistent-previous-checkout-and-gitlink", previous, previous, 0, 0,
         "committed platform gitlink differs from reviewed lock revision",
         [gitlink_argv]),
        ("failed-gitlink", current, current, 47, 0,
         "cannot resolve committed platform gitlink", [gitlink_argv]),
        ("failed-checkout", current, current, 0, 47,
         "cannot resolve platform checkout HEAD",
         [gitlink_argv, checkout_argv]),
    )
    cases = 0
    for label, gitlink, checkout, gitlink_status, checkout_status, error_text, expected_calls in scenarios:
        calls: list[list[str]] = []

        def fake_git(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
            calls.append(argv)
            require(argv in (gitlink_argv, checkout_argv),
                    f"{label}: unexpected Git command escaped fake runner")
            if argv == gitlink_argv:
                return subprocess.CompletedProcess(argv, gitlink_status,
                                                   gitlink + "\n", sensitive_stderr)
            return subprocess.CompletedProcess(argv, checkout_status,
                                               checkout + "\n", sensitive_stderr)

        with mock.patch.object(subprocess, "run", side_effect=fake_git):
            if error_text is None:
                require(effective_platform_revision() == current,
                        f"{label}: reviewed platform revision was not returned")
            else:
                try:
                    effective_platform_revision()
                except ContractError as error:
                    require(
                        str(error) == error_text
                        and sensitive_stderr not in str(error),
                        f"{label}: drift did not fail with its fixed diagnostic: {error}",
                    )
                else:
                    raise ContractError(f"{label}: weak platform binding accepted hostile Git")
        require(calls == expected_calls,
                f"{label}: gitlink/checkout identity calls were skipped or reordered")
        cases += 1

    # The whole previous lock plus previous checkout is hostile even when the
    # committed gitlink is current. The separate checkout case above proves
    # the Git binding independently of this earlier lock-identity rejection.
    previous_lock = json.loads(read(FLAKE_LOCK))
    previous_lock["nodes"]["platform"]["locked"].update({
        "rev": previous,
        "narHash": "sha256-IxpHrfDxXQMGXyY3HjilfTwqEJQvWaqiH9xtv5/A6R8=",
        "lastModified": 1789412384,
    })
    def previous_checkout_git(argv: list[str], **_kwargs: object) -> subprocess.CompletedProcess[str]:
        if argv == gitlink_argv:
            return subprocess.CompletedProcess(argv, 0, current + "\n", "")
        if argv == checkout_argv:
            return subprocess.CompletedProcess(argv, 0, previous + "\n", "")
        raise ContractError("unexpected Git command in previous lock/checkout mutant")

    with mock.patch.object(subprocess, "run", side_effect=previous_checkout_git):
        try:
            validate_sources({FLAKE_LOCK: json.dumps(previous_lock)})
        except ContractError as error:
            require("platform locked identity drifted" in str(error),
                    "previous lock/checkout mutant failed for an incidental reason")
        else:
            raise ContractError("previous lock and checkout masked the current gitlink")
    return cases + 1


def executable_runner_tests() -> int:
    cases = 0
    with tempfile.TemporaryDirectory(prefix="ah-benchmark-argv-contract-") as raw_tmp:
        temp = Path(raw_tmp)
        fake_bin = temp / "bin"
        fake_bin.mkdir()
        argv_log = temp / "argv.log"
        fake_python = fake_bin / "python3"
        fake_python.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            'printf \'%s\\0\' "$@" >"$AH_BENCHMARK_ARGV_LOG"\n',
            encoding="utf-8",
        )
        fake_python.chmod(0o755)
        env = os.environ.copy()
        env.update(
            {
                "PATH": f"{fake_bin}{os.pathsep}{env['PATH']}",
                "AH_BENCHMARK_ARGV_LOG": str(argv_log),
                "AH_BENCHMARK_RUNS": "7",
                "AH_BENCHMARK_PROJECTS": "lua,project with spaces",
                "AH_BENCHMARK_CONFIGS": "vanilla,config with spaces",
            }
        )
        result = subprocess.run(
            ["bash", str(BENCHMARK_RUNNER)],
            cwd=ROOT,
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        require(
            result.returncode == 0,
            f"benchmark argv runner failed: {result.stderr}",
        )
        raw_argv = argv_log.read_bytes()
        require(raw_argv.endswith(b"\0"), "fake Python did not capture NUL argv")
        argv = [part.decode() for part in raw_argv[:-1].split(b"\0")]
        require(
            argv
            == [
                "bench/ah_bench.py",
                "--tier",
                "ci",
                "--mode",
                "sandbox",
                "--runs",
                "7",
                "--warmup",
                "1",
                "--ah-binary",
                "target/release/ah",
                "--proxy-binary",
                "target/release/llm-api-proxy",
                "--output",
                "bench-results.json",
                "--detailed-output",
                "bench-results-detailed.json",
                "--html",
                "bench-results.html",
                "--projects",
                "lua,project with spaces",
                "--configs",
                "vanilla,config with spaces",
            ],
            f"benchmark workflow values were not preserved as exact argv: {argv}",
        )
        cases += 1

        sentinel = temp / "injected"
        env["AH_BENCHMARK_RUNS"] = f"5; touch {sentinel}"
        argv_log.unlink()
        result = subprocess.run(
            ["bash", str(BENCHMARK_RUNNER)],
            cwd=ROOT,
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        require(result.returncode == 2, "invalid run count did not fail closed")
        require(not argv_log.exists(), "invalid run count reached Python")
        require(not sentinel.exists(), "run-count input executed as shell source")
        cases += 1

        project_sentinel = temp / "project-injected"
        config_sentinel = temp / "config-injected"
        project_value = f"lua; touch {project_sentinel}"
        config_value = f"vanilla,$(touch {config_sentinel})"
        env.update(
            {
                "AH_BENCHMARK_RUNS": "5",
                "AH_BENCHMARK_PROJECTS": project_value,
                "AH_BENCHMARK_CONFIGS": config_value,
            }
        )
        result = subprocess.run(
            ["bash", str(BENCHMARK_RUNNER)],
            cwd=ROOT,
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        require(result.returncode == 0, "shell metacharacter argv case failed")
        argv = [part.decode() for part in argv_log.read_bytes()[:-1].split(b"\0")]
        require(
            argv[-4:] == ["--projects", project_value, "--configs", config_value],
            f"shell metacharacters were not preserved as inert argv: {argv}",
        )
        require(
            not project_sentinel.exists() and not config_sentinel.exists(),
            "benchmark project/config input executed as shell source",
        )
        cases += 1
    return cases


def main() -> None:
    validate_sources()
    mutations = source_mutation_tests()
    platform_cases = platform_git_binding_tests()
    executable_cases = executable_runner_tests()
    print(
        f"validated {EXPECTED_SETUP_CALLS} setup callers, locked shared source, and "
        f"platform {EXPECTED_PLATFORM_REV}; "
        f"rejected {mutations} hostile mutations; ran {platform_cases} platform Git binding "
        f"and {executable_cases} argv cases"
    )


if __name__ == "__main__":
    try:
        main()
    except ContractError as error:
        raise SystemExit(f"contract failure: {error}") from error
