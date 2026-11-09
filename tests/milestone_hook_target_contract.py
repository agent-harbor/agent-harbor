#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract for freshly built milestone hooks and Cargo targets.

The hooks are `python3 scripts/hooks/ah_lint_gate.py ...` entries. For a run that
is not a docs-only commit the gate must resolve the Cargo target, build `ah`
once, unconditionally, `--locked`, and only then run that fresh binary with the
exact argv and status. A docs-only commit builds nothing: that half, and the
free-disk floor, are covered by scripts/test_ah_lint_gate.py.
"""

from __future__ import annotations

import os
import shlex
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path

import sys

import yaml


ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402
PRE_COMMIT = ROOT / ".pre-commit-config.yaml"
JUSTFILE = ROOT / "Justfile"
CI_WORKFLOW = ROOT / ".github/workflows/ci.yml"
GATE = ROOT / "scripts/hooks/ah_lint_gate.py"
GUARD = ROOT / "scripts/hooks/cargo_disk_guard.py"

HOOK_IDS = ("milestone-lint", "milestone-status-gate")
STATUS_PATH = "milestones/Durable-Execution-State-and-HA.milestones.org"
ENTRIES = {
    "milestone-lint": ["python3", "scripts/hooks/ah_lint_gate.py", "lint"],
    "milestone-status-gate": [
        "python3",
        "scripts/hooks/ah_lint_gate.py",
        "status-gate",
        STATUS_PATH,
    ],
}
#: What the gate script must contain, once, for the policy to hold.
TARGET_EXPRESSION = 'Path(env.get("CARGO_TARGET_DIR") or "target") / "debug" / exe'
BUILD_COMMAND = 'BUILD_COMMAND = ("cargo", "build", "--locked", "-p", "ah-cli", "--bin", "ah")'
BUILD_RUN = "built = subprocess.run(BUILD_COMMAND, check=False, stdout=subprocess.DEVNULL)"
BUILD_FAILURE = "return _status(built.returncode)"
LINT_RUN = "return _status(subprocess.run([str(binary), *lint_argv], check=False).returncode)"


class ContractError(RuntimeError):
    """The milestone hook target policy stopped satisfying its contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def hook_argv(config: str, hook_id: str) -> list[str]:
    """The argv prek starts for `hook_id`, before it appends the matched files."""
    for repo in yaml.safe_load(config)["repos"]:
        for hook in repo["hooks"]:
            if hook["id"] == hook_id:
                return shlex.split(hook["entry"]) + list(hook.get("args", []))
    raise ContractError(f"missing {hook_id} hook")


def extract_ci_job(workflow: str, job_id: str) -> str:
    """Return one top-level Actions job so required wiring cannot drift elsewhere."""

    marker = f"  {job_id}:"
    lines = workflow.splitlines()
    try:
        start = lines.index(marker)
    except ValueError as error:
        raise ContractError(f"missing required {job_id} CI job") from error

    end = len(lines)
    for index in range(start + 1, len(lines)):
        if lines[index].startswith("  ") and not lines[index].startswith("    "):
            end = index
            break
    return "\n".join(lines[start:end])


