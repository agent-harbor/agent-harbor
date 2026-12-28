#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""scripts/focused_test_targets.py derives a build bound only when the filter proves one.

The cases are filters as callers write them for `just
test-rust-package-focused` (the first is the one that wrote 54 GiB a run,
issues/2026-11-27-the-focused-test-recipe-builds-every-test-binary-of-the-package-whatever-the-filter-selects.org).
`Targets` is given directly, standing in for `cargo metadata`: what is under
test is the reasoning about the filter, and a real metadata call would only
make the cases depend on which test files the tree has today. The end-to-end
path, with metadata, is covered through the real recipe in
scripts/test_just_variadic_args.py.

`DevBinCargo` runs the repo's real `dev-bin/cargo` with a recording
stand-in as the "real" cargo it finds on PATH: running the real cargo would
build the package, which is what is being prevented; the stand-in records
the arguments the wrapper hands on, and answers `cargo metadata` with a
heavy package's targets.
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from focused_test_targets import (  # noqa: E402
    NARROWED, PASS, REFUSED, Targets, Unbounded, bundled_modules, guard, target_options, translate,
)

TARGETS = Targets(
    lib="ah_cli",
    tests=frozenset({"daemon_live_upgrade_m2", "daemon_reconnect", "team_cli"}),
    bins=frozenset({"ah"}),
)


def options(*arguments: str) -> list[str]:
    return target_options("ah-cli", list(arguments), TARGETS)


class BoundedFilters(unittest.TestCase):
    def test_the_overnight_filter_builds_its_two_binaries(self) -> None:
        self.assertEqual(
            options(
                "-E",
                "(binary_id(=ah-cli::daemon_live_upgrade_m2) & "
                "test(=a_leaving_daemon_removes_its_socket_but_never_the_run_directory)) | "
                "(binary_id(=ah-cli::daemon_reconnect) & test(=events_after_a_reconnect))",
            ),
            ["--test=daemon_live_upgrade_m2", "--test=daemon_reconnect"],
        )

    def test_each_exact_form_names_its_target(self) -> None:
        self.assertEqual(options("-E", "binary(=team_cli)"), ["--test=team_cli"])
        self.assertEqual(options("-E", "binary_id(=ah-cli)"), ["--lib"])
        self.assertEqual(options("-E", "binary_id(=ah-cli::bin/ah)"), ["--bin=ah"])
        self.assertEqual(options("--filterset=binary(=team_cli) & test(/x/)"), ["--test=team_cli"])
        # A name with no glob metacharacter matches exactly (nextest's
        # default glob), as most of the repo's filters write it.
        self.assertEqual(options("-E", "binary(team_cli)"), ["--test=team_cli"])

    def test_operators_that_keep_a_bound(self) -> None:
        self.assertEqual(
            options("-E", "binary(=team_cli) + binary(=daemon_reconnect)"),
            ["--test=daemon_reconnect", "--test=team_cli"],
        )
        self.assertEqual(options("-E", "binary(=team_cli) and not test(=slow)"), ["--test=team_cli"])
        self.assertEqual(options("-E", "binary(=team_cli) - test(=slow)"), ["--test=team_cli"])
        self.assertEqual(options("-E", "test(=x) & binary(=team_cli)"), ["--test=team_cli"])
        # Several -E values are united.
        self.assertEqual(
            options("-E", "binary(=team_cli)", "-E", "binary_id(=ah-cli)"),
            ["--lib", "--test=team_cli"],
        )

    def test_a_regex_may_hold_parentheses_and_bars(self) -> None:
        self.assertEqual(
            options("-E", "binary(=team_cli) & test(/^(a|b)\\)$/)"),
            ["--test=team_cli"],
        )

    def test_other_options_and_their_values_are_skipped(self) -> None:
        self.assertEqual(
            options("--no-capture", "-j", "1", "--run-ignored", "all", "-E", "binary(=team_cli)"),
            ["--test=team_cli"],
        )


