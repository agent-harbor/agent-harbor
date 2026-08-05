#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the repository-wide Clippy lock policy."""

from __future__ import annotations

import unittest
import uuid
from pathlib import Path

from scripts.check_rust_gates_locked import validate_policy


def config_with(command: str) -> str:
    return f"""
repos:
  - repo: local
    hooks:
      - id: clippy
        entry: |
          # A documented example must not count as the active command.
          # cargo clippy --workspace
          {command}
"""


class RustGateLockingTests(unittest.TestCase):
    def setUp(self) -> None:
        log_dir = Path("target/test-logs/rust-gate-locking")
        log_dir.mkdir(parents=True, exist_ok=True)
        self.log_path = log_dir / f"{self._testMethodName}-{uuid.uuid4().hex}.log"

    def failure_context(self, errors: list[str]) -> str:
        payload = "\n".join(errors) if errors else "no policy errors"
        self.log_path.write_text(payload + "\n", encoding="utf-8")
        return f"details: {self.log_path} ({self.log_path.stat().st_size} bytes)"

    def test_locked_commands_are_accepted(self) -> None:
        errors = validate_policy(
            config_with("exec cargo clippy --locked --workspace"),
            "lint-rust:\n    cargo clippy --locked --workspace\n",
        )
        self.assertEqual(errors, [], self.failure_context(errors))

    def test_unlocked_hook_is_rejected(self) -> None:
        errors = validate_policy(
            config_with("exec cargo clippy --workspace"),
            "lint-rust:\n    cargo clippy --locked --workspace\n",
        )
        self.assertTrue(
            any(".pre-commit-config.yaml clippy hook" in error for error in errors),
            self.failure_context(errors),
        )

    def test_unlocked_just_recipe_is_rejected(self) -> None:
        errors = validate_policy(
            config_with("exec cargo clippy --locked --workspace"),
            "lint-rust:\n    cargo clippy --workspace\n",
        )
        self.assertTrue(
            any("Justfile" in error for error in errors),
            self.failure_context(errors),
        )

    def test_missing_clippy_hook_is_rejected(self) -> None:
        errors = validate_policy(
            "repos:\n  - repo: local\n    hooks: []\n",
            "lint-rust:\n    cargo clippy --locked --workspace\n",
        )
        self.assertTrue(
            any("exactly one clippy hook" in error for error in errors),
            self.failure_context(errors),
        )


if __name__ == "__main__":
    unittest.main()
