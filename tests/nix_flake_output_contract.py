#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract for current CLI flake outputs and installer evaluation."""

from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import tempfile
from dataclasses import dataclass
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]

WORKFLOW = ROOT / ".github/workflows/cloud-adapter-mocks.yml"
MOCK_RUNNER = ROOT / "tests/mock-cloud/run.sh"
MOCK_TOOLS = ROOT / "tests/mock-cloud/mocks.nix"
MOCK_README = ROOT / "tests/mock-cloud/README.md"
GENERATOR = ROOT / "scripts/generate-install-script.sh"
HELPER = ROOT / "scripts/nix-pkg-build.sh"
OVERRIDE_SHIM = ROOT / "scripts/nix-override-shim.sh"
NIX_CI_WORKFLOW = ROOT / ".github/workflows/nix-ci.yml"
CI_WORKFLOW = ROOT / ".github/workflows/ci.yml"
JUSTFILE = ROOT / "Justfile"

LINUX_PATTERN = ".#packages.{system}.agent-harbor"
DARWIN_PATTERN = ".#packages.{system}.ah"
AGENTS_PATTERN = ".#packages.{system}.ah-agents"
STALE_OUTPUT = "agent-harbor-cli"


class ContractError(RuntimeError):
    """A contract assertion failed."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def indentation(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def job_block(text: str, name: str, source: str) -> str:
    """Return one top-level Actions job without parsing untrusted YAML."""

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
    """Return one named Actions step from an already isolated job block."""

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


def validate_authenticated_checkout(
    workflow: str,
    *,
    workflow_name: str,
    job_name: str,
    publisher_name: str,
) -> str:
    """Validate token scope, checkout disposal, and publisher-step ordering."""

    source = f"{workflow_name}/{job_name}"
    job = job_block(workflow, job_name, workflow_name)
    token_step = step_block(job, "Generate token for internal submodules", source)
    checkout_step = step_block(job, "Checkout code with internal submodules", source)
    setup_step = step_block(job, "Setup Nix", source)
    publisher_step = step_block(job, publisher_name, source)

    require(
        job.index(token_step)
        < job.index(checkout_step)
        < job.index(setup_step)
        < job.index(publisher_step),
        f"{source}: token, checkout, setup, and publisher steps are out of order",
    )
    required_token_lines = (
        "uses: actions/create-github-app-token@v3",
        "id: submodule-token",
        "app-id: ${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}",
        "private-key: ${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}",
        "owner: ${{ github.repository_owner }}",
        "repositories: |",
        "agent-harbor",
        "agent-harbor-public",
        "platform",
        "permission-contents: read",
    )
    token_lines = [line.strip() for line in token_step.splitlines() if line.strip()]
    for line in required_token_lines:
        require(
            token_lines.count(line) == 1,
            f"{source}: token step must contain {line!r} exactly once",
        )
    repositories_index = token_lines.index("repositories: |")
    permission_index = token_lines.index("permission-contents: read")
    require(
        token_lines[repositories_index + 1 : permission_index]
        == ["agent-harbor", "agent-harbor-public", "platform"],
        f"{source}: App token repository scope changed",
    )
    require(
        "permission-contents: write" not in token_step,
        f"{source}: submodule token must not receive write access",
    )
    require(
        "uses: actions/checkout@v5" in checkout_step
        and "submodules: recursive" in checkout_step
        and "token: ${{ steps.submodule-token.outputs.token }}" in checkout_step
        and "persist-credentials: false" in checkout_step,
        f"{source}: recursive checkout must consume and discard the App token",
    )
    require(
        job.count("${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}") == 1
        and job.count("${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}") == 1
        and job.count("${{ steps.submodule-token.outputs.token }}") == 1,
        f"{source}: submodule credentials escaped their token/checkout steps",
    )
    require(
        "uses: metacraft-labs/devops-modules/.github/setup-nix@main" in setup_step,
        f"{source}: authenticated checkout must precede the shared setup action",
    )
    require(
        publisher_step.count("AH_PLATFORM_DIR: ${{ github.workspace }}/platform") == 1,
        f"{source}: publisher must select the authenticated platform checkout",
    )
    job_without_publisher = job.replace(publisher_step, "", 1)
    require(
        "AH_PLATFORM_DIR" not in job_without_publisher,
        f"{source}: AH_PLATFORM_DIR must remain scoped to the publisher step",
    )
    require(
        "submodule-token.outputs.token" not in setup_step + publisher_step,
        f"{source}: checkout token reached a post-checkout step",
    )
    return publisher_step


def write_executable(path: Path, contents: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(contents, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


def clean_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = os.environ.copy()
    for name in (
        "AH_BIN",
        "AH_PLATFORM_DIR",
        "BASH_ENV",
        "ENV",
        "GITHUB_OUTPUT",
        "NO_COLOR",
    ):
        env.pop(name, None)
    for name in tuple(env):
        if name.startswith("BASH_FUNC_"):
            env.pop(name)
    env["NO_COLOR"] = "1"
    if extra:
        env.update(extra)
    return env


def run(
    argv: list[str],
    *,
    env: dict[str, str] | None = None,
    cwd: Path = ROOT,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        argv,
        cwd=cwd,
        env=env,
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


def validate_sources(overrides: dict[Path, str] | None = None) -> None:
    overrides = overrides or {}

    def source(path: Path) -> str:
        return overrides.get(path, read(path))

    workflow = source(WORKFLOW)
    mock_runner = source(MOCK_RUNNER)
    mock_tools = source(MOCK_TOOLS)
    mock_readme = source(MOCK_README)
    generator = source(GENERATOR)
    helper = source(HELPER)
    override_shim = source(OVERRIDE_SHIM)
    nix_ci = source(NIX_CI_WORKFLOW)
    ci = source(CI_WORKFLOW)
    justfile = source(JUSTFILE)

    cloud_publisher = validate_authenticated_checkout(
        workflow,
        workflow_name="cloud-adapter-mocks.yml",
        job_name="mocks",
        publisher_name="Build ah",
    )
    devshell_publisher = validate_authenticated_checkout(
        nix_ci,
        workflow_name="nix-ci.yml",
        job_name="build-devshell",
        publisher_name="Build and push devshell to Attic",
    )
    package_publisher = validate_authenticated_checkout(
        nix_ci,
        workflow_name="nix-ci.yml",
        job_name="build-package",
        publisher_name="Build, push to Attic, and collect metadata",
    )

    require(
        "nix build .#agent-harbor --print-build-logs" in cloud_publisher,
        "cloud-adapter workflow must build the exported .#agent-harbor output",
    )
    require(
        workflow.count("uses: actions/create-github-app-token@v3") == 1
        and workflow.count("permission-contents: read") == 1,
        "cloud-adapter workflow must mint one read-only submodule token",
    )
    require(
        "submodules: recursive" in workflow
        and "token: ${{ steps.submodule-token.outputs.token }}" in workflow
        and "persist-credentials: false" in workflow,
        "cloud-adapter workflow must authenticate then discard recursive checkout access",
    )
    require(
        "source ./scripts/nix-override-shim.sh" in cloud_publisher,
        "cloud-adapter build must override platform with its authenticated checkout",
    )
    require(
        'echo "AH_BIN=$(realpath result/bin/ah)" >> "$GITHUB_ENV"' in cloud_publisher,
        "cloud-adapter workflow must publish the built ah path",
    )
    require(
        'nix build "$REPO#agent-harbor" --no-link --print-out-paths' in mock_runner,
        "mock fallback must build the repository's agent-harbor output",
    )
    require(
        'if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then' in mock_runner,
        "mock runner must remain sourceable for executable fallback tests",
    )
    require(
        'return "$resolve_status"' in mock_runner,
        "mock runner must preserve fallback failures across the outer capture",
    )
    require(
        "builtins.readFile ../../flake.lock" in mock_tools
        and "builtins.fetchTree lock.nodes.${nixpkgsNode}.locked" in mock_tools,
        "mock tools must resolve nixpkgs from the repository flake lock",
    )
    require(
        "import <nixpkgs>" not in mock_tools,
        "mock tools must not depend on ambient NIX_PATH state",
    )
    require(
        "nix .#agent-harbor if AH_BIN is unset" in mock_readme,
        "mock README must document the current fallback output",
    )

    active_stale_sources = {
        WORKFLOW: workflow,
        MOCK_RUNNER: mock_runner,
        MOCK_README: mock_readme,
        GENERATOR: generator,
    }
    for path, contents in active_stale_sources.items():
        require(
            STALE_OUTPUT not in contents,
            f"active stale flake-output reference remains in {path.relative_to(ROOT)}",
        )

    for pattern in (LINUX_PATTERN, DARWIN_PATTERN, AGENTS_PATTERN):
        require(
            generator.count(f"'{pattern}'") == 1,
            f"installer generator must evaluate {pattern} exactly once",
        )
    for variable in ("linux_env", "darwin_env", "agents_env"):
        require(
            f"if {variable}=$(" in generator,
            f"installer generator must explicitly guard {variable} capture",
        )
    require(
        generator.count('exit "$eval_status"') == 3,
        "each installer evaluation must propagate its originating status",
    )
    require(
        'done <<<"$agents_env"' in generator,
        "agent paths must be parsed from a successful capture, not process substitution",
    )
    require(
        generator.index("mkdir -p") > generator.index('done <<<"$agents_env"'),
        "installer output directory must not be created before all evaluations succeed",
    )

    eval_start = helper.index("cmd_eval() {")
    eval_end = helper.index("# Command: stats", eval_start)
    eval_source = helper[eval_start:eval_end]
    require(
        "if store_path=$(nix eval --raw" in eval_source,
        "nix helper must explicitly guard nix eval",
    )
    require(
        'return "$eval_status"' in eval_source,
        "nix helper must preserve the nix eval status",
    )
    require(
        'if [[ -z "$store_path" ]]; then' in eval_source,
        "nix helper must reject an empty successful outPath",
    )
    require(
        eval_source.index("resolved_platforms+=(")
        < eval_source.index('output_path "$platform"'),
        "nix helper must resolve every platform before publishing output",
    )
    require(
        '*" build "* | *" bundle "* | *" eval "*' in override_shim,
        "Nix override shim must cover build, bundle, and eval",
    )
    require(
        'command nix "$@" --override-input platform "path:${AH_PLATFORM_DIR}"'
        in override_shim,
        "Nix override shim must replace platform with the checked-out local path",
    )
    require(
        'source "${script_dir}/nix-override-shim.sh"' in helper,
        "direct Nix helper calls must load the local-platform override",
    )
    require(
        'if [[ ! -d "${AH_PLATFORM_DIR}/crates" ]]; then' in helper,
        "Nix helper must fail closed when the selected platform checkout is absent",
    )
    require(
        nix_ci.count("uses: actions/create-github-app-token@v3") == 2,
        "both Nix publisher jobs must mint short-lived submodule tokens",
    )
    require(
        nix_ci.count("permission-contents: read") == 2,
        "Nix publisher submodule tokens must be read-only",
    )
    require(
        nix_ci.count("submodules: recursive") == 2,
        "both Nix publisher jobs must check out the platform submodule",
    )
    require(
        nix_ci.count("token: ${{ steps.submodule-token.outputs.token }}") == 2
        and nix_ci.count("persist-credentials: false") == 2,
        "both Nix publisher checkouts must use and discard the short-lived token",
    )
    require(
        nix_ci.count("AH_PLATFORM_DIR: ${{ github.workspace }}/platform") == 2,
        "both Nix publisher steps must select the checked-out platform",
    )
    require(
        './scripts/nix-pkg-build.sh build ".#devShells.${{ matrix.system }}.default"'
        in devshell_publisher,
        "devshell publisher must invoke the helper with its qualified output",
    )
    require(
        'MAIN_PKG=".#packages.${{ matrix.system }}.agent-harbor"' in package_publisher
        and '".#packages.${{ matrix.system }}.ah-agents"' in package_publisher,
        "package publisher must retain both current qualified outputs",
    )
    require(
        "Verify executable Nix flake outputs" in ci
        and "run: just test-nix-flake-output-contract" in ci,
        "lint job must run the executable Nix flake-output contract",
    )
    require(
        "test-nix-flake-output-contract:" in justfile
        and 'tests/nix-flake-output-contract-test"' in justfile,
        "Justfile must expose the Nix flake-output contract",
    )


def assert_source_mutations_rejected() -> int:
    cases = (
        (WORKFLOW, ".#agent-harbor --print", ".#agent-harbor-cli --print"),
        (
            WORKFLOW,
            "source ./scripts/nix-override-shim.sh",
            ": # local override removed",
        ),
        (WORKFLOW, "permission-contents: read", "permission-contents: write"),
        (WORKFLOW, "persist-credentials: false", "persist-credentials: true"),
        (MOCK_RUNNER, '$REPO#agent-harbor"', '$REPO#agent-harbor-cli"'),
        (MOCK_RUNNER, 'return "$resolve_status"', 'fail "masked resolver failure"'),
        (
            MOCK_TOOLS,
            "import nixpkgsSource { inherit system; }",
            "import <nixpkgs> { inherit system; }",
        ),
        (GENERATOR, LINUX_PATTERN, ".#packages.{system}.agent-harbor-cli"),
        (MOCK_README, ".#agent-harbor if", ".#agent-harbor-cli if"),
        (CI_WORKFLOW, "Verify executable Nix flake outputs", "Verify outputs"),
        (GENERATOR, "if linux_env=$(", "linux_env=$("),
        (GENERATOR, "if darwin_env=$(", "darwin_env=$("),
        (GENERATOR, "if agents_env=$(", "agents_env=$("),
        (HELPER, "if store_path=$(nix eval --raw", "store_path=$(nix eval --raw"),
        (OVERRIDE_SHIM, '*" eval "*', '*" flake "*'),
        (
            HELPER,
            'source "${script_dir}/nix-override-shim.sh"',
            ": # local override removed",
        ),
        (
            NIX_CI_WORKFLOW,
            "AH_PLATFORM_DIR: ${{ github.workspace }}/platform",
            "AH_PLATFORM_DIR: /tmp/platform",
        ),
    )
    rejected = 0
    for path, needle, replacement in cases:
        original = read(path)
        require(
            needle in original,
            f"mutation fixture missing from {path.relative_to(ROOT)}",
        )
        mutant = original.replace(needle, replacement, 1)
        try:
            validate_sources({path: mutant})
        except (ContractError, ValueError):
            rejected += 1
        else:
            raise ContractError(
                f"source contract accepted hostile mutation in {path.relative_to(ROOT)}: "
                f"{needle!r}"
            )

    for path, job_name in (
        (WORKFLOW, "mocks"),
        (NIX_CI_WORKFLOW, "build-devshell"),
        (NIX_CI_WORKFLOW, "build-package"),
    ):
        original = read(path)
        job = job_block(original, job_name, path.name)
        checkout = step_block(
            job,
            "Checkout code with internal submodules",
            f"{path.name}/{job_name}",
        )
        setup = step_block(job, "Setup Nix", f"{path.name}/{job_name}")
        placeholder = f"__HOSTILE_CHECKOUT_REORDER_{job_name}__"
        mutant = original.replace(checkout, placeholder, 1)
        mutant = mutant.replace(setup, checkout, 1).replace(placeholder, setup, 1)
        try:
            validate_sources({path: mutant})
        except (ContractError, ValueError):
            rejected += 1
        else:
            raise ContractError(
                f"source contract accepted setup before authenticated checkout in "
                f"{path.name}/{job_name}"
            )
    return rejected


FAKE_NIX = r"""#!/usr/bin/env bash
set -euo pipefail
printf '%q ' "$@" >>"$NIX_CALL_LOG"
printf '\n' >>"$NIX_CALL_LOG"
[[ "${1:-}" == eval ]] || { echo "unexpected nix command: $*" >&2; exit 90; }
target="${@: -1}"
if [[ -n "${NIX_FAIL_MATCH:-}" && "$target" == *"$NIX_FAIL_MATCH"* ]]; then
  exit "${NIX_FAIL_STATUS:-42}"