class UnboundedFilters(unittest.TestCase):
    def assert_unbounded(self, *arguments: str) -> None:
        with self.assertRaises(Unbounded, msg=str(arguments)):
            options(*arguments)

    def test_a_term_without_an_exact_binary(self) -> None:
        self.assert_unbounded("-E", "test(a) | test(b)")
        self.assert_unbounded("-E", "binary(=team_cli) | test(=x)")
        self.assert_unbounded("-E", "binary(team*)")  # a glob
        self.assert_unbounded("-E", "binary(/team/)")  # a regex
        self.assert_unbounded("-E", "not binary(=team_cli)")
        self.assert_unbounded("-E", "package(=ah-cli)")
        self.assert_unbounded("-E", "kind(test)")

    def test_a_name_the_package_has_no_target_for(self) -> None:
        self.assert_unbounded("-E", "binary(=no_such_test)")
        self.assert_unbounded("-E", "binary_id(=ah-rest-server::team_cli)")

    def test_the_caller_already_chose_targets(self) -> None:
        self.assert_unbounded("--test", "team_cli", "-E", "binary(=team_cli)")
        self.assert_unbounded("--lib", "-E", "binary_id(=ah-cli)")

    def test_name_filters_outside_the_filterset(self) -> None:
        self.assert_unbounded("-E", "binary(=team_cli)", "some_test_name")
        self.assert_unbounded("-E", "binary(=team_cli)", "--", "--exact", "x")
        self.assert_unbounded("some_test_name")

    def test_no_filter_or_an_unreadable_one(self) -> None:
        self.assert_unbounded()
        self.assert_unbounded("--no-capture")
        self.assert_unbounded("-E", "binary(=team_cli")
        self.assert_unbounded("-E", "(binary(=team_cli)")
        self.assert_unbounded("-E", "none()")  # selects nothing: no bound to give



HEAVY = Targets(
    lib="ah_cli",
    tests=frozenset({"team_cli", "daemon_reconnect"} | {f"t{n}" for n in range(200)}),
    bins=frozenset({"ah"}),
)
LIGHT = Targets(lib="small", tests=frozenset({"only"}), bins=frozenset())


def decide(*cargo: str, **environ: str):
    packages = {"ah-cli": HEAVY, "ah-rest-server": HEAVY, "small": LIGHT}
    return guard(list(cargo), targets_of=lambda name: packages[name], environ=environ)


class Guard(unittest.TestCase):
    """What dev-bin/cargo does with a `cargo nextest` invocation."""

    def test_a_bounded_filter_narrows_the_build(self) -> None:
        decision, new, _ = decide("nextest", "run", "-p", "ah-cli", "-E", "binary(=team_cli)")
        self.assertEqual(decision, NARROWED)
        self.assertEqual(new, ["nextest", "run", "--test=team_cli", "-p", "ah-cli", "-E", "binary(=team_cli)"])
        decision, new, _ = decide("+1.94", "nextest", "list", "--package=ah-cli", "-E", "binary_id(=ah-cli)")
        self.assertEqual((decision, new[:4]), (NARROWED, ["+1.94", "nextest", "list", "--lib"]))

    def test_an_unbounded_filter_on_a_heavy_package_is_refused(self) -> None:
        # The fourth runaway: hub-perf-roster's script on home-pc.
        decision, _, reason = decide(
            "nextest", "run", "--locked", "--no-fail-fast", "-p", "ah-rest-server",
            "-E", "test(/read_cache/) | binary(/account_limits/)",
        )
        self.assertEqual(decision, REFUSED)
        self.assertIn("AH_ALLOW_FULL_PACKAGE_BUILD=1", reason)
        self.assertEqual(decide("nextest", "run", "-p", "ah-cli", "some_test")[0], REFUSED)
        self.assertEqual(
            decide("nextest", "run", "-p", "ah-cli", "-p", "small", "-E", "binary(=team_cli)")[0], REFUSED,
        )

    def test_what_runs_unchanged(self) -> None:
        for cargo in (
            ("nextest", "run", "-p", "ah-cli"),  # the whole package, on purpose
            ("nextest", "run", "-p", "ah-cli", "--test", "team_cli", "-E", "test(x)"),  # bounded by the caller
            ("nextest", "run", "-p", "small", "-E", "test(x)"),  # a light package
            ("nextest", "run", "--workspace", "-E", "test(x)"),  # the whole suite
            ("nextest", "run", "-E", "test(x)"),  # no package named
            ("build", "-p", "ah-cli"),  # not nextest
            ("nextest", "show-config", "test-groups"),  # builds nothing
        ):
            with self.subTest(cargo=cargo):
                self.assertEqual(decide(*cargo)[0], PASS)
        self.assertEqual(
            decide("nextest", "run", "-p", "ah-cli", "-E", "test(x)", AH_ALLOW_FULL_PACKAGE_BUILD="1")[0], PASS,
        )


