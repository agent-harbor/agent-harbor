#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for scripts/check-electron-app-payload.py.

The payload trees are real directories in a temporary directory, shaped like
`dist-electron/` and like a finished `Agent Harbor.app`. The source-scan tests
read the real `electron-app/src/main` and the real
`electron-app/bundle-files.json`, so adding a `join(__dirname, ...)` path to
the main process without listing it fails here.

Run: python3 -m unittest scripts/test_check_electron_app_payload.py
"""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
REPO = SCRIPTS.parent
CHECK_PATH = SCRIPTS / "check-electron-app-payload.py"
MAIN_SOURCES = REPO / "electron-app" / "src" / "main"

SPEC = importlib.util.spec_from_file_location("check_electron_app_payload", CHECK_PATH)
assert SPEC is not None and SPEC.loader is not None
check = importlib.util.module_from_spec(SPEC)
sys.modules["check_electron_app_payload"] = check
SPEC.loader.exec_module(check)

MANIFEST = check.Manifest.load(check.DEFAULT_MANIFEST)

# What vite-plugin-electron writes for a preload: one CommonJS file.
CJS_PRELOAD = '"use strict";\nconst electron = require("electron");\nelectron.contextBridge.exposeInMainWorld("x", {});\n'
RENDERER_HTML = '<!doctype html><html><head><script type="module" crossorigin src="./assets/index-abc.js"></script></head><body></body></html>\n'


def write_complete_dist(dist: Path) -> None:
    """A dist-electron tree holding every file the manifest lists."""
    for rel in MANIFEST.files:
        path = dist / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.suffix == ".html":
            path.write_text(RENDERER_HTML)
            (path.parent / "assets").mkdir(exist_ok=True)
            (path.parent / "assets" / "index-abc.js").write_text("console.log(1);\n")
        elif rel in MANIFEST.preloads:
            path.write_text(CJS_PRELOAD)
        else:
            path.write_text("import { app } from 'electron';\n")


class DistElectronTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="check-electron-payload-")
        self.dist = Path(self._tmp.name) / "dist-electron"
        write_complete_dist(self.dist)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_complete_payload_passes(self) -> None:
        self.assertEqual(check.check_dist_electron(self.dist, MANIFEST), [])

    def test_missing_preloads_fail_like_the_2026_11_05_app(self) -> None:
        # The Nix app of agent-harbor f0c31f91 had index.js and both renderer
        # directories, and neither preload.
        (self.dist / "renderer" / "preload.mjs").unlink()
        (self.dist / "renderer" / "health-preload.mjs").unlink()
        self.assertEqual(
            check.check_dist_electron(self.dist, MANIFEST),
            ["missing: renderer/preload.mjs", "missing: renderer/health-preload.mjs"],
        )

    def test_empty_file_fails(self) -> None:
        (self.dist / "index.js").write_text("")
        self.assertEqual(check.check_dist_electron(self.dist, MANIFEST), ["empty: index.js"])

    def test_html_with_missing_asset_fails(self) -> None:
        (self.dist / "renderer" / "health" / "assets" / "index-abc.js").unlink()
        self.assertEqual(
            check.check_dist_electron(self.dist, MANIFEST),
            ["renderer/health/index.html: references missing './assets/index-abc.js'"],
        )

    def test_html_root_relative_reference_fails(self) -> None:
        (self.dist / "renderer" / "onboarding" / "index.html").write_text(
            '<script src="/assets/index-abc.js"></script>'
        )
        self.assertEqual(
            check.check_dist_electron(self.dist, MANIFEST),
            ["renderer/onboarding/index.html: root-relative reference '/assets/index-abc.js'"],
        )

    def test_html_external_references_are_ignored(self) -> None:
        (self.dist / "renderer" / "onboarding" / "index.html").write_text(
            '<link href="https://fonts.example/x.css"><img src="data:image/png;base64,AA=="><a href="#top">'
        )
        self.assertEqual(check.check_dist_electron(self.dist, MANIFEST), [])

    def test_split_preload_fails(self) -> None:
        (self.dist / "renderer" / "preload.mjs").write_text('const c = require("./chunk.mjs");\n')
        self.assertEqual(
            check.check_dist_electron(self.dist, MANIFEST),
            ["renderer/preload.mjs: requires another payload file (a split preload)"],
        )

    def test_esm_preload_fails(self) -> None:
        (self.dist / "renderer" / "health-preload.mjs").write_text(
            "import { contextBridge } from 'electron';\n"
        )
        self.assertEqual(
            check.check_dist_electron(self.dist, MANIFEST),
            ["renderer/health-preload.mjs: is an ES module (a sandboxed preload must be CommonJS)"],
        )

    def test_command_line_exit_status(self) -> None:
        ok = subprocess.run(
            [sys.executable, "-I", str(CHECK_PATH), "--dist-electron", str(self.dist)],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(ok.returncode, 0, ok.stderr)
        (self.dist / "renderer" / "preload.mjs").unlink()
        bad = subprocess.run(
            [sys.executable, "-I", str(CHECK_PATH), "--dist-electron", str(self.dist)],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(bad.returncode, 1)
        self.assertIn("missing: renderer/preload.mjs", bad.stderr)


class AppBundleTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="check-electron-payload-app-")
        self.app = Path(self._tmp.name) / "Agent Harbor.app"
        payload = self.app / "Contents" / "Resources" / "app"
        write_complete_dist(payload / "dist-electron")
        (payload / "package.json").write_text(json.dumps({"main": "dist-electron/index.js"}))

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_complete_app_passes(self) -> None:
        self.assertEqual(check.check_app(self.app, MANIFEST), [])

    def test_app_missing_preload_fails(self) -> None:
        (self.app / "Contents/Resources/app/dist-electron/renderer/preload.mjs").unlink()
        self.assertEqual(check.check_app(self.app, MANIFEST), ["missing: renderer/preload.mjs"])

    def test_app_with_other_main_fails(self) -> None:
        (self.app / "Contents/Resources/app/package.json").write_text(json.dumps({"main": "main.js"}))
        problems = check.check_app(self.app, MANIFEST)
        self.assertEqual(len(problems), 1)
        self.assertIn("main is 'main.js'", problems[0])


class SourceScanTests(unittest.TestCase):
    def test_every_dirname_path_of_the_main_process_is_listed(self) -> None:
        self.assertEqual(check.unlisted_dirname_joins(MAIN_SOURCES, MANIFEST), [])

    def test_every_listed_file_is_loaded_by_the_main_process(self) -> None:
        # A stale entry would make the check demand a file nothing loads.
        loaded = set(check.dirname_join_arguments(MAIN_SOURCES))
        stale = [rel for rel in MANIFEST.files if rel != "index.js" and f"'{rel}'" not in loaded]
        self.assertEqual(stale, [])

    def test_unlisted_path_is_reported(self) -> None:
        # The browser-automation shell's former preload path, which pointed
        # outside dist-electron once bundled into index.js.
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp) / "automation-shell.ts"
            source.write_text("const p = join(__dirname, '../renderer/preload.mjs');\n")
            self.assertEqual(
                check.unlisted_dirname_joins(Path(tmp), MANIFEST),
                ["automation-shell.ts: join(__dirname, '../renderer/preload.mjs') is not in the manifest"],
            )

    def test_multiline_and_double_quoted_arguments_are_normalised(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "a.ts").write_text('join(\n  __dirname,\n  "renderer/preload.mjs",\n)\n')
            self.assertEqual(
                check.dirname_join_arguments(Path(tmp)), {"'renderer/preload.mjs'": ["a.ts"]}
            )


if __name__ == "__main__":
    unittest.main()
