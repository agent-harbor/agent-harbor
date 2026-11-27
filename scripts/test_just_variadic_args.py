#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Every test recipe forwards its variadic `*args` with the caller's quoting intact.

`just` joins a recipe's `*args` with spaces and splices `{{args}}` into the
recipe line as raw text, so the shell re-parsed what the caller had quoted:
`just test-rust-package-focused ah-cli -E 'test(a) | test(b)'` piped nextest
into a command named `test(b)`. The recipes now take `[positional-arguments]`
and pass `"$@"`, or re-quote it onto a `bash -c` string with the Justfile's
`quote-args` helper (see the comment on it). This test runs each recipe for
real and checks what reaches the command at the end of it.

Stand-ins, and why each is justified:

* The Justfile is copied into a scratch directory, so `justfile_directory()`
  (`root-dir`) and the recipes' relative `./scripts/...` paths resolve to
  stand-ins there. The recipe bodies themselves are the real ones, byte for
  byte, and run under the real `set shell` (`scripts/nix-env.sh` is copied
  unchanged, with the two files it needs): the forwarding of positional
  arguments through that wrapper is part of what is under test.
* `cargo`, `just` and `yarn` on PATH, and the wrapper scripts the recipes call
  (`run-test-suite.sh`, `with-ephemeral-postgres.sh`, `xvfb-run-test.sh`, ...),
  are recorders that append their argv to a log. Running the real tools would
  build and run the whole test corpus, start PostgreSQL, X servers and
  browsers; none of that touches argument forwarding, which ends at the argv
  of the first real tool. Pass-through wrappers exec the command they wrap,
  so a `bash -c` string is parsed by a real bash exactly as in production.
* The `run-test-suite.sh` stand-in also replays that script's pre-build step
  (it extracts the `bash -c` string up to the first `;` and `eval`s it with
  `--no-run`), because that step is why those recipes keep the command a
  self-contained string: the arguments must survive it too.

