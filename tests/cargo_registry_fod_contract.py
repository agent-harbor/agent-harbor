#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Fast, executable cold/warm contract for the real Cargo fixed-output gate."""

from __future__ import annotations

import hashlib
import inspect
import json
import os
import subprocess
import sys
import tempfile
from functools import cache
from pathlib import Path
from typing import Callable
from unittest.mock import patch

import cargo_registry_contract as policy
import yaml

from nix_flake_output_contract import job_block, step_block, step_property_lines


FIXTURE_ARCHIVE = b"agent-harbor-cargo-fod-cold-warm-fixture\n"
FIXTURE_HASH = hashlib.sha256(FIXTURE_ARCHIVE).hexdigest()
WORKFLOW = policy.ROOT / ".github/workflows/ci.yml"
JUSTFILE = policy.ROOT / "Justfile"
WRAPPER = policy.ROOT / "tests/cargo-registry-fod-contract-test"
COLD_STEP = "Verify Cargo registry FOD cold-start protocol"
ARTIFACT_STEP = "Verify Cargo registry failure artifact contract"
POLICY_STEP = "Verify Cargo registry policy"
JUST_TARGET = "test-cargo-registry-fod-contract"
TARGET_DRV = "/nix/store/exact-cargo-fod.drv"
# Mirrors the real target's inputDrvs shape (mirrors-list out, bash out,
# curl dev, stdenv out), already in the sorted order the policy emits.
PREWARM_INPUTS = [
    "/nix/store/00000000000000000000000000000000-bash-5.3.drv^out",
    "/nix/store/11111111111111111111111111111111-curl-8.18.0.drv^dev",
    "/nix/store/22222222222222222222222222222222-mirrors-list.drv^out",
    "/nix/store/33333333333333333333333333333333-stdenv-linux.drv^out",
]
FAKE_NIX = '''#!/usr/bin/env python3
import json
import os
import sys
from pathlib import Path

output = Path(__OUTPUT__)
other_output = Path(__OTHER_OUTPUT__)
ledger = Path(__LEDGER__)
scenario = __SCENARIO__
archive = bytes.fromhex(__ARCHIVE_HEX__)
static_url = __STATIC_URL__
api_url = __API_URL__
target = __TARGET__
args = sys.argv[1:]
rebuild = "--rebuild" in args
targeted = target in args
record = {"args": args, "had_output": output.is_file(), "env": dict(os.environ)}
with ledger.open("a", encoding="utf-8") as stream:
    stream.write(json.dumps(record) + "\\n")

if not targeted:
    # A stage that does not name the crate derivation is pre-realizing its
    # transport inputs. Real Nix would build only what was asked for, so the
    # fixture must NOT create the crate archive here: that is precisely how a
    # prewarm which names the target gets caught below.
    if rebuild:
        print("cannot --rebuild a derivation that was not requested", file=sys.stderr)
        sys.exit(1)
    if scenario == "prewarm-error":
        print("transport prewarm failed", file=sys.stderr)
        sys.exit(1)
    if scenario == "prewarm-api":
        print(api_url, file=sys.stderr)
    for item in args:
        if item.startswith("/nix/store/") and "^" in item:
            print(item.replace(".drv^", "-"))
    sys.exit(0)

if rebuild and not output.is_file():
    print("some outputs are not valid, so checking is not possible", file=sys.stderr)
    sys.exit(1)

if not rebuild:
    if scenario == "realize-not-file":
        output.mkdir()
    elif scenario == "realize-bad-hash":
        output.write_bytes(b"incorrect first archive")
    elif not output.exists():
        output.write_bytes(archive)
    print(str(output))
    if scenario == "realize-extra-output":
        print(str(other_output))
    if scenario == "realize-api":
        print(api_url, file=sys.stderr)
    if scenario == "realize-error":
        print("first realization failed", file=sys.stderr)
        sys.exit(1)
else:
    if scenario == "realize-bad-hash":
        output.write_bytes(archive)
    if scenario == "rebuild-bad-hash":
        output.write_bytes(b"incorrect rebuilt archive")
    if scenario == "rebuild-not-file":
        output.unlink()
        output.mkdir()
    if scenario == "rebuild-other-output":
        other_output.write_bytes(archive)
        print(str(other_output))
    else:
        print(str(output))
    if scenario == "rebuild-extra-output":
        print(str(other_output))
    if scenario != "rebuild-no-static":
        print(static_url, file=sys.stderr)
    if scenario == "rebuild-api":
        print(api_url, file=sys.stderr)
    if scenario == "rebuild-error":
        print("forced rebuild failed", file=sys.stderr)
        sys.exit(1)
'''


