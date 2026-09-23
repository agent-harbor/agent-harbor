#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Exercise the real platform recipe with deliberately absent database tooling."""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parent.parent


class PlatformRunnerTests(unittest.TestCase):
    def assert_missing_postgres_fails(self, required):
        """Isolate resource management and Cargo, preserving the recipe and PG gate."""
        logs = ROOT / "target" / "test-logs" / "platform-runner"
        logs.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(
            prefix=f"required-{required}-", suffix=".log", dir=logs, delete=False
        ) as log, tempfile.TemporaryDirectory() as temporary:
            log_path = Path(log.name)
            fixture = Path(temporary)
            shutil.copy2(ROOT / "Justfile", fixture / "Justfile")
            (fixture / "platform").mkdir()
            (fixture / "platform" / "Cargo.toml").touch()
            scripts = fixture / "scripts"
            scripts.mkdir()
            shutil.copy2(ROOT / "scripts" / "with-ephemeral-postgres.sh", scripts)
            # The resource wrapper is not under test. Forward its arguments so
            # the actual PostgreSQL helper must reject the missing dependency.
            wrapper = scripts / "run-test-suite.sh"
            wrapper.write_text('#!/usr/bin/env bash\nexec "$@"\n')
            wrapper.chmod(0o755)
            binaries = fixture / "bin"
            binaries.mkdir()
            bash = shutil.which("bash")
            just = os.environ.get("AH_TEST_JUST") or shutil.which("just")
            self.assertIsNotNone(bash)
            self.assertIsNotNone(just)
            (binaries / "bash").symlink_to(bash)
            # A successful Cargo sentinel exposes the old false-green path;
            # it must never be reached when PostgreSQL cannot start.
            cargo = binaries / "cargo"
            cargo.write_text('#!/usr/bin/env bash\necho CARGO_REACHED\nexit 0\n')
            cargo.chmod(0o755)
            env = dict(os.environ, PATH=str(binaries), AH_REQUIRE_PLATFORM=required)
            for key in ("BASH_ENV", "ENV", "DATABASE_URL"):
                env.pop(key, None)
            result = subprocess.run(
                [
                    just, "--justfile", str(fixture / "Justfile"),
                    # Avoid evaluating an unrelated compiler lookup under the
                    # deliberately restricted PATH.
                    "--set", "EVALS_LD_LIBRARY_PATH", "",
                    "test-platform-impl", "platform",
                ],
                cwd=fixture,
                env=env,
                stdout=log,
                stderr=subprocess.STDOUT,
                timeout=30,
                check=False,
            )
            log.flush()
            output = log_path.read_text()
            evidence = f"Full output: {log_path} ({log_path.stat().st_size} bytes)"
            self.assertEqual(result.returncode, 1, evidence)
            self.assertIn("'initdb' not found on PATH", output, evidence)
            self.assertNotIn("CARGO_REACHED", output, evidence)

    def test_required_platform_rejects_missing_postgres(self):
        self.assert_missing_postgres_fails("1")

    def test_developer_platform_rejects_missing_postgres(self):
        self.assert_missing_postgres_fails("0")


if __name__ == "__main__":
    unittest.main()