`just --no-deps` skips recipe dependencies (`build-rust-test-binaries`, ...),
which compile the product and do not see `*args`.
"""

from __future__ import annotations

import concurrent.futures
import itertools
import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parent.parent

# One argument per hazard the old splice tripped on: a multi-term nextest
# filter (spaces, `|`, parentheses), and quotes, `$`, backticks and a glob that
# a re-parse would expand. No `;`: run-test-suite.sh's pre-build extraction cuts
# its command at the first `;` whatever the quoting (a pre-existing limitation of
# that best-effort step, which is `|| true`).
USER_ARGS = ["-E", "test(a) | test(b)", "--no-capture", "it's \"$HOME\" `id` *"]

RECORDER = r'''#!/usr/bin/env python3
"""Recording stand-in; see scripts/test_just_variadic_args.py."""
import json, os, shutil, subprocess, sys
name = os.path.basename(sys.argv[0])
args = sys.argv[1:]
with open(os.environ["AH_TEST_ARGV_LOG"], "a", encoding="utf-8") as log:
    log.write(json.dumps([name] + args) + "\n")
if name == "run-test-suite.sh":
    # Mirror of run-test-suite.sh's pre-build: `${_arg%%;*} --no-run`, eval'd.
    for i in range(len(args) - 2):
        if args[i] == "bash" and args[i + 1] == "-c":
            subprocess.run(["bash", "-c", args[i + 2].split(";")[0] + " --no-run"], check=False)
            break
if name in PASS_THROUGH:
    # Exec the wrapped command: the first argument that is one of the
    # commands these recipes wrap (anything before it is the wrapper's own
    # options, e.g. `--compositor sway`), or a path to one.
    for i, arg in enumerate(args):
        if arg in ("bash", "cargo", "env", "python3", "yarn") or arg.startswith(("/", "./")):
            os.execvp(arg, args[i:])
    sys.exit(0)
if name == "cargo":
    if args[:1] == ["metadata"]:
        # A package listing a test may set (focused_test_targets.py reads it).
        listing = os.environ.get("AH_TEST_CARGO_METADATA")
        print(listing if listing else json.dumps({"packages": []}))
    elif "--no-run" not in args:
        sys.exit(int(os.environ.get("AH_TEST_NEXTEST_EXIT", "0")))
if name == "parse-test-results.py" and "rerun-filter" in args:
    print("test(=previously_failed)")
'''.replace(
    "PASS_THROUGH",
    repr({
        "run-test-suite.sh", "with-ephemeral-postgres.sh", "rust-test-binary-env.sh",
        "in-delegated-cgroup.sh", "xvfb-run-test.sh", "wayland-run-test.sh",
    }),
)

STAND_INS = (
    "bin/cargo", "bin/just", "bin/yarn",
    "scripts/run-test-suite.sh", "scripts/with-ephemeral-postgres.sh",
    "scripts/rust-test-binary-env.sh", "scripts/in-delegated-cgroup.sh",
    "scripts/xvfb-run-test.sh", "scripts/wayland-run-test.sh",
    "scripts/collect-skipped-tests.sh", "scripts/parse-test-results.py",
    "scripts/run-active-proxy-m0-mutations.py", "scripts/provision-voice-local-models.py",
    "scripts/run-test-suite-in-vm.sh", "scripts/webui-test-storybook.sh",
    "tests/package-activation-gate/run-linux-package-activation-gate.sh",
    "tests/package-release-gate/run-package-activation-release-gate.sh",
    "webui/e2e-tests/start-servers.sh",
)
COPIED = (
    "Justfile", "scripts/nix-env.sh", "scripts/lib/suid-wrappers-path.sh", "scripts/rustc-workspace-wrapper.sh",
    "scripts/focused_test_targets.py",
)

# (recipe, its named parameters, the command whose argv must carry the
# arguments, whether EVERY call of that command must carry them or ANY).
# `cargo` calls exclude `cargo metadata`, the platform-membership probe.
BASH_C = [
    ("test-rust-rerun-failed", [], "cargo", "all"),
    ("test-rust", [], "cargo", "all"),
    ("test-rust-single", [], "cargo", "all"),
    ("test-rust-package", ["ah-cli"], "cargo", "all"),
    ("test-rust-package-focused", ["ah-cli"], "cargo", "all"),
    ("test-plugin-host", [], "cargo", "all"),
    ("test-plugin-host-namespaces", [], "cargo", "all"),
    ("test-ah-cli-integration-linux", [], "cargo", "all"),
    ("test-sandboxed-session-suites-linux", [], "cargo", "all"),
    ("test-sandbox-repository-boundary-zfs", [], "cargo", "all"),
    ("test-gosti-binding", [], "cargo", "all"),
    ("test-tpwi-m18-credential-isolation", [], "cargo", "all"),
    ("test-platform-impl", ["platform"], "cargo", "all"),
    ("test-rust-verbose", [], "cargo", "all"),
    ("test-rust-shard", ["1", "3"], "cargo", "all"),
    ("test-rust-unit-shard", ["1", "3"], "cargo", "all"),
    ("test-unified-voice-audio", [], "cargo", "all"),
]
DIRECT = [
    ("test-voice-local-models", [], "cargo", "all"),
    ("test-tui-harness", [], "cargo", "all"),
    ("test-tui-integration", [], "cargo", "all"),
    ("test-sandbox-isolation", [], "cargo", "all"),
    ("test-durable-ha-pg", [], "cargo", "all"),
    ("test-unified-e2e", [], "cargo", "all"),
    ("test-complete-rest-e2e", [], "cargo", "all"),
    ("mutants-sandbox-isolation", [], "cargo", "all"),
    ("test-fleet-connect-e2e", [], "just", "any"),
    ("test-platform", [], "just", "all"),
    ("test-platform-single", [], "just", "all"),
    ("test-platform-package", ["ah-auth"], "just", "all"),
    ("test-platform-pg", [], "just", "all"),
    ("test-platform-filter", ["not binary(/_pg$/)"], "just", "all"),
    ("test-all", [], "just", "any"),
    ("test-mux-all", [], "just", "any"),
    ("ide-bench-emacs-cold-start", [], "just", "all"),
    ("ide-bench-neovim-cold-start", [], "just", "all"),
    ("ide-bench-stress", [], "just", "all"),
    ("ide-bench-rust", [], "just", "all"),
    ("test-results", [], "parse-test-results.py", "all"),
    ("test-results-failed", [], "parse-test-results.py", "all"),
    ("test-results-passed", [], "parse-test-results.py", "all"),
    ("test-results-skipped", [], "parse-test-results.py", "all"),
    ("test-results-failures", [], "parse-test-results.py", "all"),
    ("test-results-output", ["some_test"], "parse-test-results.py", "all"),
    ("test-active-proxy-m2-mutations", [], "run-active-proxy-m0-mutations.py", "all"),
    ("test-in-vm-tart", [], "run-test-suite-in-vm.sh", "all"),
    ("test-linux-package-activation-gate", [], "run-linux-package-activation-gate.sh", "all"),
    ("test-package-activation-release-gate", [], "run-package-activation-release-gate.sh", "all"),
    ("test-mux-gui-all", [], "xvfb-run-test.sh", "all"),
    ("test-mux-wayland-all", [], "wayland-run-test.sh", "all"),
    ("test-mux-wayland-sway", [], "wayland-run-test.sh", "all"),
    ("test-mux-wayland-weston", [], "wayland-run-test.sh", "all"),
    ("test-mux-wayland-cage", [], "wayland-run-test.sh", "all"),
    ("webui-test", [], "start-servers.sh", "all"),
    ("webui-test-xvfb", [], "xvfb-run-test.sh", "all"),
    ("webui-test-wayland", [], "wayland-run-test.sh", "all"),
    ("webui-test-wayland-sway", [], "wayland-run-test.sh", "all"),
    ("webui-test-wayland-weston", [], "wayland-run-test.sh", "all"),
    ("webui-test-wayland-cage", [], "wayland-run-test.sh", "all"),
    ("webui-test-headless-record", [], "xvfb-run-test.sh", "all"),
    ("webui-test-ci", [], "xvfb-run-test.sh", "all"),
    ("webui-test-storybook", [], "webui-test-storybook.sh", "all"),
    ("electron-test-xvfb", [], "xvfb-run-test.sh", "all"),
]


def contains_run(argv: list[str], run: list[str]) -> bool:
    """Whether `run` occurs in `argv` as consecutive elements."""
    return any(argv[i:i + len(run)] == run for i in range(len(argv) - len(run) + 1))


@unittest.skipIf(os.name == "nt", "the Windows `windows-shell` (repro exec) is a different path; this covers the POSIX `set shell`")
class JustVariadicArgsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.just = os.environ.get("AH_TEST_JUST") or shutil.which("just")
        if cls.just is None:
            raise AssertionError("`just` must be on PATH (or AH_TEST_JUST set)")
        cls.scratch = tempfile.TemporaryDirectory(prefix="just-variadic-args-")
        cls.fixture = Path(cls.scratch.name)
        # `just` on PATH may be a wrapper (dev-bin/just) that looks the real
        # binary up on PATH again, where it would find the recording stand-in.
        # Ask the binary itself where it lives.
        probe = cls.fixture / "probe.just"
        probe.write_text("probe:\n    @echo '{{just_executable()}}'\n", encoding="utf-8")
        cls.just = subprocess.run(
            [cls.just, "--justfile", str(probe), "--working-directory", str(cls.fixture), "probe"],
            check=True, capture_output=True, text=True, timeout=60,
        ).stdout.strip().splitlines()[-1]
        probe.unlink()
        for relative in COPIED:
            target = cls.fixture / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / relative, target)
        for relative in STAND_INS:
            target = cls.fixture / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(RECORDER, encoding="utf-8")
            target.chmod(0o755)
        # The platform submodule's manifest: present, so the platform recipes
        # and test-rust-single's fall-through take their real paths.
        (cls.fixture / "platform").mkdir()
        (cls.fixture / "platform" / "Cargo.toml").touch()
        # Each run is independent (its own argv log), so run the common ones
        # concurrently up front; the tests then read them from the cache.
        cls._log_ids = itertools.count()
        cls._results = {}
        wanted = [(recipe, (*params, *USER_ARGS)) for recipe, params, _, _ in BASH_C + DIRECT]
        wanted += [(recipe, tuple(params)) for recipe, params, _, _ in BASH_C + DIRECT]
        with concurrent.futures.ThreadPoolExecutor(max_workers=min(16, os.cpu_count() or 4)) as pool:
            for key, result in zip(wanted, pool.map(lambda key: cls._invoke(key[0], list(key[1]), {}), wanted)):
                cls._results[key] = result

    @classmethod
    def tearDownClass(cls) -> None:
        cls.scratch.cleanup()

    @classmethod
    def _invoke(cls, recipe: str, arguments: list[str], extra_env: dict[str, str]):
        """Run `just <recipe> <arguments>` in the fixture; return the process and the recorded argvs."""
        log = cls.fixture / f"argv-{next(cls._log_ids)}.jsonl"
        env = dict(os.environ)
        for key in ("BASH_ENV", "ENV", "DATABASE_URL", "AH_NEXTEST_FILTER_EXPR", "AH_SKIP_PLATFORM_TESTS", "AH_CARGO_DEBUG_ENV"):
            env.pop(key, None)
        env.update(
            PATH=os.pathsep.join([str(cls.fixture / "bin"), env["PATH"]]),
            AH_TEST_ARGV_LOG=str(log),
            # nix-env.sh: already in the dev shell; do not re-enter it.
            IN_NIX_SHELL="impure",
            AH_NIX_ENV_REENTERED="1",
            AH_TEST_ALL_ACK="1",
            **extra_env,
        )
        result = subprocess.run(
            [cls.just, "--justfile", str(cls.fixture / "Justfile"), "--no-deps", recipe, *arguments],
            cwd=cls.fixture, env=env, capture_output=True, text=True, timeout=120, check=False,
        )
        calls = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()] if log.exists() else []
        return result, calls

    def run_recipe(self, recipe: str, arguments: list[str], **extra_env: str) -> list[list[str]]:
        key = (recipe, tuple(arguments))
        if extra_env or key not in self._results:
            result, calls = self._invoke(recipe, arguments, extra_env)
        else:
            result, calls = self._results[key]
        self.assertEqual(result.returncode, 0, f"{recipe}: just failed\nstdout:\n{result.stdout}\nstderr:\n{result.stderr}")
        return calls

    @staticmethod
    def calls_of(calls: list[list[str]], tool: str) -> list[list[str]]:
        return [call[1:] for call in calls if call[0] == tool and call[1:2] != ["metadata"]]

    def check_forwarding(self, cases) -> None:
        for recipe, params, tool, mode in cases:
            with self.subTest(recipe=recipe):
                calls = self.run_recipe(recipe, [*params, *USER_ARGS])
                selected = self.calls_of(calls, tool)
                self.assertTrue(selected, f"{recipe}: {tool} was never called: {calls}")
                carried = [contains_run(argv, USER_ARGS) for argv in selected]
                ok = all(carried) if mode == "all" else any(carried)
                self.assertTrue(ok, f"{recipe}: {tool} did not receive {USER_ARGS} as {len(USER_ARGS)} words: {selected}")

                # No arguments must add none, not an empty `''` word.
                bare = self.run_recipe(recipe, params)
                for argv in self.calls_of(bare, tool):
                    self.assertNotIn("", argv, f"{recipe}: a bare run passed an empty argument: {argv}")

    def test_bash_c_recipes_requote_arguments(self) -> None:
        self.check_forwarding(BASH_C)

    def test_focused_recipe_builds_only_the_binaries_its_filter_names(self) -> None:
        # The overnight runaway: a filter naming two binaries built all of
        # ah-cli's ~470 (issues/2026-11-27-the-focused-test-recipe-builds-every-
        # test-binary-of-the-package-whatever-the-filter-selects.org). The
        # recipe now passes them as --test options, to the run and to
        # run-test-suite.sh's --no-run pre-build alike; a filter it cannot
        # bound adds nothing.
        listing = json.dumps({"packages": [{"name": "ah-cli", "targets": [
            {"name": "ah_cli", "kind": ["lib"]},
            {"name": "daemon_live_upgrade_m2", "kind": ["test"]},
            {"name": "daemon_reconnect", "kind": ["test"]},
            {"name": "team_cli", "kind": ["test"]},
        ]}]})
        bounded = [
            "-E",
            "(binary_id(=ah-cli::daemon_live_upgrade_m2) & test(=a)) | "
            "(binary_id(=ah-cli::daemon_reconnect) & test(=b))",
        ]
        calls = self.calls_of(
            self.run_recipe("test-rust-package-focused", ["ah-cli", *bounded], AH_TEST_CARGO_METADATA=listing),
            "cargo",
        )
        self.assertTrue(calls, "cargo was never called")
        self.assertTrue(any(argv[-1:] == ["--no-run"] for argv in calls), f"no pre-build: {calls}")
        for argv in calls:
            tests = sorted(a for a in argv if a.startswith("--test"))
            self.assertEqual(
                tests, ["--test=daemon_live_upgrade_m2", "--test=daemon_reconnect"],
                f"the build is not bounded to the filter's binaries: {argv}",
            )
            self.assertTrue(contains_run(argv, bounded), f"the filter itself was lost: {argv}")
        unbounded = self.calls_of(
            self.run_recipe("test-rust-package-focused", ["ah-cli", *USER_ARGS], AH_TEST_CARGO_METADATA=listing),
            "cargo",
        )
        for argv in unbounded:
            self.assertFalse(
                [a for a in argv if a.startswith(("--test", "--lib", "--bin"))],
                f"an unbounded filter gained target options: {argv}",
            )

    def test_bash_c_prebuild_keeps_arguments(self) -> None:
        # run-test-suite.sh evals the `bash -c` string with `--no-run` outside
        # its memory cgroup; the arguments must survive that parse as well.
        for recipe, params, _, _ in BASH_C:
            if recipe == "test-platform-impl":
                # Its string starts `filter_args=(); ...`, so the pre-build's
                # cut at the first `;` leaves no nextest command to pre-build.
                continue
            with self.subTest(recipe=recipe):
                prebuilds = [argv for argv in self.calls_of(self.run_recipe(recipe, [*params, *USER_ARGS]), "cargo") if argv[-1:] == ["--no-run"]]
                self.assertTrue(prebuilds, f"{recipe}: no pre-build call recorded")
                for argv in prebuilds:
                    self.assertTrue(contains_run(argv, USER_ARGS), f"{recipe}: pre-build lost the arguments: {argv}")

    def test_direct_and_forwarding_recipes_pass_arguments(self) -> None:
        self.check_forwarding(DIRECT)

    def test_named_parameters_are_not_forwarded_twice(self) -> None:
        # `"${@:N}"` / `shift N` must drop exactly the named parameters.
        expected = {
            "test-rust-package-focused": ["nextest", "run", "-p", "ah-cli", "--profile", "single", *USER_ARGS],
            "test-rust-shard": ["--partition", "hash:1/3", *USER_ARGS],
            "test-platform-package": ["test-platform-impl", "platform-single", "-p", "ah-auth", *USER_ARGS],
            "test-platform-filter": ["test-platform-impl", "platform", *USER_ARGS],
            "test-results-output": [*USER_ARGS, "test-output", "some_test"],
        }
        tools = {"test-platform-package": "just", "test-platform-filter": "just", "test-results-output": "parse-test-results.py"}
        params = {recipe: p for recipe, p, _, _ in BASH_C + DIRECT}
        for recipe, tail in expected.items():
            with self.subTest(recipe=recipe):
                calls = self.calls_of(self.run_recipe(recipe, [*params[recipe], *USER_ARGS]), tools.get(recipe, "cargo"))
                real = [argv for argv in calls if "--no-run" not in argv]
                self.assertTrue(real and all(argv[-len(tail):] == tail for argv in real), f"{recipe}: expected argv ending {tail}: {real}")

    def test_platform_filter_still_travels_in_the_environment(self) -> None:
        log_env = self.fixture / "filter-env"
        just = self.fixture / "bin" / "just"
        original = just.read_text(encoding="utf-8")
        try:
            just.write_text(f"#!/usr/bin/env bash\nprintf '%s' \"$AH_NEXTEST_FILTER_EXPR\" > {json.dumps(str(log_env))}\n", encoding="utf-8")
            self.run_recipe("test-platform-filter", ["not binary(/_pg$/)", "--no-capture"])
        finally:
            just.write_text(original, encoding="utf-8")
        self.assertEqual(log_env.read_text(encoding="utf-8"), "not binary(/_pg$/)")

    def test_rust_single_falls_through_with_arguments(self) -> None:
        # nextest's exit 4 ("no tests to run") retries in the platform workspace.
        calls = self.run_recipe("test-rust-single", USER_ARGS, AH_TEST_NEXTEST_EXIT="4")
        forwarded = self.calls_of(calls, "just")
        self.assertEqual(forwarded, [["test-platform-single", *USER_ARGS]])

    def test_rust_platform_leg_runs_only_without_arguments(self) -> None:
        self.assertEqual(self.calls_of(self.run_recipe("test-rust", []), "just"), [["test-platform"]])
        self.assertEqual(self.calls_of(self.run_recipe("test-rust", USER_ARGS), "just"), [])

    def test_postgres_and_nextest_recipes_run_under_set_shell(self) -> None:
        # A `#!/usr/bin/env bash` recipe bypasses `set shell`
        # (`scripts/nix-env.sh`), so from a terminal outside the dev shell it ran
        # with the caller's PATH: no cargo-nextest, no PostgreSQL, and
        # with-ephemeral-postgres.sh refused with "'initdb' not found on PATH".
        # Every recipe that starts the database gate or nextest must therefore be
        # a line recipe. `--dump-format json` reports `shebang` per recipe.
        dump = subprocess.run(
            [self.just, "--justfile", str(ROOT / "Justfile"), "--dump", "--dump-format", "json"],
            check=True, capture_output=True, text=True, timeout=60,
        )
        offenders = sorted(
            name for name, recipe in json.loads(dump.stdout)["recipes"].items()
            if recipe["shebang"] and any(marker in json.dumps(recipe["body"]) for marker in ("with-ephemeral-postgres.sh", "cargo nextest"))
        )
        self.assertEqual(offenders, [], "shebang recipes that bypass the dev shell")


if __name__ == "__main__":
    unittest.main()