fi
if [[ -n "${NIX_EMPTY_MATCH:-}" && "$target" == *"$NIX_EMPTY_MATCH"* ]]; then
  exit 0
fi
case "$target" in
  *x86_64-linux*) printf '/nix/store/test-linux-agent-harbor' ;;
  *aarch64-darwin*) printf '/nix/store/test-darwin-agent-harbor' ;;
  *) echo "unexpected eval target: $target" >&2; exit 91 ;;
esac
"""


def helper_env(
    fake_bin: Path, call_log: Path, extra: dict[str, str] | None = None
) -> dict[str, str]:
    values = {
        "PATH": f"{fake_bin}:{os.environ['PATH']}",
        "NIX_CALL_LOG": str(call_log),
    }
    if extra:
        values.update(extra)
    return clean_env(values)


def run_helper_eval(
    helper: Path,
    fake_bin: Path,
    call_log: Path,
    extra: dict[str, str] | None = None,
    output_format: str = "env",
) -> subprocess.CompletedProcess[str]:
    return run(
        [
            "bash",
            str(helper),
            "eval",
            "-o",
            output_format,
            "-p",
            "x86_64-linux,aarch64-darwin",
            LINUX_PATTERN,
        ],
        env=helper_env(fake_bin, call_log, extra),
    )


def assert_helper_behavior() -> int:
    cases = 0
    with tempfile.TemporaryDirectory(prefix="ah-nix-eval-contract-") as raw_tmp:
        tmp = Path(raw_tmp)
        fake_bin = tmp / "bin"
        write_executable(fake_bin / "nix", FAKE_NIX)

        success_log = tmp / "success.calls"
        result = run_helper_eval(HELPER, fake_bin, success_log)
        require(result.returncode == 0, f"helper success failed: {result.stderr}")
        require(
            result.stdout
            == 'STORE_PATH_x86_64_linux="/nix/store/test-linux-agent-harbor"\n'
            'STORE_PATH_aarch64_darwin="/nix/store/test-darwin-agent-harbor"\n',
            f"helper emitted unexpected success output: {result.stdout!r}",
        )
        require(
            success_log.read_text(encoding="utf-8").splitlines()
            == [
                "eval --raw .#packages.x86_64-linux.agent-harbor.outPath ",
                "eval --raw .#packages.aarch64-darwin.agent-harbor.outPath ",
            ],
            "helper did not invoke exact multi-platform nix eval argv",
        )
        cases += 1

        for match, status, expected_calls, output_format in (
            ("x86_64-linux", 42, 1, "env"),
            ("aarch64-darwin", 43, 2, "github"),
        ):
            call_log = tmp / f"fail-{status}.calls"
            github_output = tmp / f"fail-{status}.github-output"
            github_output.write_text("sentinel\n", encoding="utf-8")
            result = run_helper_eval(
                HELPER,
                fake_bin,
                call_log,
                {
                    "NIX_FAIL_MATCH": match,
                    "NIX_FAIL_STATUS": str(status),
                    "GITHUB_OUTPUT": str(github_output),
                },
                output_format,
            )
            require(result.returncode == status, f"helper masked nix exit {status}")
            require(
                result.stdout == "",
                "helper published partial output after eval failure",
            )
            require(
                github_output.read_text(encoding="utf-8") == "sentinel\n",
                "helper modified GITHUB_OUTPUT before all evaluations succeeded",
            )
            require(
                len(call_log.read_text(encoding="utf-8").splitlines())
                == expected_calls,
                "helper continued after a failed nix eval",
            )
            cases += 1

        empty_log = tmp / "empty.calls"
        result = run_helper_eval(
            HELPER,
            fake_bin,
            empty_log,
            {"NIX_EMPTY_MATCH": "aarch64-darwin"},
        )
        require(result.returncode != 0, "helper accepted an empty successful outPath")
        require(
            result.stdout == "",
            "helper published output before rejecting empty outPath",
        )
        cases += 1
    return cases


FAKE_MOCK_NIX = r"""#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$NIX_CALL_LOG"
[[ "${1:-}" == build ]] || exit 90
if [[ -n "${NIX_BUILD_EXIT:-}" ]]; then
  exit "$NIX_BUILD_EXIT"
