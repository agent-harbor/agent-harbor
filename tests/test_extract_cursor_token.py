#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
import uuid
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
TARGET_DIR = Path(os.environ["CARGO_TARGET_DIR"]) if os.environ.get("CARGO_TARGET_DIR") else (REPO_ROOT / "target")
SCRIPT = REPO_ROOT / "extract_cursor_token.py"


class ExtractCursorTokenSecurityTests(unittest.TestCase):
    def test_default_execution_does_not_disclose_cursor_tokens(self):
        log_dir = TARGET_DIR / "test-logs" / "extract_cursor_token"
        log_dir.mkdir(parents=True, exist_ok=True)
        log_path = log_dir / f"{self.id().split('.')[-1]}-{uuid.uuid4().hex}.log"

        api_key = "sk-cursor-1234567890abcdef1234567890abcdef"
        access_token = (
            "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9."
            "eyJzdWIiOiJ1c2VyLTEyMyIsImF1ZCI6ImN1cnNvciJ9."
            "signature-secret-tail-1234567890"
        )
        refresh_token = "cursor-refresh-token-rfr_1234567890abcdef"
        protected_values = [api_key, access_token, refresh_token]

        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            home = tmp_path / "home"
            workdir = tmp_path / "work"
            db_path = home / ".config" / "Cursor" / "User" / "globalStorage" / "state.vscdb"
            db_path.parent.mkdir(parents=True)
            workdir.mkdir()

            conn = sqlite3.connect(db_path)
            try:
                conn.execute("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value TEXT)")
                conn.executemany(
                    "INSERT INTO ItemTable (key, value) VALUES (?, ?)",
                    [
                        ("cursorAuth/apiKey", api_key),
                        ("cursorAuth/accessToken", access_token),
                        ("cursorAuth/refreshToken", refresh_token),
                    ],
                )
                conn.commit()
            finally:
                conn.close()

            env = os.environ.copy()
            env["HOME"] = str(home)

            result = subprocess.run(
                [sys.executable, str(SCRIPT)],
                cwd=workdir,
                env=env,
                text=True,
                capture_output=True,
                check=False,
            )

            output = f"stdout:\n{result.stdout}\n\nstderr:\n{result.stderr}\n"
            log_path.write_text(output, encoding="utf-8")

            token_file = workdir / "cursor_token.txt"
            self.assertEqual(
                result.returncode,
                0,
                f"helper should find the fixture token; log={log_path} size={log_path.stat().st_size}",
            )
            self.assertFalse(
                token_file.exists(),
                f"default execution must not write raw tokens to disk; log={log_path} size={log_path.stat().st_size}",
            )
            for value in protected_values:
                self.assertNotIn(
                    value,
                    output,
                    f"default execution leaked protected token material; log={log_path} size={log_path.stat().st_size}",
                )


if __name__ == "__main__":
    unittest.main()