# A crate whose tests/*.rs files are modules of bundle targets
# (specs/Integration-Test-Bundling.md): `alpha` and `beta` live in the
# `integration` binary, `gamma` still is a target of its own.
BUNDLED = Targets(
    lib="creds",
    tests=frozenset({"integration", "gamma"}),
    bins=frozenset({"tool"}),
    bundled=(("alpha", "integration"), ("beta", "integration")),
)
# A heavy crate bundled into few targets: heavy by its files, not its targets.
HEAVY_BUNDLED = Targets(
    lib="ah_cli",
    tests=frozenset({"it_a", "it_b"}),
    bins=frozenset(),
    bundled=tuple((f"t{n}", "it_a" if n < 100 else "it_b") for n in range(200)),
)


def decide_bundled(*cargo: str, **environ: str):
    packages = {"creds": BUNDLED, "ah-cli": HEAVY_BUNDLED}
    return guard(list(cargo), targets_of=lambda name: packages[name], environ=environ)


class BundledFiles(unittest.TestCase):
    """An old per-file binary name of a bundled file runs that module's tests."""

    def test_the_old_test_option_runs_the_module_in_its_bundle(self) -> None:
        self.assertEqual(
            translate("creds", ["--test", "alpha"], BUNDLED),
            (["--test=integration", "-E", "(binary_id(=creds::integration) & test(/^alpha::/))"], ["alpha"]),
        )
        # Confined to the module, then to the caller's own filter.
        self.assertEqual(
            translate("creds", ["--test=alpha", "--test", "gamma", "-E", "test(x)", "--no-fail-fast"], BUNDLED),
            (
                ["--test=integration", "--test=gamma", "--no-fail-fast", "-E",
                 "((binary_id(=creds::integration) & test(/^alpha::/)) | binary(=gamma)) & (test(x))"],
                ["alpha"],
            ),
        )
        # Two modules of one bundle build it once.
        new, names = translate("creds", ["--test", "alpha", "--test", "beta"], BUNDLED)
        self.assertEqual(new[0:2], ["--test=integration", "-E"])
        self.assertEqual(names, ["alpha", "beta"])

    def test_old_binary_names_in_a_filter_name_the_module(self) -> None:
        self.assertEqual(
            translate("creds", ["-E", "binary(=alpha) & test(=x)", "-E", "binary_id(creds::beta)"], BUNDLED),
            (
                ["-E", "((binary_id(=creds::integration) & test(/^alpha::/)) & test(=x)) | "
                 "((binary_id(=creds::integration) & test(/^beta::/)))"],
                ["alpha", "beta"],
            ),
        )
        # Another package's same-named binary, and a target that still
        # exists, are left alone.
        self.assertIsNone(translate("creds", ["-E", "binary_id(other::alpha) | binary(gamma)"], BUNDLED))
        self.assertIsNone(translate("creds", ["--test", "gamma"], BUNDLED))
        self.assertIsNone(translate("small", ["--test", "alpha"], LIGHT))

    def test_a_broad_target_option_keeps_only_the_filter_rewrite(self) -> None:
        self.assertEqual(
            translate("creds", ["--tests", "-E", "binary(alpha)"], BUNDLED),
            (["--tests", "-E", "(binary_id(=creds::integration) & test(/^alpha::/))"], ["alpha"]),
        )

    def test_the_focused_recipe_bounds_an_old_name_to_its_bundle(self) -> None:
        self.assertEqual(target_options("creds", ["-E", "binary(=alpha)"], BUNDLED), ["--test=integration"])
        self.assertEqual(target_options("creds", ["-E", "binary_id(=creds::beta)"], BUNDLED), ["--test=integration"])

    def test_the_guard_rewrites_even_a_light_package(self) -> None:
        decision, new, note = decide_bundled("nextest", "run", "-p", "creds", "--test", "alpha")
        self.assertEqual(decision, NARROWED)
        self.assertEqual(
            new,
            ["nextest", "run", "-p", "creds", "--test=integration", "-E",
             "(binary_id(=creds::integration) & test(/^alpha::/))"],
        )
        self.assertIn("alpha of creds are modules of a bundled test binary", note)
        # What the focused recipe hands on: its bound plus the old filter.
        decision, new, _ = decide_bundled("nextest", "run", "--test=integration", "-p", "creds", "-E", "binary(alpha)")
        self.assertEqual(decision, NARROWED)
        self.assertEqual(
            new[-1], "(binary(=integration)) & ((binary_id(=creds::integration) & test(/^alpha::/)))",
        )
        self.assertEqual(decide_bundled("nextest", "run", "-p", "creds", "--test", "gamma")[0], PASS)

    def test_a_heavy_bundled_package_is_heavy_by_its_files(self) -> None:
        self.assertEqual(HEAVY_BUNDLED.test_files, 200)
        decision, _, reason = decide_bundled("nextest", "run", "-p", "ah-cli", "-E", "test(/x/)")
        self.assertEqual(decision, REFUSED)
        self.assertIn("(200 test files)", reason)
        decision, new, _ = decide_bundled("nextest", "run", "-p", "ah-cli", "-E", "binary(t150) & test(=y)")
        self.assertEqual(decision, NARROWED)
        self.assertEqual(new[2], "--test=it_b")

    def test_bundle_roots_are_read_from_the_source(self) -> None:
        with tempfile.TemporaryDirectory(prefix="bundle-root-") as scratch:
            root = Path(scratch) / "integration.rs"
            root.write_text(
                '#[path = "alpha.rs"]\nmod alpha;\n#[path = "beta.rs"]\nmod beta;\n'
                '#[path = "other.rs"]\nmod renamed;\nmod inline {}\n',
                encoding="utf-8",
            )
            self.assertEqual(bundled_modules(str(root)), ["alpha", "beta"])
            self.assertEqual(bundled_modules(str(Path(scratch) / "missing.rs")), [])
        self.assertEqual(bundled_modules(None), [])


