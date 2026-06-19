#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Extract Cursor Authentication Token

This script checks whether Cursor authentication material is present in the
local database using the same lookup order as the ah-agents crate. It does not
print or write raw token material.
"""

from dataclasses import dataclass
import hashlib
import sqlite3
import os
import sys


@dataclass(frozen=True)
class CursorTokenRecord:
    """Metadata for a discovered Cursor token."""

    source_key: str
    value: str


def get_cursor_db_path():
    """Get the platform-specific Cursor database path"""
    home = os.path.expanduser("~")

    # Linux path (from the Rust code)
    db_path = os.path.join(home, ".config/Cursor/User/globalStorage/state.vscdb")

    if os.path.exists(db_path):
        return db_path

    print("Cursor database not found in the default Linux location")
    return None


def extract_cursor_token():
    """Return Cursor authentication token metadata from the local database."""
    db_path = get_cursor_db_path()
    if not db_path:
        return None

    try:
        with sqlite3.connect(db_path) as conn:
            cursor = conn.cursor()

            # Query all cursorAuth keys (same as in the Rust code)
            cursor.execute("SELECT key, value FROM ItemTable WHERE key LIKE 'cursorAuth/%'")

            tokens = {}
            for key, value in cursor.fetchall():
                tokens[key] = value
                print(f"Found credential key: {key}")

        # Try different token types in order of preference
        # 1. API key first
        if 'cursorAuth/apiKey' in tokens:
            print("Using API key")
            return CursorTokenRecord('cursorAuth/apiKey', tokens['cursorAuth/apiKey'])

        # 2. Access token
        if 'cursorAuth/accessToken' in tokens:
            print("Using access token")
            return CursorTokenRecord('cursorAuth/accessToken', tokens['cursorAuth/accessToken'])

        # 3. Refresh token
        if 'cursorAuth/refreshToken' in tokens:
            print("Using refresh token")
            return CursorTokenRecord('cursorAuth/refreshToken', tokens['cursorAuth/refreshToken'])

        print("No suitable authentication token found")
        return None

    except Exception as e:
        print(f"Error accessing Cursor database: {type(e).__name__}")
        return None


def token_fingerprint(token):
    """Return a short non-secret fingerprint for operator correlation."""
    return hashlib.sha256(token.encode("utf-8")).hexdigest()[:12]


def main():
    print("Extracting Cursor Authentication Token...")
    print("=" * 50)

    record = extract_cursor_token()

    if record:
        print("\nSuccessfully found Cursor authentication material.")
        print(f"Selected source: {record.source_key}")
        print(f"Token fingerprint: sha256:{token_fingerprint(record.value)}")
        print("Raw token material is intentionally not printed or written to disk.")

        return 0
    else:
        print("\nCould not find Cursor authentication material")
        print("Make sure Cursor is installed and you're logged in")
        return 1


if __name__ == "__main__":
    sys.exit(main())
