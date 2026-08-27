#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract for milestone hook Cargo target resolution."""

from __future__ import annotations

import os
import shlex
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
PRE_COMMIT = ROOT / ".pre-commit-config.yaml"
JUSTFILE = ROOT / "Justfile"
CI_WORKFLOW = ROOT / ".github/workflows/ci.yml"

HOOK_IDS = ("milestone-lint", "milestone-status-gate")
TARGET_EXPRESSION = "${CARGO_TARGET_DIR:-target}/debug/ah"
BUILD_COMMAND = "cargo build -p ah-cli --bin ah >/dev/null"
LINT_EXEC = 'exec "$AH_BIN" lint "$@"'
STATUS_PATH = "specs/Public/Durable-Execution-State-and-HA.milestones.org"
STATUS_EXEC = f'exec "$AH_BIN" lint --status-gate {STATUS_PATH}'


class ContractError(RuntimeError):
    """The milestone hook target policy stopped satisfying its contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def extract_hook_entry(config: str, hook_id: str) -> str:
    """Extract one literal hook entry without accepting a YAML implementation shim."""

    lines = config.splitlines()
    marker = f"      - id: {hook_id}"
    try:
        start = lines.index(marker)
    except ValueError as error:
        raise ContractError(f"missing {hook_id} hook") from error

    end = len(lines)
    for index in range(start + 1, len(lines)):
        if lines[index].startswith("      - id: "):
            end = index
            break

    section = lines[start:end]
    try:
        entry_index = section.index("        entry: |")
    except ValueError as error:
        raise ContractError(f"{hook_id} entry must remain a literal block") from error

    entry_lines: list[str] = []
    for line in section[entry_index + 1 :]:
        if line and not line.startswith("          "):
            break
        entry_lines.append(line[10:] if line else "")
    entry = "\n".join(entry_lines).rstrip()
    require(bool(entry), f"{hook_id} entry is empty")
    return entry


def parse_hook_script(config: str, hook_id: str) -> str:
    entry = extract_hook_entry(config, hook_id)
    try:
        command = shlex.split(entry)
    except ValueError as error:
        raise ContractError(f"{hook_id} entry is not valid shell syntax") from error
    require(
        len(command) == 4 and command[:2] == ["bash", "-c"] and command[3] == "--",
        f"{hook_id} entry must invoke exactly bash -c <script> --",
    )
    return command[2]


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


def validate_source_contract(config: str, justfile: str, workflow: str) -> None:
    scripts = {hook_id: parse_hook_script(config, hook_id) for hook_id in HOOK_IDS}

    for hook_id, script in scripts.items():
        require(
            script.count(f'AH_BIN="{TARGET_EXPRESSION}"') == 1,
            f"{hook_id} must derive ah exactly once from CARGO_TARGET_DIR with target fallback",
        )
        require(
            script.count('if [ ! -x "$AH_BIN" ]; then') == 1,
            f"{hook_id} must build only when its resolved ah binary is absent",
        )
        require(
            script.count(BUILD_COMMAND) == 1,
            f"{hook_id} must preserve the exact ah-cli build command",
        )
        require(
            script.count("set -euo pipefail") == 1,
            f"{hook_id} must retain fail-closed shell settings",
        )
        lowered = script.lower()
        for forbidden in (
            "sleep",
            "retry",
            "|| true",
            "exit 0",
            "skip",
            "if false",
        ):
            require(
                forbidden not in lowered,
                f"{hook_id} must not mask failures with {forbidden!r}",
            )

    require(
        scripts["milestone-lint"].count(LINT_EXEC) == 1,
        "milestone-lint must preserve lint and every filename argument",
    )
    require(
        scripts["milestone-status-gate"].count(STATUS_EXEC) == 1,
        "milestone-status-gate must preserve its exact gate and milestone path",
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
    config: str, justfile: str, workflow: str
) -> int:
    """Prove the source oracle rejects the known regression classes."""

    config_mutations = (
        (
            "restore hard-coded target in milestone-lint",
            config.replace(
                f'AH_BIN="{TARGET_EXPRESSION}"', 'AH_BIN="target/debug/ah"', 1
            ),
        ),
        (
            "restore hard-coded target in milestone-status-gate",
            config.replace(
                f'AH_BIN="{TARGET_EXPRESSION}"', 'AH_BIN="target/debug/ah"', 2
            ).replace('AH_BIN="target/debug/ah"', f'AH_BIN="{TARGET_EXPRESSION}"', 1),
        ),
        (
            "remove relocation support",
            config.replace("${CARGO_TARGET_DIR:-target}", "target"),
        ),
        (
            "remove milestone lint argv",
            config.replace(LINT_EXEC, 'exec "$AH_BIN" lint'),
        ),
        (
            "remove status-gate flag",
            config.replace(STATUS_EXEC, f'exec "$AH_BIN" lint {STATUS_PATH}'),
        ),
        (
            "weaken status-gate path",
            config.replace(STATUS_PATH, "specs/Public"),
        ),
        (
            "mask ah nonzero status",
            config.replace(LINT_EXEC, '"$AH_BIN" lint "$@" || true'),
        ),
        (
            "mask status-gate nonzero status",
            config.replace(
                STATUS_EXEC, f'"$AH_BIN" lint --status-gate {STATUS_PATH} || true'
            ),
        ),
        (
            "add retry and sleep behavior",
            config.replace(
                BUILD_COMMAND, f"until {BUILD_COMMAND}; do sleep 1; done", 1
            ),
        ),
        (
            "skip the status gate",
            config.replace(STATUS_EXEC, f"if false; then {STATUS_EXEC}; fi"),
        ),
    )

    mutations = [
        (name, mutant, justfile, workflow) for name, mutant in config_mutations
    ]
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
            ),
        )
    )

    for name, config_mutant, justfile_mutant, workflow_mutant in mutations:
        require(
            (config_mutant, justfile_mutant, workflow_mutant)
            != (config, justfile, workflow),
            f"mutation did not alter source: {name}",
        )
        try:
            validate_source_contract(config_mutant, justfile_mutant, workflow_mutant)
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


def run_hook(
    script: str,
    case: HookCase,
    workspace: Path,
    target_dir: Path | None,
    *,
    existing_binary: bool,
    exit_code: int,
) -> subprocess.CompletedProcess[str]:
    fake_bin = workspace / "fake-bin"
    args_log = workspace / "ah-args.log"
    cargo_log = workspace / "cargo-args.log"
    hostile_log = workspace / "hostile-default-target.log"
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
        ': >"$CARGO_ARGS_LOG"\n'
        'for arg in "$@"; do printf "%s\\n" "$arg" >>"$CARGO_ARGS_LOG"; done\n'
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
        write_executable(resolved_ah, fixture_ah.read_text(encoding="utf-8"))

    env = os.environ.copy()
    env.update(
        {
            "PATH": f"{fake_bin}{os.pathsep}{env['PATH']}",
            "AH_ARGS_LOG": str(args_log),
            "AH_EXIT_CODE": str(exit_code),
            "AH_FIXTURE_BIN": str(fixture_ah),
            "CARGO_ARGS_LOG": str(cargo_log),
        }
    )
    if target_dir is None:
        env.pop("CARGO_TARGET_DIR", None)
    else:
        env["CARGO_TARGET_DIR"] = str(target_dir)

    result = subprocess.run(
        ["bash", "-c", script, "--", *case.argv],
        cwd=workspace,
        env=env,
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    require(
        result.returncode == exit_code,
        f"{case.hook_id} returned {result.returncode}, expected exact ah status {exit_code}: {result.stderr}",
    )
    require(args_log.exists(), f"{case.hook_id} did not execute the resolved ah")
    require(
        tuple(args_log.read_text(encoding="utf-8").splitlines()) == case.forwarded,
        f"{case.hook_id} changed its exact ah argv",
    )
    expected_cargo = () if existing_binary else ("build", "-p", "ah-cli", "--bin", "ah")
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
    return result


def validate_runtime_contract(config: str) -> int:
    scripts = {hook_id: parse_hook_script(config, hook_id) for hook_id in HOOK_IDS}
    scenario_count = 0
    with tempfile.TemporaryDirectory(prefix="ah-milestone-hook-target-") as tmp_dir:
        base = Path(tmp_dir)
        for case in CASES:
            for label, target_dir, existing_binary, exit_code in (
                ("relocated-existing", base / case.hook_id / "cargo-target", True, 0),
                ("relocated-build", base / case.hook_id / "cargo-target", False, 0),
                ("relocated-nonzero", base / case.hook_id / "cargo-target", True, 37),
                ("default-existing", None, True, 0),
                ("default-build", None, False, 0),
            ):
                workspace = base / case.hook_id / label
                workspace.mkdir(parents=True)
                scenario_target = (
                    workspace / "relocated-target" if target_dir is not None else None
                )
                run_hook(
                    scripts[case.hook_id],
                    case,
                    workspace,
                    scenario_target,
                    existing_binary=existing_binary,
                    exit_code=exit_code,
                )
                scenario_count += 1
    return scenario_count


def main() -> None:
    config = read(PRE_COMMIT)
    justfile = read(JUSTFILE)
    workflow = read(CI_WORKFLOW)
    validate_source_contract(config, justfile, workflow)
    mutation_count = assert_hostile_mutations_are_rejected(config, justfile, workflow)
    scenario_count = validate_runtime_contract(config)
    print(
        f"validated {len(HOOK_IDS)} hooks, {scenario_count} runtime scenarios, "
        f"and {mutation_count} hostile mutations"
    )


if __name__ == "__main__":
    main()