def validate_source_contract(
    config: str, justfile: str, workflow: str, gate: str
) -> None:
    for hook_id in HOOK_IDS:
        require(
            hook_argv(config, hook_id) == ENTRIES[hook_id],
            f"{hook_id} must run exactly {' '.join(ENTRIES[hook_id])} "
            "(prek appends the matched files)",
        )

    # The gate's executable policy is intentionally narrow: for a run that is
    # not a docs-only commit, resolve the target, build once, then run the
    # fresh binary with the exact argv and status.
    for needle, why in (
        (TARGET_EXPRESSION, "derive ah from CARGO_TARGET_DIR with target fallback"),
        (BUILD_COMMAND, "preserve the exact locked ah-cli build command"),
        (BUILD_RUN, "run the build once, discarding only its stdout"),
        (BUILD_FAILURE, "return the build's own failing status"),
        (LINT_RUN, "run ah with its exact argv and return its status"),
        (
            '*(["--status-gate"] if mode == "status-gate" else [])',
            "pass --status-gate to the status gate only",
        ),
    ):
        require(gate.count(needle) == 1, f"ah_lint_gate.py must {why} exactly once")
    # Whole statements must stand alone on their line: a suffix such as
    # `... if not binary.exists() else None` would keep the text and change the policy.
    lines = {line.strip() for line in gate.splitlines()}
    for statement in (BUILD_COMMAND, BUILD_RUN, BUILD_FAILURE, LINT_RUN):
        require(
            statement in lines,
            f"ah_lint_gate.py must keep {statement!r} as a whole, unconditional statement",
        )
    require(
        gate.index(BUILD_RUN) < gate.index(LINT_RUN),
        "ah_lint_gate.py must build before it runs ah",
    )
    # The build branch is the `else:` of the docs-only test and must be
    # unconditional: reusing a binary that already exists is the stale-binary
    # hazard this contract exists for.
    build_branch = gate[gate.index("    else:\n") : gate.index(BUILD_RUN)]
    require(
        "binary" not in build_branch,
        "ah_lint_gate.py must not condition the build on an existing binary",
    )
    active = "\n".join(
        line for line in gate.splitlines() if not line.lstrip().startswith("#")
    ).lower()
    for forbidden in ("sleep", "retry", "|| true", "execv", "os.system"):
        require(
            forbidden not in active,
            f"ah_lint_gate.py must not mask failures with {forbidden!r}",
        )

    just_recipe = (
        "test-milestone-hook-target-contract:\n"
        '    @"{{root-dir}}/tests/milestone-hook-target-contract-test"'
    )
    require(
        justfile.count(just_recipe) == 1,
        "Justfile must expose the exact focused milestone hook target contract once",
    )
    lint_job = extract_ci_job(workflow, "lint")
    ci_step = (
        "      - name: Verify milestone hook Cargo target policy\n"
        "        run: just test-milestone-hook-target-contract"
    )
    ci_run = "        run: just test-milestone-hook-target-contract"
    require(
        workflow.count(ci_step) == 1
        and workflow.splitlines().count(ci_run) == 1
        and lint_job.count(ci_step) == 1
        and lint_job.splitlines().count(ci_run) == 1,
        "required lint CI job must run the exact milestone hook target contract once",
    )


def assert_hostile_mutations_are_rejected(
    config: str, justfile: str, workflow: str, gate: str
) -> int:
    """Prove the source oracle rejects the known regression classes."""

    lint_entry = "entry: python3 scripts/hooks/ah_lint_gate.py lint\n"
    status_entry = f"scripts/hooks/ah_lint_gate.py status-gate {STATUS_PATH}"
    config_mutations = (
        (
            "restore a bash entry for milestone-lint",
            config.replace(
                lint_entry,
                "entry: bash -c 'cargo build -p ah-cli --bin ah; exec ah lint \"$@\"' --\n",
                1,
            ),
        ),
        (
            "drop the status-gate mode",
            config.replace(status_entry, f"scripts/hooks/ah_lint_gate.py lint {STATUS_PATH}"),
        ),
        (
            "weaken status-gate path",
            config.replace(STATUS_PATH, "specs/Public"),
        ),
        (
            "gate a different script",
            config.replace("scripts/hooks/ah_lint_gate.py lint", "scripts/hooks/other.py lint", 1),
        ),
    )
    gate_mutations = (
        ("remove Cargo.lock enforcement", gate.replace('"--locked", ', "", 1)),
        ("build the wrong binary", gate.replace('"--bin", "ah")', '"--bin", "ah-rest")', 1)),
        ("remove the build", gate.replace(BUILD_RUN, "built = None", 1)),
        (
            "reuse a preexisting executable instead of always building",
            gate.replace(
                BUILD_RUN,
                "built = subprocess.run(BUILD_COMMAND, check=False, stdout=subprocess.DEVNULL) "
                "if not binary.exists() else None",
                1,
            ),
        ),
        ("mask Cargo build failure", gate.replace(BUILD_FAILURE, "pass", 1)),
        (
            "discard the executable exit status",
            gate.replace(LINT_RUN, "subprocess.run([str(binary), *lint_argv], check=False); return 0", 1),
        ),
        (
            "restore a hard-coded target",
            gate.replace(TARGET_EXPRESSION, 'Path("target") / "debug" / exe', 1),
        ),
        (
            "remove status-gate flag",
            gate.replace('["--status-gate"] if mode == "status-gate" else []', "[]", 1),
        ),
        (
            "add retry and sleep behavior",
            gate.replace(BUILD_FAILURE, "time.sleep(1)  # retry\n            " + BUILD_FAILURE, 1),
        ),
    )

    mutations = [
        (name, mutant, justfile, workflow, gate) for name, mutant in config_mutations
    ]
    mutations.extend(
        (name, config, justfile, workflow, mutant) for name, mutant in gate_mutations
    )
    mutations.extend(
        (
            (
                "disconnect focused Justfile target",
                config,
                justfile.replace(
                    "test-milestone-hook-target-contract:",
                    "test-milestone-hook-target-contract-disconnected:",
                    1,
                ),
                workflow,
                gate,
            ),
            (
                "disconnect focused executable from Justfile target",
                config,
                justfile.replace(
                    'tests/milestone-hook-target-contract-test"',
                    'tests/disconnected-milestone-hook-target-contract-test"',
                    1,
                ),
                workflow,
                gate,
            ),
            (
                "disconnect required lint CI invocation",
                config,
                justfile,
                workflow.replace(
                    "run: just test-milestone-hook-target-contract",
                    "run: just test-milestone-hook-target-contract-disconnected",
                    1,
                ),
                gate,
            ),
        )
    )

    for name, *mutant in mutations:
        require(
            tuple(mutant) != (config, justfile, workflow, gate),
            f"mutation did not alter source: {name}",
        )
        try:
            validate_source_contract(*mutant)
        except ContractError:
            continue
        raise ContractError(f"source oracle accepted hostile mutation: {name}")
    return len(mutations)


