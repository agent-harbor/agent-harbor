#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Keep the test snapshots daemon selected by tests, and only by tests.

`AH_DEV_MODE=1` makes a `dev` build of `ah` use this checkout's per-worktree
`ah-fs-snapshots-daemon` socket and its worktree-isolated state paths. That
daemon is a TEST daemon: `scripts/start-ah-fs-snapshots-daemon.sh` starts it
with only the ZFS test pool's dataset allowed. The rule
(specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode"):

* the dev environment does not select it, so every `ah` started there that is
  not a test (an agent session, `ah branch create`, `ah branch exec`) reaches
  the production daemon; and
* every way of running a test selects it itself.

This script fails when either half breaks:

1. **No global selection.** The dev environments (`nix/devshell.nix`, the
   `just` shell `scripts/nix-env.sh`, the Windows dev env `repro.nim`,
   `.envrc`, and the VM agents' cached dev-shell wrapper) assign no
   `AH_DEV_MODE`.
2. **The test admission points select it.** Tests run in three ways, and
   each is admitted at one place:

   * `scripts/run-test-suite.sh`, the wrapper every test recipe and CI test
     step goes through (`scripts/check_test_recipes_use_runner.py` keeps the
     Justfile's cargo test calls behind it), exports it;
   * every `cargo nextest run`, including one typed by hand with
     `AH_TEST_RESOURCE_GUARD=1`, runs the `resource-guard` setup script, which
     writes it to `$NEXTEST_ENV` for every test process: checked by running
     the script, and by reading that both nextest configurations bind it to
     `all()`;
   * a hand-typed `cargo test` in the dev shell goes through `dev-bin/cargo`
     (`dev-bin/cargo.cmd` on Windows), which admits it only with
     `AH_TEST_RESOURCE_GUARD=1` and then exports it: checked by running the
     shim against a stand-in cargo, and by reading the Windows shim.

3. **The test-daemon and harness scripts select it.** The scripts that start,
   stop or check the test daemon, the display-server test wrappers, and every
   shell or Python test harness that reaches the snapshots daemon or an
   AgentHarborFS mount (found by :data:`DAEMON_REFERENCE`) export it at top
   level, so running one by hand selects the test daemon too.

Run `python3 scripts/check_test_daemon_selection.py [--root DIR]`; it prints
each violation and exits 1 when there is one.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

#: How many shim probes to run at once. Each probe is one `bash dev-bin/cargo`
#: spawn that blocks on I/O, so threads (not processes) are enough: the GIL is
#: released for the whole of `subprocess.run`. The cap keeps a shared
#: development host usable -- this runs inside a pre-commit hook, where several
#: agents may be committing at once -- and is deliberately not `cpu_count()`.
#:
#: This matters more than it looks. A process spawn in an Agent Harbor session
#: carries the command-trace shim, which costs ~0.3-0.5 s per `exec` and
#: dominates everything these probes do: the shim scripts themselves run in
#: ~1.3 s of shell, while one `bash dev-bin/cargo` invocation measures 8-22 s
#: wall-clock. The battery below is ~21 spawns and the hook's test suite runs
#: it once per case, so serialising it made the `verify-test-daemon-selection`
#: hook take over 50 minutes (issue #699).
_PROBE_WORKERS = 8

VAR = "AH_DEV_MODE"

#: Dev environments that must not select the test daemon for every command.
GLOBAL_ENVIRONMENTS = (
    "nix/devshell.nix",
    "scripts/nix-env.sh",
    "repro.nim",
    ".envrc",
    "scripts/dev-vm/stages/agent-harbor-project-common.sh",
    "flake.nix",
    "nix/packages.nix",
)

#: An assignment of AH_DEV_MODE in shell, Nix shellHook, Nim `setEnv` or
#: PowerShell form. `env -u AH_DEV_MODE` and reads (`${AH_DEV_MODE:-}`) are not
#: assignments.
GLOBAL_ASSIGNMENT = re.compile(
    r"""^\s*(?:export\s+)?AH_DEV_MODE\s*=|(?:setEnv|putEnv)\s*\(?\s*["']AH_DEV_MODE["']"""
    r"""|\$env:AH_DEV_MODE\s*=|^\s*set\s+"?AH_DEV_MODE=""",
    re.MULTILINE,
)

#: A top-level (column 0) selection in a shell script or a Python script.
SHELL_SELECTION = re.compile(r"^export AH_DEV_MODE=1\s*(?:#.*)?$", re.MULTILINE)
PYTHON_SELECTION = re.compile(r"""^os\.environ\[["']AH_DEV_MODE["']\]\s*=\s*["']1["']""", re.MULTILINE)

#: Scripts that select the test daemon whatever their contents say.
FIXED_SELECTORS = (
    "scripts/run-test-suite.sh",
    "scripts/test-filesystems-config.sh",
    "scripts/start-ah-fs-snapshots-daemon.sh",
    "scripts/stop-ah-fs-snapshots-daemon.sh",
    "scripts/check-ah-fs-snapshots-daemon.sh",
    "scripts/xvfb-run-test.sh",
    "scripts/wayland-run-test.sh",
    # Sudoers drop-ins for the per-worktree test daemon, keyed by its socket.
    "scripts/manage-agent-iteration-sudoers.sh",
    "scripts/manage-bpf-debug-sudoers.sh",
    # The AgentHarborFS benchmark drives the test daemon and test filesystems.
    "scripts/bench-mount-fuse.sh",
    "bench/ah_bench.py",
)

#: Where the shell and Python test harnesses live.
HARNESS_GLOBS = (
    "scripts/test-*.sh",
    "scripts/test-*.py",
    "scripts/manual-test-*.py",
    "scripts/tests/*.sh",
    "tests/fskit/*.sh",
)

#: What makes a harness one that reaches the snapshots daemon or a mount.
DAEMON_REFERENCE = re.compile(
    r"daemonctl|ah-fs-snapshots-daemon|print-socket-path|agentharborfs"
    r"|\bfuse (?:mount|unmount|status)\b|AH_FS_SNAPSHOTS_DAEMON_SOCKET|test-filesystems-config"
)

#: Harnesses that match :data:`DAEMON_REFERENCE` but start no daemon client,
#: with the reason.
EXEMPT_HARNESSES = {
    "scripts/test-package-macos-cli-tarball.sh": "packages a fake ah-fs-snapshots-daemon file; runs no ah",
    "scripts/test-install-native-macos.sh": "installs a fake ah-fs-snapshots-daemon file; runs no ah",
    "scripts/test-verify-macos-cli-tarball-deps.sh": "inspects a fake ah-fs-snapshots-daemon file; runs no ah",
}

NEXTEST_GUARD = "resource-guard"
NEXTEST_GUARD_SCRIPT = "check-test-resource-guard.sh"
#: Each nextest configuration and the profiles whose runs must take the guard.
#: The parent's `default` profile scripts merge into every profile.
NEXTEST_CONFIGS = {
    ".config/nextest.toml": ("default",),
    ".config/nextest-platform.toml": ("platform", "platform-single"),
}


def _installed_ah_vars(root: Path) -> list[str]:
    """An installed Agent Harbor's variables, which `scripts/run-test-suite.sh` unsets.

    Read from `scripts/lib/ambient-ah-vars.sh` through bash, so the list has
    one source. The guard and the cargo shim refuse a run that kept any of
    them, so the probes below must not inherit them from the shell that runs
    this checker (a developer's has the installed `ah`'s `AH_BIN`).
    """

    lib = root / "scripts" / "lib" / "ambient-ah-vars.sh"
    result = subprocess.run(
        ["bash", "-c", 'source "$1" && printf "%s\\n" "${AH_INSTALLED_AH_VARS[@]}"', "_", str(lib)],
        capture_output=True,
        text=True,
        check=True,
    )
    return result.stdout.split()


def _env_without_selection(root: Path) -> dict[str, str]:
    """This process's environment as `scripts/run-test-suite.sh` leaves it:
    without the selection, and without an installed Agent Harbor's variables."""

    env = dict(os.environ)
    env.pop(VAR, None)
    for name in _installed_ah_vars(root):
        env.pop(name, None)
    return env


def check_no_global_selection(root: Path) -> list[str]:
    errors = []
    for relative in GLOBAL_ENVIRONMENTS:
        path = root / relative
        if not path.is_file():
            continue
        for match in GLOBAL_ASSIGNMENT.finditer(path.read_text(encoding="utf-8")):
            line = path.read_text(encoding="utf-8").count("\n", 0, match.start()) + 1
            errors.append(
                f"{relative}:{line}: sets {VAR} for every command of a dev environment; "
                "only test entry points may select the test snapshots daemon"
            )
    return errors


def _selects(path: Path) -> bool:
    text = path.read_text(encoding="utf-8")
    pattern = PYTHON_SELECTION if path.suffix == ".py" else SHELL_SELECTION
    return bool(pattern.search(text))


def harness_scripts(root: Path) -> list[str]:
    """Every harness of :data:`HARNESS_GLOBS` that reaches the daemon or a mount."""

    found = set()
    for pattern in HARNESS_GLOBS:
        for path in root.glob(pattern):
            relative = path.relative_to(root).as_posix()
            if relative in EXEMPT_HARNESSES or not path.is_file():
                continue
            if DAEMON_REFERENCE.search(path.read_text(encoding="utf-8", errors="replace")):
                found.add(relative)
    return sorted(found)


def check_scripts_select(root: Path) -> list[str]:
    errors = []
    for relative in sorted(set(FIXED_SELECTORS) | set(harness_scripts(root))):
        path = root / relative
        if not path.is_file():
            errors.append(f"{relative}: missing (it must select the test snapshots daemon)")
        elif not _selects(path):
            form = (
                'os.environ["AH_DEV_MODE"] = "1"' if path.suffix == ".py" else "export AH_DEV_MODE=1"
            )
            errors.append(f"{relative}: does not select the test snapshots daemon (add a top-level `{form}`)")
    return errors


def check_nextest(root: Path) -> list[str]:
    errors = []
    for relative, profiles in NEXTEST_CONFIGS.items():
        path = root / relative
        try:
            config = tomllib.loads(path.read_text(encoding="utf-8"))
        except (OSError, tomllib.TOMLDecodeError) as error:
            errors.append(f"{relative}: cannot read: {error}")
            continue
        command = config.get("scripts", {}).get("setup", {}).get(NEXTEST_GUARD, {}).get("command", [])
        if not any(str(word).endswith(NEXTEST_GUARD_SCRIPT) for word in command):
            errors.append(f"{relative}: setup script `{NEXTEST_GUARD}` does not run {NEXTEST_GUARD_SCRIPT}")
        for profile in profiles:
            bindings = config.get("profile", {}).get(profile, {}).get("scripts", [])
            bound = any(
                binding.get("filter") == "all()"
                and NEXTEST_GUARD
                in (binding["setup"] if isinstance(binding.get("setup"), list) else [binding.get("setup")])
                for binding in bindings
            )
            if not bound:
                errors.append(
                    f"{relative}: profile `{profile}` does not bind `{NEXTEST_GUARD}` to all() tests, "
                    "so its test processes do not select the test snapshots daemon"
                )

    guard = root / "scripts" / NEXTEST_GUARD_SCRIPT
    with tempfile.TemporaryDirectory() as scratch:
        nextest_env = Path(scratch) / "nextest-env"
        nextest_env.write_text("", encoding="utf-8")
        env = _env_without_selection(root) | {"AH_TEST_RESOURCE_GUARD": "1", "NEXTEST_ENV": str(nextest_env)}
        result = subprocess.run(["bash", str(guard)], env=env, capture_output=True, text=True, check=False)
        written = nextest_env.read_text(encoding="utf-8").splitlines()
    if result.returncode != 0 or f"{VAR}=1" not in written:
        errors.append(
            f"scripts/{NEXTEST_GUARD_SCRIPT}: an admitted nextest run does not get {VAR}=1 in "
            f"$NEXTEST_ENV (exit {result.returncode}, wrote {written!r})"
        )
    return errors


#: Hand-typed spellings of `cargo test`: the subcommand after a `+toolchain`
#: selector and after cargo's global options, each of which the shim must
#: recognise (https://doc.rust-lang.org/cargo/commands/cargo.html#options).
CARGO_TEST_SPELLINGS = (
    ("test", "-p", "x"),
    ("t",),
    ("+nightly", "test"),
    ("-q", "test"),
    ("-vv", "--frozen", "test"),
    ("--color", "always", "test"),
    ("--color=always", "test"),
    ("--config", "build.jobs=4", "-Z", "unstable-options", "test"),
    ("-C", "crates", "test"),
)
#: Commands that are not tests, including ones whose option values spell a
#: test word, so a scan that stops at the first bare word is caught too.
CARGO_NON_TEST_SPELLINGS = (("build",), ("+nightly", "build"), ("--color", "test", "build"))


def _run_cargo_shim(root: Path, *arguments: str, guard: bool = True) -> str:
    """Run `dev-bin/cargo` against a stand-in cargo that reports AH_DEV_MODE."""

    with tempfile.TemporaryDirectory() as scratch:
        fake = Path(scratch) / "cargo"
        fake.write_text('#!/usr/bin/env bash\nprintf "%s\\n" "${AH_DEV_MODE-<unset>}"\n', encoding="utf-8")
        fake.chmod(0o755)
        env = _env_without_selection(root) | {
            "PATH": f"{scratch}{os.pathsep}{os.environ.get('PATH', '')}",
            "CARGO_HOME": scratch,
        }
        env.pop("AH_TEST_RESOURCE_GUARD", None)
        if guard:
            env["AH_TEST_RESOURCE_GUARD"] = "1"
        result = subprocess.run(
            ["bash", str(root / "dev-bin" / "cargo"), *arguments],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
    return result.stdout.strip() if result.returncode == 0 else f"<exit {result.returncode}: {result.stderr.strip()}>"


def check_cargo_shims(root: Path) -> list[str]:
    errors = []
    if sys.platform != "win32":
        # Every probe below is independent -- a separate `dev-bin/cargo` run in
        # its own scratch directory -- so they are started together and judged
        # afterwards. The verdicts are read back in the order the spellings are
        # declared, so the probes being concurrent changes neither which
        # violations are reported nor the order they are reported in.
        probes: dict[tuple[tuple[str, ...], bool], str] = {}
        jobs = [(spelling, guard) for spelling in CARGO_TEST_SPELLINGS for guard in (True, False)]
        jobs += [(spelling, True) for spelling in CARGO_NON_TEST_SPELLINGS]
        with ThreadPoolExecutor(max_workers=min(_PROBE_WORKERS, len(jobs))) as pool:
            futures = {
                (spelling, guard): pool.submit(_run_cargo_shim, root, *spelling, guard=guard)
                for spelling, guard in jobs
            }
            for key, future in futures.items():
                probes[key] = future.result()

        for spelling in CARGO_TEST_SPELLINGS:
            command = " ".join(("cargo", *spelling))
            seen = probes[(spelling, True)]
            if seen != "1":
                errors.append(f"dev-bin/cargo: an admitted `{command}` runs with {VAR}={seen!r}, not '1'")
            seen = probes[(spelling, False)]
            if not seen.startswith("<exit 1"):
                errors.append(
                    f"dev-bin/cargo: `{command}` without AH_TEST_RESOURCE_GUARD=1 was not refused "
                    f"(the stand-in cargo saw {VAR}={seen!r})"
                )
        for spelling in CARGO_NON_TEST_SPELLINGS:
            command = " ".join(("cargo", *spelling))
            seen = probes[(spelling, True)]
            if seen != "<unset>":
                errors.append(f"dev-bin/cargo: `{command}` runs with {VAR}={seen!r}; only tests may select it")
    windows = root / "dev-bin" / "cargo.cmd"
    text = windows.read_text(encoding="utf-8") if windows.is_file() else ""
    block = re.search(r"^:block\s*$(.*?)^:forward\s*$", text, re.MULTILINE | re.DOTALL)
    if not block or not re.search(r'set\s+"?AH_DEV_MODE=1"?', block.group(1), re.IGNORECASE):
        errors.append(f"dev-bin/cargo.cmd: an admitted `cargo test` does not set {VAR}=1")
    # cmd.exe cannot run here, so the Windows shim's subcommand scan is read:
    # the intercept must test the scanned subcommand, not `%~1`, and the scan
    # must step over a `+toolchain` selector, options and option values.
    intercept = re.findall(r'^if /I "([^"]*)"=="t(?:est)?"\s+goto :block', text, re.MULTILINE | re.IGNORECASE)
    scan = re.search(r"^:ah_subcommand\s*$(.*?)^:block\s*$", text, re.MULTILINE | re.DOTALL)
    scan_body = scan.group(1) if scan else ""
    if (
        sorted(intercept) != ["%AH_CARGO_SUBCOMMAND%"] * 2
        or "call :ah_subcommand %*" not in text
        or '"+"' not in scan_body
        or '"-"' not in scan_body
        or not all(f'"{flag}"' in scan_body for flag in ("--color", "--config", "-C", "-Z"))
    ):
        errors.append(
            "dev-bin/cargo.cmd: `cargo test` is intercepted only as the first word, so "
            "`cargo +toolchain test` or `cargo -q test` would run without the test snapshots daemon"
        )
    return errors


def find_violations(root: Path) -> list[str]:
    # The four checks read disjoint evidence and never write to the checkout,
    # so they are started together. Two of them spend their whole time waiting
    # on spawned processes -- `check_nextest` on one `bash` and
    # `check_cargo_shims` on the battery it fans out -- and a spawn costs ~17 s
    # inside an Agent Harbor session, so overlapping them takes a case from the
    # sum of the two to the larger of them (issue #699).
    #
    # The results are concatenated in the order the checks are declared, so
    # this reports exactly what the sequential version reported, in the same
    # order. An exception raised by any check still propagates, from
    # `.result()`.
    checks = (check_no_global_selection, check_scripts_select, check_nextest, check_cargo_shims)
    with ThreadPoolExecutor(max_workers=len(checks)) as pool:
        running = [pool.submit(check, root) for check in checks]
        return [violation for future in running for violation in future.result()]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    args = parser.parse_args(argv)
    violations = find_violations(args.root.resolve())
    for violation in violations:
        print(f"ERROR: {violation}", file=sys.stderr)
    if violations:
        print(
            "\nThe test snapshots daemon must be selected by every test entry point and by nothing "
            "else (specs/FS-Snapshots/FS-Snapshots-Overview.md § \"Development Mode\").",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