fi
if [[ -n "${NIX_BUILD_EMPTY:-}" ]]; then
  exit 0
fi
printf '/nix/store/test-agent-harbor\n'
"""


def run_mock_source_command(
    runner: Path,
    repo: Path,
    command: str,
    extra: dict[str, str] | None = None,
) -> tuple[subprocess.CompletedProcess[str], str]:
    with tempfile.TemporaryDirectory(prefix="ah-mock-resolver-") as raw_tmp:
        tmp = Path(raw_tmp)
        fake_bin = tmp / "bin"
        call_log = tmp / "nix.calls"
        write_executable(fake_bin / "nix", FAKE_MOCK_NIX)
        write_executable(fake_bin / "jq", "#!/usr/bin/env bash\nexit 0\n")
        values = {
            "PATH": f"{fake_bin}:{os.environ['PATH']}",
            "NIX_CALL_LOG": str(call_log),
            "CARGO_TARGET_DIR": str(tmp / "empty-target"),
        }
        if extra:
            values.update(extra)
        env = clean_env(values)
        result = run(
            ["bash", "-c", f'source "$1"; {command}', "resolver", str(runner)],
            env=env,
            cwd=repo,
        )
        calls = call_log.read_text(encoding="utf-8") if call_log.exists() else ""
        return result, calls


def assert_mock_fallback() -> int:
    result, calls = run_mock_source_command(MOCK_RUNNER, ROOT, "resolve_ah_bin")
    require(result.returncode == 0, f"mock resolver failed: {result.stderr}")
    require(
        result.stdout == "/nix/store/test-agent-harbor/bin/ah\n", "wrong mock ah path"
    )
    require(
        calls == f"build {ROOT}#agent-harbor --no-link --print-out-paths\n",
        f"mock resolver used unexpected nix argv: {calls!r}",
    )
    cases = 1

    result, calls = run_mock_source_command(
        MOCK_RUNNER,
        ROOT,
        "main",
        {"NIX_BUILD_EXIT": "47"},
    )
    require(result.returncode == 47, "mock main masked Nix build exit 47")
    require(
        calls == f"build {ROOT}#agent-harbor --no-link --print-out-paths\n",
        "mock main continued after the failed fallback build",
    )
    require(
        "could not resolve ah binary (exit 47)" in result.stderr
        and "ah binary:" not in result.stderr,
        "mock main performed work after the failed fallback build",
    )
    cases += 1

    result, calls = run_mock_source_command(
        MOCK_RUNNER,
        ROOT,
        "main",
        {"NIX_BUILD_EMPTY": "1"},
    )
    require(result.returncode == 1, "mock main accepted an empty Nix output path")
    require(
        calls == f"build {ROOT}#agent-harbor --no-link --print-out-paths\n"
        and "nix returned an empty .#agent-harbor output path" in result.stderr
        and "ah binary:" not in result.stderr,
        "mock main continued after an empty fallback output",
    )
    cases += 1
    return cases


def assert_mock_tools_build() -> int:
    require(shutil.which("nix-build") is not None, "nix-build is required")
    hostile_env = clean_env({"NIX_PATH": ""})
    result = run(
        ["nix-build", "--no-out-link", str(MOCK_TOOLS)],
        env=hostile_env,
    )
    require(
        result.returncode == 0,
        f"flake-locked mock-tools build failed without NIX_PATH: {result.stderr}",
    )
    output = Path(result.stdout.strip())
    require(
        output.is_dir()
        and (output / "bin/moto-python").is_file()
        and (output / "bin/wiremock-java").is_file()
        and (output / "share/wiremock-standalone.jar").is_file(),
        f"mock-tools build produced an incomplete output: {output}",
    )

    source = read(MOCK_TOOLS)
    pinned_import = "import nixpkgsSource { inherit system; }"
    require(pinned_import in source, "mock-tools mutation fixture missing")
    mutant = source.replace(
        pinned_import,
        "import <nixpkgs> { inherit system; }",
        1,
    )
    with tempfile.TemporaryDirectory(prefix="ah-mock-tools-mutant-") as raw_tmp:
        repo = Path(raw_tmp)
        mutant_path = repo / "tests/mock-cloud/mocks.nix"
        mutant_path.parent.mkdir(parents=True)
        mutant_path.write_text(mutant, encoding="utf-8")
        shutil.copy2(ROOT / "flake.lock", repo / "flake.lock")
        result = run(
            ["nix-build", "--no-out-link", str(mutant_path)],
            env=hostile_env,
            cwd=repo,
        )
        require(
            result.returncode != 0 and "Nix search path" in result.stderr,
            "executable mock-tools oracle accepted ambient <nixpkgs> lookup",
        )
    return 2


FAKE_EVAL_HELPER = r"""#!/usr/bin/env bash
set -euo pipefail
count=0
[[ ! -f "$GENERATOR_COUNT" ]] || count=$(cat "$GENERATOR_COUNT")
count=$((count + 1))
printf '%s' "$count" >"$GENERATOR_COUNT"
printf '%s\n' "$*" >>"$GENERATOR_EVAL_LOG"
if [[ "$count" -eq "${GENERATOR_FAIL_CALL:-0}" ]]; then
  printf 'STORE_PATH_PARTIAL="/nix/store/must-not-be-used"\n'
  exit "$((40 + count))"
