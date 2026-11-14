#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for scripts/check_test_recipes_use_runner.py.

Every case is a small literal Justfile, so no mock is involved: the checker is a
pure function of the Justfile text. The last case runs it over the real
Justfile, which is the property the pre-commit hook enforces.
"""

from __future__ import annotations

import unittest
from pathlib import Path

from scripts.check_test_recipes_use_runner import find_bypasses

RUNNER = '"{{root-dir}}/scripts/run-test-suite.sh"'


def recipes_flagged(justfile: str) -> list[str]:
    return [bypass.recipe for bypass in find_bypasses(justfile)]


class BareCallsAreReported(unittest.TestCase):
    def test_bare_cargo_test(self) -> None:
        self.assertEqual(recipes_flagged("t:\n    cargo test -p foo\n"), ["t"])

    def test_bare_cargo_nextest_run(self) -> None:
        self.assertEqual(recipes_flagged("t:\n    cargo nextest run -p foo\n"), ["t"])

    def test_assignment_prefix_does_not_hide_the_call(self) -> None:
        justfile = "t:\n    AGENTHARBORFS_TRANSPORT=fuse cargo nextest run -p foo\n"
        self.assertEqual(recipes_flagged(justfile), ["t"])

    def test_just_quiet_prefix_does_not_hide_the_call(self) -> None:
        self.assertEqual(recipes_flagged("t:\n    @cargo test -p foo\n"), ["t"])
        self.assertEqual(recipes_flagged("t:\n    -@cargo test -p foo\n"), ["t"])

    def test_toolchain_and_global_flags_are_skipped(self) -> None:
        self.assertEqual(recipes_flagged("t:\n    cargo +nightly -q test -p foo\n"), ["t"])

    def test_global_options_with_values_are_skipped(self) -> None:
        self.assertEqual(recipes_flagged("t:\n    cargo --config net.offline=true test\n"), ["t"])
        self.assertEqual(recipes_flagged("t:\n    cargo -Z unstable-options test -p foo\n"), ["t"])
        justfile = "t:\n    cargo nextest --manifest-path x/Cargo.toml run\n"
        self.assertEqual(recipes_flagged(justfile), ["t"])

    def test_bare_cargo_insta_test(self) -> None:
        # `cargo insta test` runs the suite (through cargo test or nextest).
        self.assertEqual(recipes_flagged("t:\n    cargo insta test -p foo\n"), ["t"])

    def test_shebang_recipe(self) -> None:
        justfile = "t:\n    #!/usr/bin/env bash\n    set -euo pipefail\n    cargo test -p foo\n"
        self.assertEqual(recipes_flagged(justfile), ["t"])

    def test_call_after_a_routed_one_on_the_same_line(self) -> None:
        # The runner wraps only its own command; the one after `&&` is outside.
        justfile = f"t:\n    {RUNNER} cargo test -p a && cargo test -p b\n"
        bypasses = find_bypasses(justfile)
        self.assertEqual(len(bypasses), 1)
        self.assertEqual(bypasses[0].line, 2)

    def test_hand_waived_guard_is_still_a_bypass(self) -> None:
        # The shape the PostgreSQL gates had: waiving the guard is not routing.
        justfile = (
            "t:\n"
            '    "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- \\\n'
            "        env AH_TEST_RESOURCE_GUARD=1 cargo nextest run -p foo\n"
        )
        self.assertEqual(recipes_flagged(justfile), ["t"])

    def test_reported_line_is_file_absolute(self) -> None:
        justfile = "a:\n    echo hi\n\nb:\n    echo one\n    cargo test -p foo\n"
        self.assertEqual([bypass.line for bypass in find_bypasses(justfile)], [6])


class RoutedCallsPass(unittest.TestCase):
    def test_runner_directly(self) -> None:
        self.assertEqual(recipes_flagged(f"t:\n    {RUNNER} cargo test -p foo\n"), [])

    def test_runner_with_env(self) -> None:
        justfile = (
            f't:\n    {RUNNER} env CI_SKIP_TRACKER_WORKSPACE_ROOT="{{{{root-dir}}}}" '
            "{{CARGO_DEBUG_ENV}} AGENTHARBORFS_TRANSPORT=fuse cargo nextest run -p foo\n"
        )
        self.assertEqual(recipes_flagged(justfile), [])

    def test_runner_with_shell_string(self) -> None:
        justfile = f"t:\n    {RUNNER} bash -c 'cargo nextest run -p a && cargo nextest run -p b'\n"
        self.assertEqual(recipes_flagged(justfile), [])

    def test_runner_behind_other_wrappers(self) -> None:
        justfile = (
            "t:\n"
            '    "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- \\\n'
            f"      {RUNNER} ./scripts/xvfb-run-test.sh cargo nextest run -p foo\n"
        )
        self.assertEqual(recipes_flagged(justfile), [])

    def test_runner_inside_a_quiet_compound_line(self) -> None:
        justfile = (
            "t:\n"
            "    @source ./scripts/dev-identity-setup.sh && \\\n"
            f"        AH_VAULT_TESTS=1 {RUNNER} cargo nextest run -p foo\n"
        )
        self.assertEqual(recipes_flagged(justfile), [])

    def test_delegation_to_a_test_recipe(self) -> None:
        self.assertEqual(recipes_flagged("t:\n    just test-rust-package-focused foo\n"), [])

    def test_nextest_commands_that_run_no_test(self) -> None:
        justfile = "t:\n    cargo nextest list -p foo\n    cargo nextest archive --archive-file x\n"
        self.assertEqual(recipes_flagged(justfile), [])

    def test_insta_commands_that_run_no_test(self) -> None:
        justfile = "t:\n    cargo insta accept -p foo\n    cargo insta review\n    cargo insta pending-snapshots\n"
        self.assertEqual(recipes_flagged(justfile), [])

    def test_mentions_in_comments_and_strings(self) -> None:
        justfile = "t:\n    # cargo test -p foo\n    echo 'run cargo test -p foo'\n"
        self.assertEqual(recipes_flagged(justfile), [])


class Exemptions(unittest.TestCase):
    def test_marker_above_the_header_exempts_the_recipe(self) -> None:
        justfile = (
            "# Runs inside a dedicated VM.\n"
            "# test-runner: exempt -- the VM boundary provides the isolation.\n"
            "[positional-arguments]\n"
            "t *args:\n"
            "    cargo test -p foo\n"
        )
        self.assertEqual(recipes_flagged(justfile), [])

    def test_marker_does_not_leak_past_a_blank_line(self) -> None:
        justfile = "# test-runner: exempt -- for `a` only\na:\n    echo\n\nt:\n    cargo test -p foo\n"
        self.assertEqual(recipes_flagged(justfile), ["t"])


class RealJustfile(unittest.TestCase):
    def test_every_test_recipe_uses_the_runner(self) -> None:
        justfile = Path(__file__).resolve().parent.parent / "Justfile"
        bypasses = find_bypasses(justfile.read_text(encoding="utf-8"))
        self.assertEqual(bypasses, [], "\n".join(f"{b.line} {b.recipe}: {b.command}" for b in bypasses))


if __name__ == "__main__":
    unittest.main()