@dataclass(frozen=True)
class HookCase:
    hook_id: str
    argv: tuple[str, ...]
    forwarded: tuple[str, ...]


CASES = (
    HookCase(
        "milestone-lint",
        ("sample.milestones.org", "second.plan.org"),
        ("lint", "sample.milestones.org", "second.plan.org"),
    ),
    HookCase(
        "milestone-status-gate",
        (),
        ("lint", "--status-gate", STATUS_PATH),
    ),
)


def write_executable(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)


def git(workspace: Path, env: dict[str, str], *args: str) -> None:
    subprocess.run(
        [
            "git",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.invalid",
            *args,
        ],
        cwd=workspace,
        env=env,
        check=True,
        capture_output=True,
    )


def stage_a_code_commit(workspace: Path, env: dict[str, str]) -> None:
    """A synthetic repository whose index changes a Rust file, so the gate builds."""
    lib = workspace / "crates/x/src/lib.rs"
    lib.parent.mkdir(parents=True)
    lib.write_text("pub fn x() {}\n", encoding="utf-8")
    git(workspace, env, "init", "-q")
    git(workspace, env, "add", "-A")
    git(workspace, env, "commit", "-q", "--no-verify", "-m", "initial")
    lib.write_text("pub fn x() { 1; }\n", encoding="utf-8")
    git(workspace, env, "add", "-A")