ROOT = Path(__file__).resolve().parent.parent
FAKE_CARGO = r"""#!/usr/bin/env python3
import json, os, sys
if sys.argv[1:2] == ["metadata"]:
    print(os.environ["AH_TEST_CARGO_METADATA"])
    sys.exit(0)
with open(os.environ["AH_TEST_ARGV_LOG"], "a", encoding="utf-8") as log:
    log.write(json.dumps(sys.argv[1:]) + "\n")
"""


class DevBinCargo(unittest.TestCase):
    """The guard in front of every `cargo nextest` of the dev shell."""

    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory(prefix="dev-bin-cargo-guard-")
        self.addCleanup(scratch.cleanup)
        self.dir = Path(scratch.name)
        fake = self.dir / "cargo"
        fake.write_text(FAKE_CARGO, encoding="utf-8")
        fake.chmod(0o755)
        self.log = self.dir / "argv.jsonl"
        listing = {"packages": [{"name": "ah-cli", "targets": [{"name": "ah_cli", "kind": ["lib"]}] + [
            {"name": name, "kind": ["test"]} for name in sorted(HEAVY.tests)
        ]}]}
        self.env = {
            key: value for key, value in os.environ.items()
            if key not in ("AH_ALLOW_FULL_PACKAGE_BUILD", "AH_TEST_RESOURCE_GUARD")
        }
        self.env.update(
            PATH=os.pathsep.join([str(self.dir), os.environ["PATH"]]),
            AH_TEST_ARGV_LOG=str(self.log),
            AH_TEST_CARGO_METADATA=json.dumps(listing),
        )

    def cargo(self, *arguments: str, **environ: str) -> tuple[int, list[list[str]], str]:
        result = subprocess.run(
            [str(ROOT / "dev-bin" / "cargo"), *arguments],
            env={**self.env, **environ}, capture_output=True, text=True, timeout=60, check=False,
        )
        calls = [json.loads(line) for line in self.log.read_text().splitlines()] if self.log.exists() else []
        self.log.unlink(missing_ok=True)
        return result.returncode, calls, result.stderr

    def test_the_wrapper_narrows_refuses_or_passes(self) -> None:
        code, calls, err = self.cargo("nextest", "run", "-p", "ah-cli", "-E", "binary(=team_cli) & test(=x)")
        self.assertEqual((code, calls), (0, [["nextest", "run", "--test=team_cli", "-p", "ah-cli", "-E", "binary(=team_cli) & test(=x)"]]), err)
        self.assertIn("building only --test=team_cli", err)

        code, calls, err = self.cargo("nextest", "run", "-p", "ah-cli", "-E", "test(/read_cache/)")
        self.assertEqual((code, calls), (1, []), "an unbounded filtered build reached cargo")
        self.assertIn("refusing to build every test target of ah-cli", err)

        for arguments, environ in (
            (("nextest", "run", "-p", "ah-cli"), {}),
            (("nextest", "run", "-p", "ah-cli", "-E", "test(/read_cache/)"), {"AH_ALLOW_FULL_PACKAGE_BUILD": "1"}),
            (("metadata", "--no-deps"), {}),
        ):
            with self.subTest(arguments=arguments):
                code, calls, err = self.cargo(*arguments, **environ)
                self.assertEqual(code, 0, err)
                if arguments[0] != "metadata":
                    self.assertEqual(calls, [list(arguments)])


