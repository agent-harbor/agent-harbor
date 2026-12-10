#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the repository-wide Rust gate lock policy.

The guard exists to stop a pre-commit hook from re-resolving the cross-platform
`Cargo.lock` for the local host and writing the narrowed result back. These tests
pin down what the guard got wrong before:

* it only understood `cargo clippy`, so `cargo build` / `cargo run` in the
  milestone hooks slipped through;
* it only read `.pre-commit-config.yaml`, so the Windows hook file was unguarded;
* it scanned the whole Justfile for one subcommand instead of the recipes the
  hooks actually delegate to;
* it matched `cargo` with a regex, so a call adjacent to a quote
  (`bash -lc 'cargo build …'`) was invisible -- the live Windows `rustfmt` hook
  read as NONE DETECTED -- while a mention of cargo inside a string or in prose
  would have been reported as an invocation;
* it fed a folded (`>-`) hook entry through line-oriented comment stripping
  *after* the fold, so an entry whose first line is a `#` comment vanished whole;
* it walked `just` delegations through recipe *headers* only, so the Justfile's
  dominant idiom -- a `just X` call in a recipe body -- was never followed;
* it read hook entries only, so a cargo call moved into a Python script the
  hook runs (the clippy hook's package selector runs `cargo metadata`) left
  the guard's view.
"""

from __future__ import annotations

import unittest
import uuid
from pathlib import Path

from scripts.check_rust_gates_locked import (
    cargo_commands,
    delegated_python_scripts,
    delegated_recipes,
    hook_entries,
    just_recipes,
    lock_writing_commands,
    strip_shell_comment,
    unclassified_commands,
    validate_policy,
)

#: A Justfile whose `lint-rust` satisfies the policy, used as the inert
#: background for tests that are exercising the hook side.
CLEAN_JUSTFILE = "lint-rust:\n    cargo clippy --locked --workspace\n"


def config_with(*commands: str, hook_id: str = "clippy") -> str:
    """Render a one-hook pre-commit config around ``commands``.

    The two comment lines are load-bearing: they assert that a documented
    example in a hook preamble is never mistaken for the active command.
    """

    body = "\n".join(f"          {command}" for command in commands)
    return f"""
repos:
  - repo: local
    hooks:
      - id: {hook_id}
        entry: |
          # A documented example must not count as the active command.
          # cargo clippy --workspace
{body}
"""


def two_hook_config(clippy_command: str, other_command: str) -> str:
    """Render a config with the mandatory clippy hook plus one other hook."""

    return f"""
repos:
  - repo: local
    hooks:
      - id: clippy
        entry: |
          {clippy_command}
      - id: milestone-lint
        entry: |
          {other_command}
"""


def folded_config(*lines: str, hook_id: str = "clippy") -> str:
    """Render a one-hook config whose entry is a **folded** (`>-`) scalar.

    Four hooks in this repository are written this way, and the fold is what
    Blocker B is about: every line collapses into one, so a `#` on the first line
    comments out everything after it.
    """

    body = "\n".join(f"          {line}" for line in lines)
    return f"""
repos:
  - repo: local
    hooks:
      - id: {hook_id}
        entry: >-
{body}
"""


def calls_in(config: str) -> list[tuple[int, str]]:
    """Return ``(line, subcommand)`` for every cargo call in a config's hooks."""

    return [
        (call.line, call.subcommand)
        for _, entry in hook_entries(config)
        for call in cargo_commands(entry)
    ]


class RustGateLockingTests(unittest.TestCase):
    def setUp(self) -> None:
        log_dir = Path("target/test-logs/rust-gate-locking")
        log_dir.mkdir(parents=True, exist_ok=True)
        self.log_path = log_dir / f"{self._testMethodName}-{uuid.uuid4().hex}.log"

    def failure_context(self, errors: list[str]) -> str:
        payload = "\n".join(errors) if errors else "no policy errors"
        self.log_path.write_text(payload + "\n", encoding="utf-8")
        return f"details: {self.log_path} ({self.log_path.stat().st_size} bytes)"

    # ------------------------------------------------------------------
    # The original policy: cargo clippy in the clippy hook and in the
    # Justfile recipe the Windows hook delegates to.
    # ------------------------------------------------------------------

    def test_locked_commands_are_accepted(self) -> None:
        errors = validate_policy(
            config_with("exec cargo clippy --locked --workspace"),
            CLEAN_JUSTFILE,
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_unlocked_hook_is_rejected(self) -> None:
        errors = validate_policy(config_with("exec cargo clippy --workspace"), CLEAN_JUSTFILE)
        self.assertTrue(
            any("hook 'clippy'" in error for error in errors),
            self.failure_context(errors),
        )

    def test_unlocked_delegated_just_recipe_is_rejected(self) -> None:
        errors = validate_policy(
            config_with("just lint-rust"),
            "lint-rust:\n    cargo clippy --workspace\n",
        )
        self.assertTrue(
            any("recipe 'lint-rust'" in error for error in errors),
            self.failure_context(errors),
        )

    def test_missing_clippy_hook_is_rejected(self) -> None:
        errors = validate_policy("repos:\n  - repo: local\n    hooks: []\n", CLEAN_JUSTFILE)
        self.assertTrue(
            any("exactly one clippy hook" in error for error in errors),
            self.failure_context(errors),
        )

    def test_clippy_hook_that_never_runs_clippy_is_rejected(self) -> None:
        errors = validate_policy(config_with("exec cargo build --locked"), CLEAN_JUSTFILE)
        self.assertTrue(
            any("does not invoke cargo clippy" in error for error in errors),
            self.failure_context(errors),
        )

    def test_clippy_hook_may_delegate_to_a_just_recipe(self) -> None:
        """The Windows config satisfies the clippy requirement via `just lint-rust`."""

        errors = validate_policy(config_with("just lint-rust"), CLEAN_JUSTFILE)
        self.assertEqual(errors, [], self.failure_context(errors))

    # ------------------------------------------------------------------
    # The widening: every lock-writing subcommand, in every hook.
    # ------------------------------------------------------------------

    def test_unlocked_build_in_a_non_clippy_hook_is_rejected(self) -> None:
        """The exact defect this widening was written for (milestone-lint)."""

        errors = validate_policy(
            two_hook_config(
                "exec cargo clippy --locked --workspace",
                "cargo build -p ah-cli --bin ah >/dev/null",
            ),
            CLEAN_JUSTFILE,
        )
        self.assertTrue(
            any("hook 'milestone-lint'" in error and "cargo build" in error for error in errors),
            self.failure_context(errors),
        )

    def test_every_lock_writing_subcommand_is_rejected_unlocked(self) -> None:
        for subcommand in ("build", "check", "test", "run", "bench", "doc", "metadata", "tree"):
            with self.subTest(subcommand=subcommand):
                errors = validate_policy(
                    two_hook_config(
                        "exec cargo clippy --locked --workspace",
                        f"cargo {subcommand} --workspace",
                    ),
                    CLEAN_JUSTFILE,
                )
                self.assertTrue(
                    any(f"cargo {subcommand} must use --locked" in error for error in errors),
                    self.failure_context(errors),
                )

    def test_nextest_flag_position_is_accepted(self) -> None:
        """`cargo nextest run --locked` puts the flag after the nextest subcommand."""

        errors = validate_policy(
            two_hook_config(
                "exec cargo clippy --locked --workspace",
                "cargo nextest run --locked --workspace",
            ),
            CLEAN_JUSTFILE,
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_frozen_implies_locked(self) -> None:
        errors = validate_policy(
            two_hook_config("exec cargo clippy --frozen --workspace", "true"),
            "lint-rust:\n    cargo clippy --frozen --workspace\n",
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_offline_alone_does_not_satisfy_the_policy(self) -> None:
        """`--offline` still re-resolves from the registry cache."""

        errors = validate_policy(
            two_hook_config("exec cargo clippy --locked --workspace", "cargo build --offline"),
            CLEAN_JUSTFILE,
        )
        self.assertTrue(
            any("cargo build must use --locked" in error for error in errors),
            self.failure_context(errors),
        )

    def test_lock_owning_subcommands_are_exempt(self) -> None:
        """`cargo update --locked` is a contradiction, so update is not guarded."""

        for subcommand in ("update", "generate-lockfile", "add", "remove", "vendor"):
            with self.subTest(subcommand=subcommand):
                errors = validate_policy(
                    two_hook_config("exec cargo clippy --locked --workspace", f"cargo {subcommand}"),
                    CLEAN_JUSTFILE,
                )
                self.assertEqual(errors, [], self.failure_context(errors))

    def test_cargo_fmt_is_exempt(self) -> None:
        """cargo-fmt runs `cargo metadata --no-deps`, and it rejects `--locked`."""

        errors = validate_policy(
            two_hook_config("exec cargo clippy --locked --workspace", "cargo fmt --all --"),
            CLEAN_JUSTFILE,
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_toolchain_override_and_global_flags_are_skipped(self) -> None:
        errors = validate_policy(
            two_hook_config(
                "exec cargo clippy --locked --workspace", "cargo +nightly -q build --workspace"
            ),
            CLEAN_JUSTFILE,
        )
        self.assertTrue(
            any("cargo build must use --locked" in error for error in errors),
            self.failure_context(errors),
        )

    def test_allow_marker_is_a_documented_escape_hatch(self) -> None:
        errors = validate_policy(
            two_hook_config(
                "exec cargo clippy --locked --workspace",
                "cargo build --manifest-path $FIXTURE/Cargo.toml  # rust-gates-locked: allow",
            ),
            CLEAN_JUSTFILE,
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_an_unclassified_subcommand_fails_closed(self) -> None:
        """The original bug was silent non-coverage; never repeat it."""

        errors = validate_policy(
            two_hook_config("exec cargo clippy --locked --workspace", "cargo udeps --workspace"),
            CLEAN_JUSTFILE,
        )
        self.assertTrue(
            any("cargo udeps is not classified" in error for error in errors),
            self.failure_context(errors),
        )

    def test_a_non_literal_subcommand_is_left_alone(self) -> None:
        """`cargo "$@"` carries no subcommand this guard could classify."""

        self.assertEqual(unclassified_commands('exec cargo "$@"\n'), [])
        self.assertEqual(unclassified_commands("exec cargo $CARGO_SUBCOMMAND --workspace\n"), [])

    # ------------------------------------------------------------------
    # The Windows configuration is in scope.
    # ------------------------------------------------------------------

    def test_an_additional_config_is_scanned(self) -> None:
        errors = validate_policy(
            config_with("exec cargo clippy --locked --workspace"),
            CLEAN_JUSTFILE,
            two_hook_config("just lint-rust", "cargo run -q -p ah-cli --bin ah -- lint"),
        )
        self.assertTrue(
            any(
                "additional hook configuration" in error and "cargo run must use --locked" in error
                for error in errors
            ),
            self.failure_context(errors),
        )

    def test_an_additional_config_when_clean_is_accepted(self) -> None:
        errors = validate_policy(
            config_with("exec cargo clippy --locked --workspace"),
            CLEAN_JUSTFILE,
            two_hook_config("just lint-rust", "cargo run --locked -q -p ah-cli --bin ah -- lint"),
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    # ------------------------------------------------------------------
    # Scope: only hook-reachable commands are the guard's business.
    # ------------------------------------------------------------------

    def test_unreachable_just_recipes_are_not_scanned(self) -> None:
        """A fixture-scoped cargo call in an unrelated recipe is not a violation."""

        justfile = (
            "lint-rust:\n"
            "    cargo clippy --locked --workspace\n"
            "\n"
            "build-test-fixture:\n"
            "    cargo build --manifest-path $TMPDIR/fixture/Cargo.toml\n"
        )
        errors = validate_policy(config_with("just lint-rust"), justfile)
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_recipe_dependencies_are_scanned(self) -> None:
        justfile = (
            "prepare:\n"
            "    cargo build -p ah-cli\n"
            "\n"
            "lint-rust: prepare\n"
            "    cargo clippy --locked --workspace\n"
        )
        errors = validate_policy(config_with("just lint-rust"), justfile)
        self.assertTrue(
            any("recipe 'prepare'" in error for error in errors),
            self.failure_context(errors),
        )

    def test_body_level_just_delegation_is_followed(self) -> None:
        """Blocker C: `just X` in a recipe *body* is this Justfile's main idiom.

        140-plus recipes delegate that way (`ci-all`, `ci-lint`, …). A walk that
        expanded only header dependencies reported coverage it did not have: one
        hop through a body call was invisible, so an unlocked `cargo build` one
        level down from a hook-reachable recipe never fired.
        """

        justfile = (
            "prepare:\n"
            "    cargo build -p ah-cli\n"
            "\n"
            "lint-rust:\n"
            "    just prepare\n"
            "    cargo clippy --locked --workspace\n"
        )
        errors = validate_policy(config_with("just lint-rust"), justfile)
        self.assertTrue(
            any("recipe 'prepare'" in error and "cargo build" in error for error in errors),
            self.failure_context(errors),
        )

    def test_body_level_just_delegation_is_followed_transitively(self) -> None:
        """Two hops through recipe bodies, the `ci-all` -> `ci-lint` -> … shape."""

        justfile = (
            "deep:\n"
            "    cargo test --workspace\n"
            "\n"
            "middle:\n"
            "    just deep\n"
            "\n"
            "lint-rust:\n"
            "    just middle\n"
            "    cargo clippy --locked --workspace\n"
        )
        errors = validate_policy(config_with("just lint-rust"), justfile)
        self.assertTrue(
            any("recipe 'deep'" in error and "cargo test" in error for error in errors),
            self.failure_context(errors),
        )

    def test_a_recipe_named_only_in_a_comment_is_not_a_delegation(self) -> None:
        """Hook preambles routinely point at other recipes in prose."""

        entry = (
            "# Once the pending-test debt clears, widen this with\n"
            "# `just lint-milestone-status-gate`.\n"
            "just lint-rust"
        )
        errors = validate_policy(config_with(*entry.splitlines()), CLEAN_JUSTFILE)
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_delegation_to_a_missing_recipe_is_rejected(self) -> None:
        errors = validate_policy(config_with("just lint-rust", "just no-such-recipe"), CLEAN_JUSTFILE)
        self.assertTrue(
            any("no-such-recipe" in error for error in errors),
            self.failure_context(errors),
        )

    # ------------------------------------------------------------------
    # Parser units.
    # ------------------------------------------------------------------

    def test_comment_lines_never_count_as_commands(self) -> None:
        self.assertEqual(lock_writing_commands("# cargo build --workspace\n"), [])

    def test_cargo_after_a_shell_separator_is_seen(self) -> None:
        found = lock_writing_commands("mkdir -p out && cargo build --workspace\n")
        self.assertEqual([(1, "build")], [(call.line, call.subcommand) for call in found])

    def test_bare_word_cargo_is_not_an_invocation(self) -> None:
        self.assertEqual(lock_writing_commands("echo 'the cargo-build wrapper'\n"), [])

    def test_just_recipe_bodies_report_file_absolute_lines(self) -> None:
        justfile = "# header\n\nlint-rust:\n    cargo clippy --locked --workspace\n"
        recipes = just_recipes(justfile)
        self.assertIn("lint-rust", recipes)
        first_line, dependencies, body = recipes["lint-rust"]
        self.assertEqual(first_line, 4)
        self.assertEqual(dependencies, [])
        self.assertIn("cargo clippy", body)

    # ------------------------------------------------------------------
    # Blocker A: command position, not text adjacency.
    #
    # The regex the guard used required a separator from ``[\s;&|(`]`` before
    # `cargo`, so a quote hid the call. That is not hypothetical: the Windows
    # `rustfmt` hook is `bash -lc 'cargo fmt --all -- …'` and the guard reported
    # NONE DETECTED for it.
    # ------------------------------------------------------------------

    def test_cargo_inside_a_single_quoted_bash_script_is_seen(self) -> None:
        found = lock_writing_commands("bash -lc 'cargo build -p ah-cli'\n")
        self.assertEqual([(1, "build")], [(call.line, call.subcommand) for call in found])

    def test_cargo_inside_a_double_quoted_bash_script_is_seen(self) -> None:
        found = lock_writing_commands('bash -c "cargo build -p ah-cli"\n')
        self.assertEqual([(1, "build")], [(call.line, call.subcommand) for call in found])

    def test_quoted_bash_script_is_rejected_when_unlocked(self) -> None:
        """End to end: the shape of the live Windows hook, through the policy."""

        errors = validate_policy(
            two_hook_config(
                "exec cargo clippy --locked --workspace",
                "bash -lc 'cargo build -p ah-cli --bin ah'",
            ),
            CLEAN_JUSTFILE,
        )
        self.assertTrue(
            any("hook 'milestone-lint'" in error and "cargo build" in error for error in errors),
            self.failure_context(errors),
        )

    def test_cargo_named_inside_a_string_argument_is_not_an_invocation(self) -> None:
        """False positive 1: `echo` does not execute its argument."""

        self.assertEqual(cargo_commands('echo "now run cargo build --release"\n'), [])

    def test_cargo_named_in_prose_is_not_an_invocation(self) -> None:
        """False positive 2: a heredoc body is text, not a command."""

        self.assertEqual(cargo_commands("Try cargo build --release next.\n"), [])

    def test_cargo_passed_as_an_argument_to_just_is_not_an_invocation(self) -> None:
        """False positive 3: `just` runs a recipe; its operands are data."""

        self.assertEqual(cargo_commands("just test-rust-package cargo test\n"), [])

    def test_a_documented_example_in_a_folded_entry_is_not_an_invocation(self) -> None:
        """False positive 4: a `>-` entry whose tail documents a command."""

        config = folded_config(
            "bash -lc 'just lint-rust ||",
            'echo "if that fails, run cargo build --workspace first"\'',
        )
        self.assertEqual(calls_in(config), [])

    def test_a_shell_wrapper_that_takes_an_argv_is_followed(self) -> None:
        """`nix develop -c cargo build` must keep firing."""

        found = lock_writing_commands("nix develop -c cargo build\n")
        self.assertEqual([(1, "build")], [(call.line, call.subcommand) for call in found])

    def test_cargo_reached_through_a_relative_path_is_seen(self) -> None:
        """`dev-bin/cargo build` is cargo; only the basename identifies it."""

        found = lock_writing_commands("dev-bin/cargo build\n")
        self.assertEqual([(1, "build")], [(call.line, call.subcommand) for call in found])

    def test_cargo_reached_through_a_windows_shim_is_seen(self) -> None:
        """`cargo.cmd` is the *intended* cargo on Windows, not an edge case.

        `dev-bin/cargo.cmd` is the intercept shim, and both environment scripts
        prepend `dev-bin` to PATH so it wins over the real `cargo.exe`. Stripping
        only `.exe` meant a hook spelled `cargo.cmd build` had the program name
        `cargo.cmd`, compared unequal to `cargo`, and vanished from the report --
        an unlocked build that the guard silently reported as absent.
        """

        for spelling in (
            "cargo.cmd build --workspace",
            "cargo.exe build --workspace",
            "cargo.bat build --workspace",
            "cargo.CMD build --workspace",
            "dev-bin/cargo.cmd build --workspace",
        ):
            with self.subTest(spelling):
                found = lock_writing_commands(spelling + "\n")
                self.assertEqual(
                    [(1, "build")],
                    [(call.line, call.subcommand) for call in found],
                    f"{spelling!r} was not recognised as a cargo invocation",
                )

    def test_an_unlocked_cmd_shim_call_fails_the_policy(self) -> None:
        """End to end, in the shape a `cargo.cmd` hook entry would carry."""

        errors = validate_policy(
            config_with("exec cargo clippy --locked --workspace"),
            CLEAN_JUSTFILE,
            two_hook_config("just lint-rust", "cargo.cmd run -q -p ah-cli --bin ah -- lint"),
        )
        self.assertTrue(
            any(
                "additional hook configuration" in error and "cargo run must use --locked" in error
                for error in errors
            ),
            self.failure_context(errors),
        )

    def test_a_windows_shim_call_on_an_unparseable_line_is_still_seen(self) -> None:
        """The conservative fallback must know the same names the lexer path does.

        A line the shell lexer refuses (here an unterminated quote) is scanned by
        regex instead. If that regex stops at a bare `cargo`, the shim spelling
        is invisible on exactly the lines where the guard is meant to fail closed.
        """

        found = lock_writing_commands("bash -lc 'cargo.cmd build -p ah-cli\n")
        self.assertEqual([(1, "build")], [(call.line, call.subcommand) for call in found])

    def test_an_unquoted_windows_path_to_cargo_is_seen(self) -> None:
        r"""`C:\tools\cargo.exe build` is cargo, quoted or not.

        A POSIX lexer reads an unquoted backslash as an escape and consumes it,
        which turns the word into `C:toolscargo.exe`, whose basename is not
        `cargo`, while the quoted and forward-slash spellings of the same path
        name cargo. All five rows of the M39 table must agree, and so must the
        other ways a Windows path to cargo is spelled.
        """

        for spelling in (
            r"C:\tools\cargo.exe build",
            r'"C:\tools\cargo.exe" build',
            "C:/tools/cargo.exe build",
            "cargo.cmd build",
            "dev-bin/cargo.cmd build",
            r"c:\tools\cargo build",
            r".\cargo.exe build",
            r"..\dev-bin\cargo.cmd build",
            r"dev-bin\cargo.cmd build",
            r"\\server\share\cargo.exe build",
            r"FOO=1 C:\tools\cargo.exe build",
            r"nix develop -c C:\tools\cargo.exe build",
            r'bash -c "C:\tools\cargo.exe build"',
            r"echo ok && C:\tools\cargo.exe build",
        ):
            with self.subTest(spelling):
                found = lock_writing_commands(spelling + "\n")
                self.assertEqual(
                    [(1, "build")],
                    [(call.line, call.subcommand) for call in found],
                    f"{spelling!r} was not recognised as a cargo invocation",
                )

        # The reported argv keeps the path as written, so a violation names the
        # program the developer will find in the entry.
        [call] = cargo_commands("C:\\tools\\cargo.exe build\n")
        self.assertEqual(call.argv[0], "C:\\tools\\cargo.exe")

    def test_an_unlocked_windows_path_call_fails_the_policy(self) -> None:
        r"""End to end: an unquoted `C:\…\cargo.exe` hook entry is a violation."""

        errors = validate_policy(
            config_with("exec cargo clippy --locked --workspace"),
            CLEAN_JUSTFILE,
            two_hook_config("just lint-rust", r"C:\tools\cargo.exe run -q -p ah-cli --bin ah -- lint"),
        )
        self.assertTrue(
            any(
                "additional hook configuration" in error and "cargo run must use --locked" in error
                for error in errors
            ),
            self.failure_context(errors),
        )
        errors = validate_policy(
            config_with("exec cargo clippy --locked --workspace"),
            CLEAN_JUSTFILE,
            two_hook_config(
                "just lint-rust", r"C:\tools\cargo.exe run --locked -q -p ah-cli --bin ah -- lint"
            ),
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_a_backslash_outside_a_windows_path_keeps_its_posix_meaning(self) -> None:
        r"""Only a Windows-path-shaped *command word* reads `\` as a separator.

        Everywhere else an unquoted `\x` means `x`, exactly as the shell runs
        it: `ca\rgo` is cargo, `bu\ild` is the subcommand `build`, and a Windows
        path to cargo in argument position is data, not a command.
        """

        for spelling, expected in (
            (r"ca\rgo build", ["build"]),
            (r"\cargo build", ["build"]),
            (r"cargo bu\ild -p ah-cli", ["build"]),
            (r"echo C:\tools\cargo.exe build", []),
            (r"edit C:\tools\cargo.toml build", []),
            (r"C:\tools\notcargo.exe build", []),
            (r"C:\tools\cargo-nextest.exe build", []),
        ):
            with self.subTest(spelling):
                self.assertEqual(
                    expected,
                    [call.subcommand for call in lock_writing_commands(spelling + "\n")],
                )

        # An escaped letter inside the pinning flag is still the pinning flag.
        [call] = cargo_commands("cargo build --loc\\ked\n")
        self.assertIn("--locked", call.argv)

    def test_a_windows_reading_never_hides_a_program_posix_already_names(self) -> None:
        r"""A suffixed word with an escaped letter keeps its POSIX program.

        `ca\rgo.exe` is shaped like a Windows path (it has an executable
        suffix), but its Windows basename `rgo.exe` names nothing while its POSIX
        reading `cargo.exe` names cargo. The Windows reading exists to make calls
        visible, so it must never be the reason one is lost -- not cargo, not a
        wrapper or a shell runner in front of cargo, and not a `just` delegation.
        """

        for spelling in (
            r"ca\rgo.exe build",
            r"c\argo.exe build",
            r"en\v.exe cargo build",
            r"bas\h.exe -c 'cargo build'",
        ):
            with self.subTest(spelling):
                self.assertEqual(
                    ["build"], [call.subcommand for call in lock_writing_commands(spelling + "\n")]
                )
        self.assertEqual(delegated_recipes(r"ju\st.cmd lint-rust"), ["lint-rust"])
        self.assertEqual(delegated_recipes(r"j\ust.exe lint-rust"), ["lint-rust"])

    def test_a_literal_mark_character_in_the_source_is_never_a_mark(self) -> None:
        """Text that already holds the private-use mark is read purely as POSIX.

        Otherwise a stray U+E000 would be stripped from every token, turning
        `--locked` followed by U+E000 -- which is not the pinning flag -- into `--locked`.
        """

        [call] = cargo_commands("cargo build --locked\ue000\n")
        self.assertNotIn("--locked", call.argv)
        # Unmarked, the whole line is POSIX: the Windows reading is off for it.
        self.assertEqual(lock_writing_commands("C:\\tools\\cargo.exe build \ue000\n"), [])

    def test_a_just_delegation_through_a_windows_shim_is_followed(self) -> None:
        """`dev-bin/just.cmd` exists for the same reason `cargo.cmd` does."""

        self.assertEqual(delegated_recipes("just.cmd lint-rust"), ["lint-rust"])

    def test_an_extension_does_not_turn_a_data_word_into_a_command(self) -> None:
        """Only a stripped basename that *equals* cargo counts.

        `cargo.toml` and `cargo-nextest.cmd` both keep a basename that is not
        `cargo`, so widening the suffix list cannot manufacture findings.
        """

        self.assertEqual(cargo_commands("edit cargo.toml build now\n"), [])
        self.assertEqual(cargo_commands("notcargo.cmd build --workspace\n"), [])
        self.assertEqual(cargo_commands("cargo-nextest.cmd build --workspace\n"), [])

    def test_a_line_continuation_does_not_swallow_the_command(self) -> None:
        r"""`\<newline>` is a line continuation; it must produce no token.

        The lexer emits a lone ``"\n"`` token for an escaped newline that stands
        as its own word. Left in the stream it is read as an ordinary argument,
        which is the fail-OPEN direction: it displaced the script operand of
        ``bash -c``, and every cargo call inside the continued script vanished
        from the report. All three placements below regressed that way.
        """

        for label, entry in (
            ("before the script argument", "bash -c \\\n 'cargo build -p ah-cli'\n"),
            ("mid-argv", "bash \\\n -c 'cargo build -p ah-cli'\n"),
            ("between cargo and its subcommand", "cargo \\\n build -p ah-cli\n"),
        ):
            with self.subTest(label):
                found = lock_writing_commands(entry)
                self.assertEqual(
                    ["build"],
                    [call.subcommand for call in found],
                    f"a line continuation {label} hid the cargo call",
                )

    def test_an_unbalanced_quote_does_not_crash_the_guard(self) -> None:
        """Hook entries are not guaranteed to be valid shell.

        The lexer raises on a quote that never closes, so the scan falls back to
        a conservative regex for that line: fail closed, do not explode.
        """

        found = lock_writing_commands("bash -lc 'cargo build -p ah-cli\n")
        self.assertEqual([(1, "build")], [(call.line, call.subcommand) for call in found])

    def test_the_fallback_still_recognises_a_pinning_flag(self) -> None:
        """A `--locked` glued to a stray quote is still `--locked`.

        Otherwise the conservative fallback turns every unparseable line into a
        false violation, which is how an escape hatch becomes a nuisance.
        """

        errors = validate_policy(
            two_hook_config(
                "exec cargo clippy --locked --workspace",
                "bash -lc 'cargo build --locked -p ah-cli",
            ),
            CLEAN_JUSTFILE,
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_a_multi_line_quoted_script_reports_its_own_line_numbers(self) -> None:
        """Both hook configs open a script with `bash -c '` and close it later.

        A finding inside such a script must name the line the call is on, not the
        line the quote opened on, or the report is useless.
        """

        entry = (
            "bash -c '\n"
            "set -euo pipefail\n"
            "AH_BIN=\"${CARGO_TARGET_DIR:-target}/debug/ah\"\n"
            "cargo build -p ah-cli --bin ah >/dev/null\n"
            "' --\n"
        )
        found = lock_writing_commands(entry)
        self.assertEqual([(4, "build")], [(call.line, call.subcommand) for call in found])

    def test_pinning_flags_are_read_from_the_invocation_not_the_line(self) -> None:
        """`--locked` inside a quoted script is still `--locked`.

        Splitting the raw line left a trailing quote glued to the flag
        (`--locked'`), which no longer compared equal to `--locked`.
        """

        errors = validate_policy(
            two_hook_config(
                "exec cargo clippy --locked --workspace",
                "bash -lc 'cargo build --locked -p ah-cli'",
            ),
            CLEAN_JUSTFILE,
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_a_hash_inside_a_word_does_not_start_a_comment(self) -> None:
        """POSIX opens a comment only at the start of a word.

        `shlex`'s own comment handling cuts at any unquoted `#`, which truncates
        a Nix flake reference and loses the command behind it.
        """

        self.assertEqual(strip_shell_comment("nix develop .#dev -c cargo build"),
                         "nix develop .#dev -c cargo build")
        self.assertEqual(strip_shell_comment("cargo build --locked  # note"),
                         "cargo build --locked  ")
        self.assertEqual(strip_shell_comment('echo "a # b"'), 'echo "a # b"')
        found = lock_writing_commands("nix develop .#dev -c cargo build\n")
        self.assertEqual([(1, "build")], [(call.line, call.subcommand) for call in found])

    def test_a_just_delegation_inside_a_quoted_script_is_seen(self) -> None:
        self.assertEqual(delegated_recipes("bash -lc 'just lint-rust'"), ["lint-rust"])

    # ------------------------------------------------------------------
    # Blocker B: a folded (`>-`) entry must not swallow itself.
    # ------------------------------------------------------------------

    def test_a_folded_entry_whose_first_line_is_a_comment_is_still_scanned(self) -> None:
        """The exact shape that yielded `[]`.

        `# rebuild first` folds onto `cargo build -p ah-cli`, producing one line
        that begins with `#`; line-oriented comment stripping then discarded the
        whole entry. The same content spelled with `|` was caught, which is what
        made the hole invisible.
        """

        config = folded_config("# rebuild first", "cargo build -p ah-cli")
        self.assertEqual(calls_in(config), [(1, "build")])

    def test_a_folded_entry_with_a_leading_comment_fails_the_policy(self) -> None:
        errors = validate_policy(
            folded_config("# rebuild first", "cargo build -p ah-cli"),
            CLEAN_JUSTFILE,
        )
        self.assertTrue(
            any("cargo build must use --locked" in error for error in errors),
            self.failure_context(errors),
        )

    def test_a_folded_entry_without_comments_keeps_pyyaml_s_own_fold(self) -> None:
        """The common case must stay bit-exact, not approximated.

        This is the live Windows `rustfmt` hook: a folded `bash -lc '…'` split
        across two source lines. It has to re-join into valid shell, or the
        lexer sees an unterminated quote instead of a `cargo fmt` call.
        """

        config = folded_config(
            "bash -lc 'cargo fmt --all -- || { echo \"Skipping cargo fmt:",
            'unavailable in this Windows environment (path-length limitation)"; exit 0; }\'',
        )
        (_, entry), = hook_entries(config)
        self.assertNotIn("\n", entry)
        self.assertEqual([(call.line, call.subcommand) for call in cargo_commands(entry)],
                         [(1, "fmt")])

    def test_a_shell_comment_inside_a_literal_block_is_still_ignored(self) -> None:
        """A `|` entry stays line-oriented, so its `#` lines are real comments."""

        config = """
repos:
  - repo: local
    hooks:
      - id: clippy
        entry: |
          # cargo build --workspace
          cargo clippy --locked --workspace
"""
        (_, entry), = hook_entries(config)
        self.assertEqual([(call.line, call.subcommand) for call in cargo_commands(entry)],
                         [(2, "clippy")])

    # ------------------------------------------------------------------
    # Python scripts a hook entry runs.
    # ------------------------------------------------------------------

    def test_an_unlocked_cargo_call_in_a_hook_script_is_rejected(self) -> None:
        scripts = {
            "scripts/hooks/select.py": (
                "import subprocess\n"
                "subprocess.run(['cargo', 'metadata', '--format-version', '1'])\n"
            )
        }
        errors = validate_policy(
            config_with("python3 scripts/hooks/select.py", "exec cargo clippy --locked --workspace"),
            CLEAN_JUSTFILE,
            read_script=scripts.get,
        )
        self.assertTrue(
            any(
                "scripts/hooks/select.py (run by hook 'clippy'), line 2: cargo metadata must use --locked"
                in error
                for error in errors
            ),
            self.failure_context(errors),
        )

    def test_a_locked_cargo_call_in_a_hook_script_is_accepted(self) -> None:
        scripts = {
            "scripts/hooks/select.py": (
                "CMD = ('cargo', 'metadata', '--locked', '--no-deps')\n"
                "OTHER = ['cargo', 'fmt', '--all']\n"
            )
        }
        errors = validate_policy(
            config_with(
                'SCOPE="$(python3 scripts/hooks/select.py -- "$@")" || exit 1',
                "exec cargo clippy --locked $SCOPE",
            ),
            CLEAN_JUSTFILE,
            read_script=scripts.get,
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_a_missing_hook_script_is_reported(self) -> None:
        errors = validate_policy(
            config_with("python3 scripts/hooks/gone.py", "exec cargo clippy --locked --workspace"),
            CLEAN_JUSTFILE,
            read_script=lambda _path: None,
        )
        self.assertTrue(
            any("runs scripts/hooks/gone.py, which does not exist" in error for error in errors),
            self.failure_context(errors),
        )

    def test_unittest_and_inline_python_run_no_script(self) -> None:
        entry = "python3 -m unittest scripts/test_x.py && python3 -c 'print(1)' && python3 -u scripts/run.py"
        self.assertEqual(delegated_python_scripts(entry), ["scripts/run.py"])

    def test_a_non_literal_subcommand_in_a_script_is_left_alone(self) -> None:
        scripts = {"scripts/hooks/select.py": "subprocess.run(['cargo', sub])\n"}
        errors = validate_policy(
            config_with("python3 scripts/hooks/select.py", "exec cargo clippy --locked --workspace"),
            CLEAN_JUSTFILE,
            read_script=scripts.get,
        )
        self.assertEqual(errors, [], self.failure_context(errors))


if __name__ == "__main__":
    unittest.main()