fi
case "$*" in
  *x86_64-linux*agent-harbor)
    printf 'STORE_PATH_x86_64_linux="/nix/store/test-linux"\n'
    ;;
  *aarch64-darwin*ah)
    printf 'STORE_PATH_aarch64_darwin="/nix/store/test-darwin"\n'
    ;;
  *ah-agents)
    printf 'STORE_PATH_x86_64_linux="/nix/store/test-agents-linux"\n'
    printf 'STORE_PATH_aarch64_darwin="/nix/store/test-agents-darwin"\n'
    ;;
  *) echo "unexpected helper argv: $*" >&2; exit 91 ;;
esac
"""

FAKE_BUNDLER = r"""#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$GENERATOR_BUNDLE_LOG"
printf '%s\n' \
  "$STORE_PATH_x86_64_linux" \
  "$STORE_PATH_aarch64_darwin" \
  "$STORE_PATH_AGENTS_x86_64_linux" \
  "$STORE_PATH_AGENTS_aarch64_darwin" >>"$GENERATOR_BUNDLE_LOG"
mkdir -p "$1"
printf '# generated\n' >"$1/install.sh"
"""


@dataclass
class GeneratorResult:
    process: subprocess.CompletedProcess[str]
    eval_calls: list[str]
    bundle_lines: list[str]
    output_dir: str
    output_exists: bool
    artifact_exists: bool


def run_generator(source: str, fail_call: int = 0) -> GeneratorResult:
    with tempfile.TemporaryDirectory(prefix="ah-installer-generator-") as raw_tmp:
        repo = Path(raw_tmp)
        scripts = repo / "scripts"
        scripts.mkdir()
        generator = scripts / "generate-install-script.sh"
        write_executable(generator, source)
        write_executable(scripts / "nix-pkg-build.sh", FAKE_EVAL_HELPER)
        write_executable(scripts / "bundle-install-script.sh", FAKE_BUNDLER)
        count_file = repo / "count"
        eval_log = repo / "eval.calls"
        bundle_log = repo / "bundle.calls"
        output_dir = repo / "output"
        env = clean_env(
            {
                "GENERATOR_COUNT": str(count_file),
                "GENERATOR_EVAL_LOG": str(eval_log),
                "GENERATOR_BUNDLE_LOG": str(bundle_log),
                "GENERATOR_FAIL_CALL": str(fail_call),
            }
        )
        process = run(["bash", str(generator), str(output_dir)], env=env, cwd=repo)
        return GeneratorResult(
            process=process,
            eval_calls=(
                eval_log.read_text(encoding="utf-8").splitlines()
                if eval_log.exists()
                else []
            ),
            bundle_lines=(
                bundle_log.read_text(encoding="utf-8").splitlines()
                if bundle_log.exists()
                else []
            ),
            output_dir=str(output_dir),
            output_exists=output_dir.exists(),
            artifact_exists=(output_dir / "install.sh").exists(),
        )


EXPECTED_GENERATOR_CALLS = [
    f"eval -o env -p x86_64-linux {LINUX_PATTERN}",
    f"eval -o env -p aarch64-darwin {DARWIN_PATTERN}",
    f"eval -o env {AGENTS_PATTERN}",
]


def assert_generator_behavior() -> int:
    source = read(GENERATOR)
    result = run_generator(source)
    require(
        result.process.returncode == 0,
        f"generator success failed: {result.process.stderr}",
    )
    require(
        result.eval_calls == EXPECTED_GENERATOR_CALLS,
        "generator eval argv/order changed",
    )
    require(
        result.bundle_lines
        == [
            result.output_dir,
            "/nix/store/test-linux",
            "/nix/store/test-darwin",
            "/nix/store/test-agents-linux",
            "/nix/store/test-agents-darwin",
        ],
        f"bundler received incomplete paths: {result.bundle_lines!r}",
    )
    require(result.artifact_exists, "successful generator did not create installer")
    cases = 1

    for failed_call in (1, 2, 3):
        result = run_generator(source, failed_call)
        expected_status = 40 + failed_call
        require(
            result.process.returncode == expected_status,
            f"generator masked evaluation exit {expected_status}",
        )
        require(
            result.eval_calls == EXPECTED_GENERATOR_CALLS[:failed_call],
            f"generator continued after evaluation {failed_call} failed",
        )
        require(
            result.bundle_lines == [], "generator bundled partial evaluation results"
        )
        require(
            not result.output_exists,
            "generator created output after evaluation failure",
        )
        require(
            not result.artifact_exists, "generator left a partial installer artifact"
        )
        cases += 1
    return cases


def assert_executable_mutations_rejected() -> int:
    generator = read(GENERATOR)
    mutations: list[tuple[str, str]] = [
        (LINUX_PATTERN, ".#packages.{system}.agent-harbor-cli"),
        (
            """if linux_env=$("$eval_helper" eval -o env -p x86_64-linux '.#packages.{system}.agent-harbor'); then
  :