# The options of `cargo nextest run --help` (cargo-nextest 0.9.143, as the
# dev shell pins it) that take a value and that the list lacked until
# 2026-12-26: each one's value was read as a test-name filter.
ADDED_VALUE_OPTIONS = (
    "--config-file", "--user-config-file", "--archive-format", "--binaries-metadata",
    "--build-dir-remap", "--target-dir-remap", "--cargo-metadata", "--extract-to",
    "--flaky-result", "--max-progress-running", "--no-tests", "--platform-filter",
    "-R", "--rerun", "--show-progress", "--stress-count", "--stress-duration",
    "--debugger", "--tracer",
)


class ValueTakingOptions(unittest.TestCase):
    """An option's value is not a name filter, in either spelling.

    The two-word cells and the flag cell are the ones the old list failed;
    the `=` cells and the refused name filters passed before too and guard
    against a regression.
    """

    def test_every_listed_option_is_in_the_scripts_list(self) -> None:
        # The list above restates the script's by hand: keep the two together.
        from focused_test_targets import VALUE_OPTIONS
        self.assertEqual(sorted(set(ADDED_VALUE_OPTIONS) - VALUE_OPTIONS), [])
        self.assertFalse("--hide-progress-bar" in VALUE_OPTIONS, "--hide-progress-bar is a flag")

    def test_each_value_option_is_skipped_with_its_value(self) -> None:
        for option in ADDED_VALUE_OPTIONS:
            for spelled in ((option, "some-value"), (f"{option}=some-value",)):
                with self.subTest(spelled=spelled):
                    self.assertEqual(options(*spelled, "-E", "binary(=team_cli)"), ["--test=team_cli"])

    def test_the_callers_target_bound_after_the_option_is_kept(self) -> None:
        # The case that refused real runs: `--config-file <path>` before the
        # caller's own --lib or --test on a heavy package.
        for option in ADDED_VALUE_OPTIONS:
            for spelled in ((option, "some-value"), (f"{option}=some-value",)):
                for bound in (("--lib",), ("--test", "team_cli"), ("--test=team_cli",)):
                    with self.subTest(spelled=spelled, bound=bound):
                        cargo = ("nextest", "run", "-p", "ah-cli", *spelled, *bound, "-E", "test(x)")
                        self.assertEqual(decide(*cargo)[0], PASS)

    def test_a_real_name_filter_after_the_option_is_still_refused(self) -> None:
        for option in ADDED_VALUE_OPTIONS:
            for spelled in ((option, "some-value"), (f"{option}=some-value",)):
                with self.subTest(spelled=spelled):
                    cargo = ("nextest", "run", "-p", "ah-cli", *spelled, "some_test_name")
                    self.assertEqual(decide(*cargo)[0], REFUSED)

    def test_a_flag_takes_no_value(self) -> None:
        # --hide-progress-bar is a flag: read as value-taking, it swallowed
        # the argument after it, here the caller's --lib bound or the filter.
        self.assertEqual(decide("nextest", "run", "-p", "ah-cli", "--hide-progress-bar", "--lib", "-E", "test(x)")[0], PASS)
        self.assertEqual(options("--hide-progress-bar", "-E", "binary(=team_cli)"), ["--test=team_cli"])
        self.assertEqual(decide("nextest", "run", "-p", "ah-cli", "--hide-progress-bar", "some_test_name")[0], REFUSED)


if __name__ == "__main__":
    unittest.main()