def require(condition: bool, message: str) -> None:
    if not condition:
        raise policy.ContractError(message)


# Variables the stages may receive whatever the policy passes them.
ALLOWED_ENVIRONMENT = frozenset({
    "PATH", "LANG", "LC_ALL", "LC_CTYPE", "NIX_REMOTE",
    "NIX_SSL_CERT_FILE", "SSL_CERT_FILE", "http_proxy",
    "https_proxy", "no_proxy", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY",
    # macOS CoreFoundation injects __CF_USER_TEXT_ENCODING into every
    # child process; nothing in this repository sets or forwards it.
    # Without it this contract cannot pass on a Mac at all -- it reports
    # "inherited credential/config variables" for a locale hint that
    # carries no credential and says nothing about the policy under
    # test, and that failure masks the real assertions behind it.
    "__CF_USER_TEXT_ENCODING",
})


@cache
def surroundings_environment() -> dict[str, str]:
    """The environment a child started with an empty one receives anyway.

    A process tracer can put itself back into the environment of every
    process it starts, so a command stays traced when its parent builds a
    fresh environment for it: Agent Harbor's command-trace shim adds
    ``LD_PRELOAD`` (``DYLD_INSERT_LIBRARIES`` on macOS),
    ``AH_CMDTRACE_SOCKET`` and ``POSIX_SPAWN_USEVFORK``
    (``specs/Command-Execution-Tracing.md``, "Propagation adds the shim to a
    child's preload list"). What arrives in a child started with no
    environment at all comes from the surroundings, not from the policy, so
    the stages may receive it too, with the same values
    (``issues/2026-11-09-the-cargo-registry-contract-fails-on-every-tree-under-the-command-trace-shim.org``).
    """

    probe = subprocess.run(
        [sys.executable, "-I", "-c", "import json, os; print(json.dumps(dict(os.environ)))"],
        env={},
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    require(
        probe.returncode == 0,
        f"the empty-environment probe failed: {probe.stderr.strip()}",
    )
    return json.loads(probe.stdout)


def inherited_variables(
    environment: dict[str, str], surroundings: dict[str, str]
) -> list[str]:
    """The names in a stage's environment the policy must not have passed.

    A variable is allowed by name (``ALLOWED_ENVIRONMENT``), or when the
    surroundings give it to any child (``surroundings_environment``) with
    the same value. A value that differs from the surroundings' one, such as
    a preload list with another library in it, came from the policy.
    """

    return sorted(
        name
        for name, value in environment.items()
        if name not in ALLOWED_ENVIRONMENT and surroundings.get(name) != value
    )


def verify_inherited_variable_check() -> int:
    """Pin ``inherited_variables`` on fixed surroundings; return the cases run."""

    shim = {
        "LD_PRELOAD": "/nix/store/shim/lib/libah_command_trace_shim.so",
        "AH_CMDTRACE_SOCKET": "/run/user/1000/ah-cmdtrace.sock",
        "POSIX_SPAWN_USEVFORK": "1",
    }
    cases = (
        # The tracer's own variables, as it gives them to every child.
        ({"PATH": "/bin", **shim}, shim, []),
        ({"PATH": "/bin", **shim}, {}, sorted(shim)),
        # A credential stays inherited under a tracer too.
        ({"HOME": "/home/u", "GITHUB_TOKEN": "t", **shim}, shim, ["GITHUB_TOKEN", "HOME"]),
        # A value is allowed only under the name the surroundings give it:
        # a credential that happens to equal one of the tracer's values
        # (here POSIX_SPAWN_USEVFORK's) is still inherited.
        ({"GITHUB_TOKEN": shim["POSIX_SPAWN_USEVFORK"], **shim}, shim, ["GITHUB_TOKEN"]),
        # A preload list the policy passed on, with another library in it.
        (
            {**shim, "LD_PRELOAD": f"/evil.so:{shim['LD_PRELOAD']}"},
            shim,
            ["LD_PRELOAD"],
        ),
    )
    for environment, surroundings, expected in cases:
        got = inherited_variables(environment, surroundings)
        require(
            got == expected,
            f"inherited_variables({sorted(environment)}, {sorted(surroundings)}) "
            f"returned {got}, expected {expected}",
        )
    return len(cases)


def active_shell_lines(source: str) -> list[str]:
    """Compare executable commands rather than reassuring comments."""

    return [
        line.strip()
        for line in source.splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]


def validate_protected_wiring(
    workflow: str, justfile: str, wrapper: str, mandatory_main: str
) -> None:
    """Bind the fast oracle to an unconditional *separate* protected CI step."""

    try:
        document = yaml.safe_load(workflow)
    except yaml.YAMLError as error:
        raise policy.ContractError(f"Cargo FOD protected CI is invalid YAML: {error}") from error
    require(isinstance(document, dict), "Cargo FOD protected CI is not a workflow")
    jobs = document.get("jobs")
    require(isinstance(jobs, dict), "Cargo FOD protected CI has no jobs")
    lint = jobs.get("lint")
    # The labels must still select a self-hosted Linux x64 runner -- moving
    # this gate to a GitHub-hosted or foreign-OS runner is the "moved" this
    # check exists to catch. Which *class* of self-hosted runner serves it is
    # a capacity decision, not a policy one, so extra labels are allowed:
    # `lint` substitutes the devshell and builds the workspace, so it needs a
    # warm CARGO_TARGET_DIR and carries `bare-metal` for the same reason ten
    # other cargo-heavy jobs do (an ephemeral guest measured 120m52s ->
    # cancelled against 19m01s bare-metal on the same tree). Pinning the set
    # exactly made that capacity fix fail this contract instead.
    lint_labels = lint.get("runs-on") if isinstance(lint, dict) else None
    require(
        isinstance(lint, dict)
        and isinstance(lint_labels, list)
        and {"self-hosted", "linux", "x64"}.issubset(set(lint_labels))
        and "continue-on-error" not in lint,
        "Cargo FOD protected lint job is skipped, masked, or moved",
    )
    # The lint job carries exactly the same-repository condition (it runs for a pull request only when the pull
    # request's branch is in this repository); a missing or any other condition is refused.
    require(
        lint.get("if") == SAME_REPOSITORY,
        f"Cargo FOD protected lint job must carry exactly the same-repository condition, found {lint.get('if')!r}",
    )
    steps = lint.get("steps")
    require(isinstance(steps, list), "Cargo FOD protected lint steps disappeared")
    parsed_steps: dict[str, dict] = {}
    for name in (COLD_STEP, ARTIFACT_STEP, POLICY_STEP):
        matches = [step for step in steps if isinstance(step, dict) and step.get("name") == name]
        require(len(matches) == 1, f"Cargo FOD protected CI needs one effective {name}")
        parsed_steps[name] = matches[0]
    cold, artifact, gate = (parsed_steps[name] for name in (COLD_STEP, ARTIFACT_STEP, POLICY_STEP))
    require(
        steps.index(cold) + 1 == steps.index(artifact)
        and steps.index(artifact) + 1 == steps.index(gate),
        "Cargo FOD protected step must precede the adjacent artifact oracle and policy",
    )
    raw_job = job_block(workflow, "lint", "ci.yml/Cargo FOD")
    raw_cold = step_block(raw_job, COLD_STEP, "ci.yml/Cargo FOD")
    raw_artifact = step_block(raw_job, ARTIFACT_STEP, "ci.yml/Cargo FOD")
    require(
        raw_job.index(raw_cold) < raw_job.index(raw_artifact)
        and raw_job.count(f"run: just {JUST_TARGET}") == 1,
        "Cargo FOD protected raw step is duplicated or reordered",
    )
    require(
        set(cold) == {"name", "run"}
        and cold["run"] == f"just {JUST_TARGET}"
        and step_property_lines(raw_cold, "run") == [f"run: just {JUST_TARGET}"]
        and step_property_lines(raw_cold, "uses") == []
        and step_property_lines(raw_cold, "if") == []
        and step_property_lines(raw_cold, "continue-on-error") == [],
        "Cargo FOD protected step must run the exact oracle unconditionally",
    )

    lines = justfile.splitlines()
    starts = [index for index, line in enumerate(lines) if line == f"{JUST_TARGET}:"]
    require(len(starts) == 1, "Cargo FOD Just target is missing or duplicated")
    end = starts[0] + 1
    while end < len(lines) and (not lines[end].strip() or lines[end].startswith(" ")):
        end += 1
    active_body = [
        line.rstrip()
        for line in lines[starts[0] + 1 : end]
        if line.strip() and not line.lstrip().startswith("#")
    ]
    require(
        active_body == ['    @"{{root-dir}}/tests/cargo-registry-fod-contract-test"'],
        "Cargo FOD Just target disconnected or failure-masked its wrapper",
    )
    expected_wrapper = [
        "set -euo pipefail",
        'root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"',
        'log_dir="${AH_TEST_LOG_DIR:-${root}/.result/test-logs}"',
        'mkdir -p "$log_dir"',
        'log_file="$(mktemp "${log_dir}/cargo-registry-fod-contract.XXXXXX.log")"',
        "fail() {",
        "printf 'Cargo FOD cold/warm regression failed; log: %s (%s bytes)\\n' \\",
        '"$log_file" "$(wc -c <"$log_file")" >&2',
        "exit 1",
        "}",
        'python3 "${root}/tests/cargo_registry_fod_contract.py" >"$log_file" 2>&1 || fail',
        "printf 'ok: Cargo fixed-output archive cold/warm and rebuild contract\\n'",
    ]
    require(
        active_shell_lines(wrapper) == expected_wrapper,
        "Cargo FOD protected wrapper weakened its log or nonzero exit",
    )
    import_line = "from cargo_registry_fod_contract import verify_fod_regressions"
    call_line = "    verify_fod_regressions()\n"
    source_line = "    sources = repository_sources()"
    # The prewarm list must be the REAL derivation's own inputDrvs, read back
    # out of the same inspected derivation the gate builds -- never a literal,
    # an empty list, or anything the caller invented.
    inputs_line = "        ) = inspect_helper(expression)"
    fod_line = "        build_exact_fod(crate_drv, crate_inputs)"
    offline_line = "        build_offline_package(package_drv, package_output, cargo_deps)"
    require(
        mandatory_main.count(import_line) == 1
        and mandatory_main.count(call_line) == 1
        and mandatory_main.count(source_line) == 1
        and mandatory_main.count(inputs_line) == 1
        and mandatory_main.count(fod_line) == 1
        and mandatory_main.count(offline_line) == 1
        and mandatory_main.index(import_line) < mandatory_main.index(call_line)
        < mandatory_main.index(source_line)
        and mandatory_main.index(inputs_line) < mandatory_main.index(fod_line)
        and mandatory_main.index(fod_line) < mandatory_main.index(offline_line),
        "mandatory real Cargo policy disconnected the cold/warm, prewarm, or "
        "offline oracle",
    )


def fake_nix_source(output: Path, ledger: Path, scenario: str) -> str:
    """Embed all fixture paths: the real policy does not forward test vars."""

    substitutions = {
        "__OUTPUT__": repr(str(output)),
        "__OTHER_OUTPUT__": repr(str(output) + ".other"),
        "__LEDGER__": repr(str(ledger)),
        "__SCENARIO__": repr(scenario),
        "__ARCHIVE_HEX__": repr(FIXTURE_ARCHIVE.hex()),
        "__STATIC_URL__": repr(policy.STATIC_URL),
        "__API_URL__": repr(policy.API_URL),
        "__TARGET__": repr(f"{TARGET_DRV}^out"),
    }
    source = FAKE_NIX
    for marker, replacement in substitutions.items():
        require(source.count(marker) == 1, f"fake Nix marker {marker} changed")
        source = source.replace(marker, replacement)
    return source


def exercise(
    build_fod: Callable[[str, list[str]], None],
    scenario: str,
    *,
    warm: bool = False,
    expected_failure: str | None = None,
    expected_calls: int = 3,
    inputs: list[str] | None = None,
) -> None:
    """Run the unmodified policy through a disposable, stateful fake Nix."""

    inputs = PREWARM_INPUTS if inputs is None else inputs

    with tempfile.TemporaryDirectory(prefix="cargo-fod-cold-warm-") as temp:
        directory = Path(temp)
        bin_dir = directory / "bin"
        bin_dir.mkdir()
        output = directory / "crate-output.tar.gz"
        ledger = directory / "nix-calls.jsonl"
        fake_nix = bin_dir / "nix"
        fake_nix.write_text(fake_nix_source(output, ledger, scenario), encoding="utf-8")
        fake_nix.chmod(0o755)
        if warm:
            output.write_bytes(FIXTURE_ARCHIVE)

        hostile_environment = {
            "PATH": f"{bin_dir}:{os.environ.get('PATH', '')}",
            "HOME": str(directory / "sensitive-home"),
            "XDG_CONFIG_HOME": str(directory / "sensitive-config"),
            "GITHUB_TOKEN": "sensitive-runner-token",
            "NIX_CONFIG": "access-tokens = sensitive-token",
            "SSH_AUTH_SOCK": str(directory / "sensitive-ssh"),
        }
        with patch.dict(os.environ, hostile_environment), patch.object(
            policy, "CRATE_CHECKSUM", FIXTURE_HASH
        ):
            error = None
            try:
                build_fod(TARGET_DRV, inputs)
            except policy.ContractError as caught:
                error = caught

        if expected_failure is None:
            require(error is None, f"{scenario} unexpectedly failed: {error}")
        else:
            require(error is not None, f"{scenario} accepted an invalid FOD stage")
            require(
                expected_failure in str(error),
                f"{scenario} failed outside its intended check: {error}",
            )

        calls = (
            [json.loads(line) for line in ledger.read_text(encoding="utf-8").splitlines()]
            if ledger.exists()
            else []
        )
        require(
            len(calls) == expected_calls,
            f"{scenario} used {len(calls)} Nix stages rather than {expected_calls}",
        )
        exact_drv = f"{TARGET_DRV}^out"
        # Stage 1 pre-realizes ONLY the transport inputs, WITH substitution.
        # Stages 2 and 3 are byte-identical to the two this contract has
        # always pinned: the non-substituted cold realization and the forced
        # static-CDN rebuild comparison.
        prewarm = [
            "build",
            "--no-link",
            "--print-out-paths",
            "--print-build-logs",
            *inputs,
        ]
        common = [
            "build",
            "--option",
            "substitute",
            "false",
            "--no-link",
            "--print-out-paths",
            "--print-build-logs",
            exact_drv,
        ]
        expected_argv = [prewarm, common, common[:1] + ["--rebuild"] + common[1:]][
            :expected_calls
        ]
        require(
            [call["args"] for call in calls] == expected_argv,
            f"{scenario} lost prewarm-first or cold-first ordering, the exact drv, "
            "or substitute confinement",
        )
        if calls:
            # The whole point of the prewarm is that substitution stays ON for
            # it: `--option substitute false` is global, so carrying it here
            # would once again force a source build of the entire input
            # closure on a cold runner.
            require(
                "--option" not in calls[0]["args"]
                and "substitute" not in calls[0]["args"]
                and "--rebuild" not in calls[0]["args"],
                f"{scenario} disabled substitution or forced a rebuild during the "
                "transport prewarm",
            )
            require(
                all(TARGET_DRV not in argument for argument in calls[0]["args"]),
                f"{scenario} pre-realized the target derivation instead of its inputs",
            )
            require(
                calls[0]["had_output"] == warm,
                f"{scenario} did not exercise the intended cold/warm prewarm stage",
            )
        if len(calls) >= 2:
            # Proves the prewarm did not realize the target: the cold
            # realization must still find no output waiting for it.
            require(
                calls[1]["had_output"] == warm,
                f"{scenario} did not exercise the intended cold/warm first "
                "realization stage",
            )
        if len(calls) == 3:
            require(
                calls[2]["had_output"],
                f"{scenario} rebuilt without an already valid first output",
            )
        surroundings = surroundings_environment()
        for index, call in enumerate(calls):
            inherited = inherited_variables(call["env"], surroundings)
            require(
                not inherited,
                f"{scenario} stage {index + 1} inherited credential/config variables: "
                f"{', '.join(inherited)}",
            )


def mutated_function(source: str, old: str, new: str) -> Callable[[str], None]:
    """Compile one syntax-valid hostile edit without touching the worktree."""

    require(old in source, f"FOD mutation anchor disappeared: {old!r}")
    changed = source.replace(old, new, 1)
    namespace = vars(policy).copy()
    namespace["CRATE_CHECKSUM"] = FIXTURE_HASH
    exec(compile(changed, "<cargo-fod-mutant>", "exec"), namespace)
    return namespace["build_exact_fod"]


def replace_once(source: str, old: str, new: str, mutation: str) -> str:
    require(source.count(old) == 1, f"{mutation} source anchor is not unique")
    return source.replace(old, new, 1)


# The one condition the protected lint job carries, compared character for character with its `if:`.
SAME_REPOSITORY = (
    "github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository"
)
LINT_CONDITION_REFUSAL = "Cargo FOD protected lint job must carry exactly the same-repository condition"


def verify_protected_wiring_mutations(
    workflow: str, justfile: str, wrapper: str, mandatory_main: str
) -> int:
    """Reject deleting, masking, or disconnecting the independent CI step."""

    raw_job = job_block(workflow, "lint", "ci.yml/Cargo FOD")
    raw_cold = step_block(raw_job, COLD_STEP, "ci.yml/Cargo FOD")
    raw_artifact = step_block(raw_job, ARTIFACT_STEP, "ci.yml/Cargo FOD")

    def changed_step(old: str, new: str, name: str) -> str:
        return replace_once(workflow, raw_cold, raw_cold.replace(old, new, 1), name)

    removed_step = replace_once(workflow, raw_cold, "", "deleted protected step")
    lint_if = f"  lint:\n    if: {SAME_REPOSITORY}\n"
    reordered_step = replace_once(
        removed_step,
        raw_artifact,
        raw_artifact + raw_cold,
        "reordered protected step",
    )
    mutations: list[tuple[str, str, str, str, str]] = [
        (
            "lint condition changed",
            replace_once(
                workflow,
                lint_if,
                "  lint:\n    if: github.event_name != 'pull_request' || github.event.pull_request.head.repo.owner.login"
                " == github.repository_owner\n",
                "lint condition changed",
            ),
            justfile,
            wrapper,
            mandatory_main,
        ),
        (
            "lint condition removed",
            replace_once(workflow, lint_if, "  lint:\n", "lint condition removed"),
            justfile,
            wrapper,
            mandatory_main,
        ),
        (
            "lint condition extra clause",
            replace_once(
                workflow,
                lint_if,
                f"  lint:\n    if: ({SAME_REPOSITORY}) && (github.run_attempt == '1')\n",
                "lint condition extra clause",
            ),
            justfile,
            wrapper,
            mandatory_main,
        ),
        ("step deleted", removed_step, justfile, wrapper, mandatory_main),
        (
            "step and policy oracle deleted",
            removed_step,
            justfile,
            wrapper,
            replace_once(
                replace_once(
                    mandatory_main,
                    "    from cargo_registry_fod_contract import verify_fod_regressions\n",
                    "",
                    "policy oracle import deleted",
                ),
                "    verify_fod_regressions()\n",
                "",
                "policy oracle call deleted",
            ),
        ),
        ("step reordered", reordered_step, justfile, wrapper, mandatory_main),
        (
            "step skipped",
            changed_step("        run:", "        if: false\n        run:", "step skipped"),
            justfile,
            wrapper,
            mandatory_main,
        ),
        (
            "step masked",
            changed_step(
                f"run: just {JUST_TARGET}",
                f"run: just {JUST_TARGET} || true",
                "step masked",
            ),
            justfile,
            wrapper,
            mandatory_main,
        ),
        (
            "step continue-on-error",
            changed_step(
                "        run:",
                "        continue-on-error: true\n        run:",
                "step continue-on-error",
            ),
            justfile,
            wrapper,
            mandatory_main,
        ),
        (
            "step disconnected",
            changed_step(f"run: just {JUST_TARGET}", "run: true", "step disconnected"),
            justfile,
            wrapper,
            mandatory_main,
        ),
        (
            "duplicate run key",
            changed_step(
                f"run: just {JUST_TARGET}",
                f"run: just {JUST_TARGET}\n        run: just {JUST_TARGET}",
                "duplicate run key",
            ),
            justfile,
            wrapper,
            mandatory_main,
        ),
        (
            "duplicate effective step",
            replace_once(workflow, raw_cold, raw_cold + raw_cold, "duplicate step"),
            justfile,
            wrapper,
            mandatory_main,
        ),
        (
            "Just disconnected",
            workflow,
            replace_once(
                justfile,
                '    @"{{root-dir}}/tests/cargo-registry-fod-contract-test"',
                "    @true",
                "Just disconnected",
            ),
            wrapper,
            mandatory_main,
        ),
        (
            "wrapper masked",
            workflow,
            justfile,
            replace_once(wrapper, '2>&1 || fail', '2>&1 || true', "wrapper masked"),
            mandatory_main,
        ),
        (
            "real policy call removed",
            workflow,
            justfile,
            wrapper,
            replace_once(
                mandatory_main,
                "    verify_fod_regressions()\n",
                "",
                "real policy call removed",
            ),
        ),
        (
            "real offline gate removed",
            workflow,
            justfile,
            wrapper,
            replace_once(
                mandatory_main,
                "        build_offline_package(package_drv, package_output, cargo_deps)",
                "        pass",
                "real offline gate removed",
            ),
        ),
        (
            "prewarm inputs disconnected",
            workflow,
            justfile,
            wrapper,
            replace_once(
                mandatory_main,
                "        build_exact_fod(crate_drv, crate_inputs)",
                "        build_exact_fod(crate_drv, [])",
                "prewarm inputs disconnected",
            ),
        ),
        (
            "prewarm inputs not derived from the real derivation",
            workflow,
            justfile,
            wrapper,
            replace_once(
                mandatory_main,
                "        ) = inspect_helper(expression)",
                '        ) = (*inspect_helper(expression)[:4], ["/nix/store/x.drv^out"])',
                "prewarm inputs not derived",
            ),
        ),
    ]
    for name, mutated_workflow, mutated_just, mutated_wrapper, mutated_main in mutations:
        try:
            validate_protected_wiring(
                mutated_workflow, mutated_just, mutated_wrapper, mutated_main
            )
        except policy.ContractError as error:
            if name.startswith("lint condition ") and LINT_CONDITION_REFUSAL not in str(error):
                raise policy.ContractError(
                    f"Cargo FOD protected oracle refused {name} for another reason: {error}"
                ) from error
            continue
        raise policy.ContractError(f"Cargo FOD protected oracle accepted {name}")
    return len(mutations)


def verify_fod_regressions() -> None:
    """Reject fresh-runner regression, warm reuse, and control-flow waivers."""

    workflow = WORKFLOW.read_text(encoding="utf-8")
    justfile = JUSTFILE.read_text(encoding="utf-8")
    wrapper = WRAPPER.read_text(encoding="utf-8")
    mandatory_main = inspect.getsource(policy.main)
    validate_protected_wiring(workflow, justfile, wrapper, mandatory_main)
    wiring_mutants = verify_protected_wiring_mutations(
        workflow, justfile, wrapper, mandatory_main
    )
    inherited_cases = verify_inherited_variable_check()

    cases = (
        ("cold", False, None, 3),
        ("warm", True, None, 3),
        ("prewarm-error", False, "transport prewarm failed", 1),
        ("prewarm-api", False, "prewarm contacted the crates.io API", 1),
        ("realize-error", False, "realization failed", 2),
        ("rebuild-error", False, "rebuild failed", 3),
        ("realize-extra-output", False, "unexpected outputs", 2),
        ("rebuild-extra-output", False, "unexpected output", 3),
        ("rebuild-other-output", False, "unexpected output", 3),
        ("realize-api", False, "contacted the crates.io API", 2),
        ("rebuild-api", False, "contacted the crates.io API", 3),
        ("rebuild-no-static", False, "did not fetch the static URL", 3),
        ("realize-bad-hash", False, "checksum changed", 2),
        ("rebuild-bad-hash", False, "checksum changed", 3),
        ("realize-not-file", False, "not a regular file", 2),
        ("rebuild-not-file", False, "not a regular file", 3),
    )
    for scenario, warm, failure, call_count in cases:
        exercise(
            policy.build_exact_fod,
            scenario,
            warm=warm,
            expected_failure=failure,
            expected_calls=call_count,
        )

    # Caller-supplied prewarm lists that would defeat the design must be
    # refused before Nix is invoked at all, so neither can ever turn the cold
    # realization into a warm one or silently pre-realize nothing.
    guard_cases = (
        (
            PREWARM_INPUTS + [f"{TARGET_DRV}^out"],
            "must not name the target derivation",
        ),
        ([], "no input derivations to realize"),
    )
    for guard_inputs, guard_failure in guard_cases:
        exercise(
            policy.build_exact_fod,
            "cold",
            inputs=guard_inputs,
            expected_failure=guard_failure,
            expected_calls=0,
        )

    source = inspect.getsource(policy.build_exact_fod)
    rebuilt_call = '''    rebuilt = run(
        build_command[:2] + ["--rebuild"] + build_command[2:],
        env=credential_free_environment(),
    )'''
    mutations = (
        # The two mutants the transport prewarm exists to make impossible.
        (
            "prewarm the target itself",
            "        *input_selections,\n    ]",
            '        *input_selections,\n        f"{crate_drv}^out",\n    ]',
            "cold",
            False,
        ),
        (
            "leave substitution disabled during the prewarm",
            '        "nix",\n        "build",\n        "--no-link",',
            '        "nix",\n        "build",\n        "--option",\n'
            '        "substitute",\n        "false",\n        "--no-link",',
            "cold",
            False,
        ),
        (
            "skip the transport prewarm",
            "    prewarmed = run(prewarm_command, env=credential_free_environment())",
            '    prewarmed = subprocess.CompletedProcess(prewarm_command, 0, "", "")',
            "cold",
            False,
        ),
        (
            "mask prewarm exit",
            "        prewarmed.returncode == 0,",
            "        prewarmed.returncode == 0 or True,",
            "prewarm-error",
            False,
        ),
        (
            "leak prewarm credentials",
            "    prewarmed = run(prewarm_command, env=credential_free_environment())",
            "    prewarmed = run(prewarm_command, env=os.environ.copy())",
            "cold",
            False,
        ),
        (
            "waive the prewarm API ban",
            "        API_URL not in prewarmed.stderr,",
            "        True,",
            "prewarm-api",
            False,
        ),
        ("remove forced rebuild", rebuilt_call, "    rebuilt = realized", "warm", True),
        (
            "rebuild before first realization",
            "    realized = run(build_command, env=credential_free_environment())",
            '''    premature = run(build_command[:2] + ["--rebuild"] + build_command[2:],
                    env=credential_free_environment())
    realized = run(build_command, env=credential_free_environment())''',
            "cold", False,
        ),
        (
            "mask first exit", "realized.returncode == 0",
            "realized.returncode == 0 or True", "realize-error", False,
        ),
        (
            "mask rebuild exit", "rebuilt.returncode == 0",
            "rebuilt.returncode == 0 or True", "rebuild-error", False,
        ),
        (
            "permit substitutes", '        "false",',
            '        "true",', "cold", False,
        ),
        (
            "leak first-stage credentials",
            "    realized = run(build_command, env=credential_free_environment())",
            "    realized = run(build_command, env=os.environ.copy())",
            "cold", False,
        ),
        (
            "leak rebuild credentials",
            "        env=credential_free_environment(),\n    )\n    require(rebuilt.returncode",
            "        env=os.environ.copy(),\n    )\n    require(rebuilt.returncode",
            "cold", False,
        ),
        (
            "permit rebuild substitutes",
            'build_command[:2] + ["--rebuild"] + build_command[2:]',
            'build_command[:2] + ["--rebuild", "--option", "substitute", "true"] '
            "+ build_command[2:]",
            "cold", False,
        ),
        (
            "weaken output equality", "rebuilt_outputs == realized_outputs",
            "len(rebuilt_outputs) == 1", "rebuild-other-output", False,
        ),
        (
            "waive static URL", "STATIC_URL in rebuilt.stderr",
            "True", "rebuild-no-static", False,
        ),
        (
            "waive first API ban", "API_URL not in realized.stderr",
            "True", "realize-api", False,
        ),
        (
            "waive rebuild API ban", "API_URL not in rebuilt.stderr",
            "True", "rebuild-api", False,
        ),
        (
            "waive first checksum",
            "hashlib.sha256(realized_archive.read_bytes()).hexdigest() == CRATE_CHECKSUM",
            "True", "realize-bad-hash", False,
        ),
        (
            "waive rebuild checksum",
            "hashlib.sha256(rebuilt_archive.read_bytes()).hexdigest() == CRATE_CHECKSUM",
            "True", "rebuild-bad-hash", False,
        ),
    )
    expected_by_scenario = {
        scenario: (failure, call_count)
        for scenario, _warm, failure, call_count in cases
    }
    for name, old, new, scenario, warm in mutations:
        mutant = mutated_function(source, old, new)
        expected_failure, expected_calls = expected_by_scenario[scenario]
        try:
            exercise(
                mutant,
                scenario,
                warm=warm,
                expected_failure=expected_failure,
                expected_calls=expected_calls,
            )
        except policy.ContractError:
            continue
        raise policy.ContractError(f"FOD oracle accepted hostile mutation: {name}")

    print(
        f"validated {len(cases)} prewarm/cold/warm and failure scenarios plus "
        f"{len(guard_cases)} prewarm-input guard cases and {inherited_cases} "
        "inherited-variable cases; "
        f"rejected {len(mutations)} FOD and {wiring_mutants} protected-CI mutations"
    )


if __name__ == "__main__":
    verify_fod_regressions()