def run_hook(
    config: str,
    case: HookCase,
    workspace: Path,
    target_dir: Path | None,
    *,
    existing_binary: bool,
    exit_code: int,
    cargo_exit_code: int = 0,
) -> subprocess.CompletedProcess[str]:
    fake_bin = workspace / "fake-bin"
    args_log = workspace / "ah-args.log"
    cargo_log = workspace / "cargo-args.log"
    hostile_log = workspace / "hostile-default-target.log"
    stale_log = workspace / "hostile-stale-binary.log"
    fixture_ah = workspace / "fixture-ah"
    default_ah = workspace / "target/debug/ah"
    resolved_ah = (
        target_dir if target_dir is not None else workspace / "target"
    ) / "debug/ah"

    write_executable(
        fixture_ah,
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        ': >"$AH_ARGS_LOG"\n'
        'for arg in "$@"; do printf "%s\\n" "$arg" >>"$AH_ARGS_LOG"; done\n'
        'exit "$AH_EXIT_CODE"\n',
    )
    write_executable(
        fake_bin / "cargo",
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        'printf "invocation\\n" >>"$CARGO_ARGS_LOG"\n'
        'for arg in "$@"; do printf "%s\\n" "$arg" >>"$CARGO_ARGS_LOG"; done\n'
        'if [ "$CARGO_EXIT_CODE" -ne 0 ]; then exit "$CARGO_EXIT_CODE"; fi\n'
        'target_root="${CARGO_TARGET_DIR:-target}"\n'
        'mkdir -p "$target_root/debug"\n'
        'cp "$AH_FIXTURE_BIN" "$target_root/debug/ah"\n',
    )
    if target_dir is not None:
        write_executable(
            default_ah,
            "#!/usr/bin/env bash\n"
            f"printf reached >{shlex.quote(str(hostile_log))}\n"
            "exit 88\n",
        )
    if existing_binary:
        write_executable(
            resolved_ah,
            "#!/usr/bin/env bash\n"
            f"printf reached >{shlex.quote(str(stale_log))}\n"
            "exit 91\n",
        )

    env = scrubbed_git_env()
    env.update(
        {
            "PATH": f"{fake_bin}{os.pathsep}{os.environ['PATH']}",
            "PYTHONDONTWRITEBYTECODE": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_SYSTEM": os.devnull,
            # The disk floor has its own tests; this contract is about the build.
            "AH_HOOK_MIN_FREE_DISK_GB": "0",
            "AH_ARGS_LOG": str(args_log),
            "AH_EXIT_CODE": str(exit_code),
            "AH_FIXTURE_BIN": str(fixture_ah),
            "CARGO_ARGS_LOG": str(cargo_log),
            "CARGO_EXIT_CODE": str(cargo_exit_code),
        }
    )
    if target_dir is None:
        env.pop("CARGO_TARGET_DIR", None)
    else:
        env["CARGO_TARGET_DIR"] = str(target_dir)

    for script in (GATE, GUARD):
        copy = workspace / "scripts/hooks" / script.name
        copy.parent.mkdir(parents=True, exist_ok=True)
        copy.write_text(script.read_text(encoding="utf-8"), encoding="utf-8")
    stage_a_code_commit(workspace, env)

    result = subprocess.run(
        [*hook_argv(config, case.hook_id), *case.argv],
        cwd=workspace,
        env=env,
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    expected_status = cargo_exit_code if cargo_exit_code else exit_code
    require(
        result.returncode == expected_status,
        f"{case.hook_id} returned {result.returncode}, expected exact "
        f"Cargo/ah status {expected_status}: {result.stderr}",
    )
    if cargo_exit_code:
        require(
            not args_log.exists(),
            f"{case.hook_id} executed ah after Cargo build failed",
        )
    else:
        require(args_log.exists(), f"{case.hook_id} did not execute the fresh ah")
        require(
            tuple(args_log.read_text(encoding="utf-8").splitlines()) == case.forwarded,
            f"{case.hook_id} changed its exact ah argv",
        )
    expected_cargo = (
        "invocation",
        "build",
        "--locked",
        "-p",
        "ah-cli",
        "--bin",
        "ah",
    )
    actual_cargo = (
        tuple(cargo_log.read_text(encoding="utf-8").splitlines())
        if cargo_log.exists()
        else ()
    )
    require(
        actual_cargo == expected_cargo,
        f"{case.hook_id} Cargo build argv changed: {actual_cargo!r}",
    )
    require(
        not hostile_log.exists(),
        f"{case.hook_id} fell back to the in-tree target while CARGO_TARGET_DIR was set",
    )
    require(
        not stale_log.exists(),
        f"{case.hook_id} executed a stale preexisting ah instead of rebuilding",
    )
    return result


def validate_runtime_contract(config: str) -> int:
    scenario_count = 0
    with tempfile.TemporaryDirectory(prefix="ah-milestone-hook-target-") as tmp_dir:
        base = Path(tmp_dir)
        for case in CASES:
            for label, relocated, existing_binary, exit_code, cargo_exit_code in (
                ("relocated-existing", True, True, 0, 0),
                ("relocated-build", True, False, 0, 0),
                ("relocated-nonzero", True, True, 37, 0),
                ("relocated-cargo-failure", True, True, 0, 73),
                ("default-existing", False, True, 0, 0),
                ("default-build", False, False, 0, 0),
                ("default-nonzero", False, True, 37, 0),
                ("default-cargo-failure", False, True, 0, 73),
            ):
                workspace = base / case.hook_id / label
                workspace.mkdir(parents=True)
                scenario_target = workspace / "relocated-target" if relocated else None
                run_hook(
                    config,
                    case,
                    workspace,
                    scenario_target,
                    existing_binary=existing_binary,
                    exit_code=exit_code,
                    cargo_exit_code=cargo_exit_code,
                )
                scenario_count += 1
    return scenario_count


def main() -> None:
    config = read(PRE_COMMIT)
    justfile = read(JUSTFILE)
    workflow = read(CI_WORKFLOW)
    gate = read(GATE)
    validate_source_contract(config, justfile, workflow, gate)
    mutation_count = assert_hostile_mutations_are_rejected(
        config, justfile, workflow, gate
    )
    scenario_count = validate_runtime_contract(config)
    print(
        f"validated {len(HOOK_IDS)} hooks, {scenario_count} runtime scenarios, "
        f"and {mutation_count} hostile mutations"
    )


if __name__ == "__main__":
    main()