else
  eval_status=$?
  echo "Failed to evaluate the Linux install payload (exit $eval_status)" >&2
  exit "$eval_status"
fi""",
            """linux_env=$("$eval_helper" eval -o env -p x86_64-linux '.#packages.{system}.agent-harbor' || true)""",
        ),
        (
            """if darwin_env=$("$eval_helper" eval -o env -p aarch64-darwin '.#packages.{system}.ah'); then
  :
else
  eval_status=$?
  echo "Failed to evaluate the macOS install payload (exit $eval_status)" >&2
  exit "$eval_status"
fi""",
            """darwin_env=$("$eval_helper" eval -o env -p aarch64-darwin '.#packages.{system}.ah' || true)""",
        ),
        (
            """if agents_env=$("$eval_helper" eval -o env '.#packages.{system}.ah-agents'); then
  :
else
  eval_status=$?
  echo "Failed to evaluate the agent bundle payloads (exit $eval_status)" >&2
  exit "$eval_status"
fi""",
            """agents_env=$("$eval_helper" eval -o env '.#packages.{system}.ah-agents' || true)""",
        ),
    ]
    rejected = 0
    for index, (needle, replacement) in enumerate(mutations):
        require(needle in generator, f"generator mutation fixture missing: {needle}")
        mutant = generator.replace(needle, replacement, 1)
        if index == 0:
            observed = run_generator(mutant)
            if observed.eval_calls != EXPECTED_GENERATOR_CALLS:
                rejected += 1
                continue
        else:
            observed = run_generator(mutant, index)
            if (
                observed.process.returncode != 40 + index
                or observed.bundle_lines
                or observed.output_exists
            ):
                rejected += 1
                continue
        raise ContractError(
            f"executable generator oracle accepted hostile mutation {index}"
        )

    eval_guard = """    local store_path eval_status
    if store_path=$(nix eval --raw "${flake_output}.outPath"); then
      :
    else
      eval_status=$?
      error "Failed to evaluate $flake_output (nix exit $eval_status)"
      return "$eval_status"
    fi
    if [[ -z "$store_path" ]]; then
      error "Failed to evaluate $flake_output: nix returned an empty outPath"
      return 1
    fi"""
    masked_eval = """    local store_path
    store_path=$(nix eval --raw "${flake_output}.outPath" 2>/dev/null || echo "")"""
    helper = read(HELPER)
    require(eval_guard in helper, "helper failure-mask mutation fixture missing")
    with tempfile.TemporaryDirectory(prefix="ah-helper-mutant-") as raw_tmp:
        tmp = Path(raw_tmp)
        fake_bin = tmp / "bin"
        fake_bin.mkdir()
        write_executable(fake_bin / "nix", FAKE_NIX)
        mutant_helper = tmp / "nix-pkg-build.sh"
        write_executable(mutant_helper, helper.replace(eval_guard, masked_eval, 1))
        result = run_helper_eval(
            mutant_helper,
            fake_bin,
            tmp / "nix.calls",
            {"NIX_FAIL_MATCH": "x86_64-linux", "NIX_FAIL_STATUS": "42"},
        )
        if result.returncode != 42 or result.stdout:
            rejected += 1
        else:
            raise ContractError(
                "executable helper oracle accepted masked nix eval failure"
            )

    mock_runner = read(MOCK_RUNNER)
    masked_outer_status = mock_runner.replace(
        '    return "$resolve_status"',
        '    fail "could not resolve ah binary (exit $resolve_status)"',
        1,
    )
    require(masked_outer_status != mock_runner, "mock status mutation fixture missing")
    with tempfile.TemporaryDirectory(prefix="ah-mock-mutant-") as raw_tmp:
        tmp = Path(raw_tmp)
        runner = tmp / "tests/mock-cloud/run.sh"
        write_executable(runner, masked_outer_status)
        result, _ = run_mock_source_command(
            runner,
            tmp,
            "main",
            {"NIX_BUILD_EXIT": "47"},
        )
        require(
            result.returncode != 47,
            "executable mock oracle accepted masked outer build status",
        )
        rejected += 1
    return rejected


FAKE_OVERRIDE_NIX = r"""#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$NIX_CALL_LOG"
case " $* " in
  *" github:agent-harbor/platform "*|*" github.com/agent-harbor/platform "*)
    echo "private platform URL reached fake nix" >&2
    exit 93
    ;;
