#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Behaviour of scripts/stage-ah-lib-runtime.py, and its packaging wiring.

`ah exec` runs `node <ah-lib>/dist/workflows/<name>.js`, and those scripts
`require()` the SDK packages (`@agent-harbor/workflow-sdk`, ...). In a
checkout Node finds them in the workspace's node_modules; an installed app
has none. So the stage script copies the runtime closure into a
node_modules tree that the Electron bundles ship as `ah-lib/node_modules`.

The unit tests run the real script over small repositories built here: a
workspace package linked from node_modules the way yarn links it, a registry
package with a nested dependency, and the failure cases (an unbuilt
workspace package, a dependency that is not installed, two versions of one
name). The integration test stages the real repository's closure beside a
copy of the compiled ah-lib/dist in a scratch directory with no
node_modules above it, and runs the `implement` workflow's `--help` with
the dev shell's Node.js, which is how the DMG failed (`Cannot find module
'@agent-harbor/workflow-sdk'`). It needs `just build-loop-driver` first;
`just test-stage-ah-lib-runtime` depends on it. The wiring tests read
electron-builder.yml, the beforePack hook and the Justfile as text.

Nothing is mocked: files, symlinks and the Node.js process are real.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "stage-ah-lib-runtime.py"


def write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def package(path: Path, name: str, dependencies: dict[str, str] | None = None, **extra) -> None:
    write(
        path / "package.json",
        json.dumps({"name": name, "version": "1.0.0", "dependencies": dependencies or {}, **extra}),
    )


def stage(repo: Path, dest: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-I", str(SCRIPT), "--repo", str(repo), "--dest", str(dest)],
        capture_output=True,
        text=True,
        check=False,
    )


class Repo:
    """A repository shaped like this one: ah-lib/dist, a yarn-linked
    workspace package and registry packages in node_modules."""

    def __init__(self, root: Path):
        self.root = root
        write(
            root / "ah-lib/dist/workflows/flow.js",
            '"use strict";\n'
            'const fs = require("fs");\n'
            'const sdk = require("@scope/wf");\n'
            'const local = require("./local");\n'
            "// require(\"commented-out\") is still a reference; it must resolve too\n",
        )
        write(root / "ah-lib/dist/workflows/local.js", "module.exports = {};\n")
        write(root / "ah-lib/dist/workflows/implement.js", 'require("@scope/wf");\n')
        write(root / "ah-lib/dist/loops/loop.mjs", 'import { x } from "@scope/wf/sub";\nimport("node:path");\n')
        write(root / "ah-lib/dist/workflows/commented-out.txt", "")
        # Workspace package: built dist plus sources that must not ship.
        wf = root / "packages/wf"
        package(wf, "@scope/wf", {"dep": "^1.0.0"}, files=["dist", "src"])
        write(wf / "dist/index.js", "export {};\n")
        write(wf / "src/index.ts", "export {};\n")
        write(wf / "tests/t.ts", "\n")
        (root / "node_modules/@scope").mkdir(parents=True)
        os.symlink("../../packages/wf", root / "node_modules/@scope/wf")
        # Registry package with a nested dependency only it resolves.
        dep = root / "node_modules/dep"
        package(dep, "dep", {"sub": "^2.0.0"})
        write(dep / "index.js", "module.exports = require('sub');\n")
        package(dep / "node_modules/sub", "sub")
        write(dep / "node_modules/sub/index.js", "module.exports = 2;\n")
        # The commented reference resolves to a real package too.
        package(root / "node_modules/commented-out", "commented-out")


class StageTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="stage-ah-lib-runtime-"))
        self.addCleanup(shutil.rmtree, self.tmp)
        self.repo = Repo(self.tmp / "repo")
        self.dest = self.tmp / "out"

    def run_stage(self) -> subprocess.CompletedProcess[str]:
        return stage(self.repo.root, self.dest)

    def test_stages_the_closure(self) -> None:
        result = self.run_stage()
        self.assertEqual(result.returncode, 0, result.stderr)
        modules = self.dest / "node_modules"
        # The workspace package ships its manifest and build output only.
        self.assertTrue((modules / "@scope/wf/dist/index.js").is_file())
        self.assertTrue((modules / "@scope/wf/package.json").is_file())
        self.assertFalse((modules / "@scope/wf/src").exists())
        self.assertFalse((modules / "@scope/wf/tests").exists())
        self.assertFalse((modules / "@scope/wf").is_symlink(), "staged a link into the checkout")
        # Registry packages are copied whole; nested ones are hoisted.
        self.assertTrue((modules / "dep/index.js").is_file())
        self.assertFalse((modules / "dep/node_modules").exists())
        self.assertTrue((modules / "sub/index.js").is_file())
        self.assertTrue((modules / "commented-out/package.json").is_file())
        manifest = json.loads((self.dest / "manifest.json").read_text())
        self.assertEqual(
            sorted(manifest["packages"]), ["@scope/wf", "commented-out", "dep", "sub"]
        )

    def test_restaging_replaces_the_previous_tree(self) -> None:
        self.assertEqual(self.run_stage().returncode, 0)
        write(self.dest / "node_modules/stale/package.json", "{}")
        self.assertEqual(self.run_stage().returncode, 0)
        self.assertFalse((self.dest / "node_modules/stale").exists())

    def test_an_unbuilt_workspace_package_is_refused(self) -> None:
        shutil.rmtree(self.repo.root / "packages/wf/dist")
        result = self.run_stage()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("@scope/wf", result.stderr)
        self.assertIn("build-loop-driver", result.stderr)

    def test_a_missing_dependency_is_refused(self) -> None:
        shutil.rmtree(self.repo.root / "node_modules/dep/node_modules/sub")
        result = self.run_stage()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("'sub'", result.stderr)
        self.assertFalse((self.dest / "manifest.json").exists(), "a failed stage left a manifest")

    def test_two_versions_of_one_name_are_refused(self) -> None:
        # A second `sub`, at the top level, differs from dep's nested one.
        package(self.repo.root / "node_modules/sub", "sub")
        package(self.repo.root / "packages/wf", "@scope/wf", {"dep": "^1.0.0", "sub": "^1"}, files=["dist"])
        result = self.run_stage()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("two copies of 'sub'", result.stderr)

    def test_an_unbuilt_ah_lib_is_refused(self) -> None:
        shutil.rmtree(self.repo.root / "ah-lib/dist")
        result = self.run_stage()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("ah-lib/dist", result.stderr)


class RealWorkflowRunsFromAPackagedLayout(unittest.TestCase):
    """The DMG's failure, reproduced without the DMG: ah-lib/dist with only
    the staged node_modules beside it."""

    def test_implement_loads_its_sdk(self) -> None:
        dist = ROOT / "ah-lib/dist/workflows/implement.js"
        self.assertTrue(dist.is_file(), "run `just build-loop-driver` first")
        tmp = Path(tempfile.mkdtemp(prefix="ah-lib-packaged-"))
        self.addCleanup(shutil.rmtree, tmp)
        staged = tmp / "staged"
        result = stage(ROOT, staged)
        self.assertEqual(result.returncode, 0, result.stderr)
        ah_lib = tmp / "Resources/ah-lib"
        shutil.copytree(ROOT / "ah-lib/dist", ah_lib / "dist")
        shutil.copytree(staged / "node_modules", ah_lib / "node_modules", symlinks=True)
        env = {k: v for k, v in os.environ.items() if k != "NODE_PATH"}
        run = subprocess.run(
            ["node", str(ah_lib / "dist/workflows/implement.js"), "--help"],
            cwd=tmp,
            env=env,
            capture_output=True,
            text=True,
            check=False,
            timeout=120,
        )
        output = run.stdout + run.stderr
        self.assertNotIn("Cannot find module", output)
        self.assertEqual(run.returncode, 0, output)
        self.assertIn("--file", output)
        # No link may point back into the checkout.
        links = [p for p in (ah_lib / "node_modules").rglob("*") if p.is_symlink()]
        self.assertEqual(links, [])


class PackagingWiring(unittest.TestCase):
    def test_every_electron_bundle_ships_the_staged_tree(self) -> None:
        builder = (ROOT / "electron-app/electron-builder.yml").read_text()
        entry = "    - from: ../target/ah-lib-runtime/node_modules\n      to: ah-lib/node_modules\n"
        self.assertEqual(builder.count(entry), builder.count("    - from: ../ah-lib\n      to: ah-lib\n"))
        self.assertEqual(builder.count(entry), 3, "mac, win and linux each ship ah-lib")

    def test_before_pack_refuses_a_build_without_it(self) -> None:
        hook = (ROOT / "electron-app/build-resources/beforePack.cjs").read_text()
        self.assertIn("check-ah-lib-runtime", hook)
        check = ROOT / "electron-app/scripts/check-ah-lib-runtime.mjs"
        tmp = Path(tempfile.mkdtemp(prefix="check-ah-lib-runtime-"))
        self.addCleanup(shutil.rmtree, tmp)
        missing = subprocess.run(
            ["node", str(check), str(tmp)], capture_output=True, text=True, check=False
        )
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("stage-ah-lib-runtime", missing.stderr)
        repo = Repo(tmp / "repo")
        self.assertEqual(stage(repo.root, repo.root / "target/ah-lib-runtime").returncode, 0)
        present = subprocess.run(
            ["node", str(check), str(repo.root)], capture_output=True, text=True, check=False
        )
        self.assertEqual(present.returncode, 0, present.stderr)

    def test_electron_recipes_stage_first(self) -> None:
        justfile = (ROOT / "Justfile").read_text()
        recipes = [
            line.split(":", 1)
            for line in justfile.splitlines()
            if line.startswith("build-electron-") and ":" in line and not line.startswith(" ")
        ]
        self.assertTrue(recipes)
        for name, deps in recipes:
            if "electron-build-webui" in deps.split():
                self.assertIn("stage-ah-lib-runtime", deps.split(), f"{name} does not stage ah-lib's runtime")


if __name__ == "__main__":
    unittest.main(verbosity=2)