esac
expected="path:${EXPECTED_PLATFORM_DIR}"
case " $* " in
  *" --override-input platform $expected "*) ;;
  *) echo "missing exact local platform override: $*" >&2; exit 94 ;;
esac
case "${1:-}" in
  build) printf '/nix/store/test-overridden-build\n' ;;
  eval) printf '/nix/store/test-overridden-eval' ;;
  *) echo "unexpected command: $*" >&2; exit 95 ;;
esac
"""


def assert_local_platform_override() -> int:
    cases = 0
    with tempfile.TemporaryDirectory(prefix="ah-local-platform-") as raw_tmp:
        tmp = Path(raw_tmp)
        platform = tmp / "platform"
        (platform / "crates").mkdir(parents=True)
        fake_bin = tmp / "bin"
        fake_bin.mkdir()
        write_executable(fake_bin / "nix", FAKE_OVERRIDE_NIX)
        call_log = tmp / "nix.calls"
        env = clean_env(
            {
                "PATH": f"{fake_bin}:{os.environ['PATH']}",
                "NIX_CALL_LOG": str(call_log),
                "EXPECTED_PLATFORM_DIR": str(platform),
                "AH_PLATFORM_DIR": str(platform),
            }
        )

        result = run(
            ["bash", str(HELPER), "build", "--no-push", ".#agent-harbor"],
            env=env,
        )
        require(result.returncode == 0, f"local-platform build failed: {result.stderr}")
        expected_build = (
            "build -L .#agent-harbor --no-link --print-out-paths "
            f"--override-input platform path:{platform}"
        )
        require(
            call_log.read_text(encoding="utf-8").splitlines() == [expected_build],
            "publisher build did not use the exact checked-out platform override",
        )
        cases += 1

        call_log.write_text("", encoding="utf-8")
        result = run(
            [
                "bash",
                str(HELPER),
                "eval",
                "-o",
                "env",
                "-p",
                "x86_64-linux",
                LINUX_PATTERN,
            ],
            env=env,
        )
        require(result.returncode == 0, f"local-platform eval failed: {result.stderr}")
        expected_eval = (
            "eval --raw .#packages.x86_64-linux.agent-harbor.outPath "
            f"--override-input platform path:{platform}"
        )
        require(
            call_log.read_text(encoding="utf-8").splitlines() == [expected_eval],
            "installer eval did not use the exact checked-out platform override",
        )
        require(
            "github" not in call_log.read_text(encoding="utf-8"), "private URL leaked"
        )
        cases += 1

        missing_log = tmp / "missing.calls"
        missing_env = clean_env(
            {
                "PATH": f"{fake_bin}:{os.environ['PATH']}",
                "NIX_CALL_LOG": str(missing_log),
                "EXPECTED_PLATFORM_DIR": str(tmp / "missing"),
                "AH_PLATFORM_DIR": str(tmp / "missing"),
            }
        )
        result = run(
            ["bash", str(HELPER), "build", "--no-push", ".#agent-harbor"],
            env=missing_env,
        )
        require(
            result.returncode == 66, "missing platform checkout did not fail closed"
        )
        require(
            not missing_log.exists(),
            "helper invoked Nix after platform checkout failure",
        )
        cases += 1

        mutant_scripts = tmp / "mutant" / "scripts"
        mutant_scripts.mkdir(parents=True)
        helper_source = read(HELPER)
        shim_source = read(OVERRIDE_SHIM)
        mutant_helper = mutant_scripts / "nix-pkg-build.sh"

        write_executable(
            mutant_helper,
            helper_source.replace(
                'source "${script_dir}/nix-override-shim.sh"',
                ": # hostile removal of local override",
                1,
            ),
        )
        (mutant_scripts / "nix-override-shim.sh").write_text(
            shim_source, encoding="utf-8"
        )
        call_log.write_text("", encoding="utf-8")
        result = run(
            ["bash", str(mutant_helper), "build", "--no-push", ".#agent-harbor"],
            env=env,
        )
        require(
            result.returncode == 94, "oracle accepted helper without local override"
        )
        cases += 1

        write_executable(mutant_helper, helper_source)
        (mutant_scripts / "nix-override-shim.sh").write_text(
            shim_source.replace('*" eval "*', '*" flake "*', 1),
            encoding="utf-8",
        )
        call_log.write_text("", encoding="utf-8")
        result = run(
            [
                "bash",
                str(mutant_helper),
                "eval",
                "-o",
                "env",
                "-p",
                "x86_64-linux",
                LINUX_PATTERN,
            ],
            env=env,
        )
        require(result.returncode == 94, "oracle accepted shim without eval override")
        cases += 1
    return cases


def assert_real_nix_exports() -> int:
    if shutil.which("nix") is None:
        raise ContractError("nix is required for the flake-output contract")
    result = run(
        [
            "nix",
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--json",
            ".#packages.x86_64-linux",
            "--apply",
            "builtins.attrNames",
        ],
        env=clean_env(),
    )
    require(
        result.returncode == 0, f"real Nix export evaluation failed: {result.stderr}"
    )
    exports = json.loads(result.stdout)
    require(
        {"agent-harbor", "ah", "ah-agents"}.issubset(exports),
        f"real Nix eval omitted a supported executable output: {exports}",
    )
    require(
        STALE_OUTPUT not in exports,
        "real Nix eval still exports the removed agent-harbor-cli output",
    )
    return 1


def main() -> None:
    validate_sources()
    source_mutants = assert_source_mutations_rejected()
    helper_cases = assert_helper_behavior()
    mock_cases = assert_mock_fallback()
    mock_tools_cases = assert_mock_tools_build()
    generator_cases = assert_generator_behavior()
    executable_mutants = assert_executable_mutations_rejected()
    override_cases = assert_local_platform_override()
    real_nix_cases = assert_real_nix_exports()
    print(
        "validated current flake outputs: "
        f"{source_mutants} source mutants, {helper_cases} helper cases, "
        f"{mock_cases} mock fallback, {mock_tools_cases} mock-tools builds, "
        f"{generator_cases} generator cases, "
        f"{executable_mutants} executable mutants, {override_cases} local overrides, "
        f"{real_nix_cases} real Nix export eval"
    )


if __name__ == "__main__":
    try:
        main()
    except ContractError as error:
        raise SystemExit(f"contract failure: {error}") from error
