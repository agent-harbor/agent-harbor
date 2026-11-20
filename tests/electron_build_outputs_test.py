#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Every Electron release must carry the preloads and renderers its windows load.

Release dry run 41948982353 found the failure this pins down. A second preload
input made `vite build` fail, and `build:dev` hid that behind `|| true`, so the
macOS and Windows recipes would have packaged an app with no preload at all,
while the Linux recipes ran a bare `yarn vite build` that never built the
onboarding and Health renderers.

Nothing here is mocked. `real_build_produces_every_output` runs the real
`yarn build:dev`; the other cases run the real check and the real electron-builder
hook against small directories standing in for a build, because missing outputs
are the input under test and a real build cannot produce them on demand.

`--contract-only` skips the real build, for CI jobs with no JS dependencies
installed (`electron-tests.yml` runs the real build itself).
"""

from __future__ import annotations

import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import traceback


ROOT = Path(__file__).resolve().parents[1]
APP = ROOT / "electron-app"
CHECK = APP / "scripts/check-build-outputs.mjs"
HOOK = APP / "build-resources/beforePack.cjs"
AH_LIB_CHECK = APP / "scripts/check-ah-lib-runtime.mjs"
# Modules beforePack.cjs requires beside itself.
HOOK_HELPERS = (APP / "build-resources/appimage-toolset.cjs",)
RELEASE_WORKFLOW = ROOT / ".github/workflows/release.yml"
# The release recipes that are a thin call into a script; the build step is there.
RECIPE_SCRIPTS = {"build-macos-electron-app": ROOT / "scripts/build-macos-electron-app.sh"}


def run(command, *, cwd=ROOT, expected=0):
    result = subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600)
    if expected is not None and result.returncode != expected:
        raise AssertionError(
            f"{command} exited {result.returncode}, expected {expected}\n{result.stdout}\n{result.stderr}"
        )
    return result


def expected_outputs():
    """The check's own list, read through Node so the test cannot restate it."""
    return json.loads(run(["node", str(CHECK), "--list"]).stdout)


def populate(dist, outputs):
    for output in outputs:
        path = dist / output
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("built\n")


def real_build_produces_every_output():
    dist = APP / "dist-electron"
    # Generated and git-ignored. Removed so an output left by an earlier build
    # cannot stand in for one this build failed to produce.
    shutil.rmtree(dist, ignore_errors=True)
    run(["yarn", "build:dev"], cwd=APP)
    for output in expected_outputs():
        assert (dist / output).is_file(), f"build:dev did not produce {output}"
    # Each preload carries its own bridge and stays one self-contained file: a
    # sandboxed renderer cannot load a shared chunk.
    bridges = {"renderer/preload.mjs": "agentHarborConfig", "renderer/health-preload.mjs": "agentHarborHealth"}
    for preload, bridge in bridges.items():
        text = (dist / preload).read_text()
        assert bridge in text, f"{preload} does not expose {bridge}"
        assert not re.search(r"""require\(["']\.""", text), f"{preload} requires a relative chunk"


def check_refuses_each_missing_output():
    outputs = expected_outputs()
    assert outputs, "the check expects nothing"
    with tempfile.TemporaryDirectory() as temporary:
        dist = Path(temporary) / "dist-electron"
        populate(dist, outputs)
        run(["node", str(CHECK), str(dist)])
        for output in outputs:
            (dist / output).unlink()
            refused = run(["node", str(CHECK), str(dist)], expected=1)
            assert output in refused.stderr, f"refusal does not name {output}"
            (dist / output).write_text("")
            run(["node", str(CHECK), str(dist)], expected=1)
            (dist / output).write_text("built\n")


def before_pack_hook_refuses_incomplete_build():
    config = (APP / "electron-builder.yml").read_text()
    assert re.search(r"^beforePack: \./build-resources/beforePack\.cjs$", config, re.MULTILINE), (
        "electron-builder.yml does not run the beforePack check"
    )
    outputs = expected_outputs()
    with tempfile.TemporaryDirectory() as temporary:
        # The hook resolves dist-electron beside itself and the repository
        # (ah-lib/, target/) above electron-app/, so run a copy of the real
        # files in the same layout: the hook, the helpers it requires and the
        # checks it runs.
        repo = Path(temporary)
        app = repo / "electron-app"
        for source in (HOOK, CHECK, AH_LIB_CHECK, *HOOK_HELPERS):
            destination = app / source.relative_to(APP)
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(source, destination)
        # A darwin context: the Linux-only AppImage toolset check is not under test here.
        call = (
            f"require({json.dumps(str(app / HOOK.relative_to(APP)))})"
            ".default({electronPlatformName: 'darwin'})"
            ".catch(e => { console.error(e.message); process.exit(1); })"
        )
        populate(app / "dist-electron", outputs)
        # What `just stage-ah-lib-runtime` leaves: compiled ah-lib and the staged packages.
        workflow = repo / "ah-lib/dist/workflows/implement.js"
        workflow.parent.mkdir(parents=True)
        workflow.write_text("require('@agent-harbor/workflow-sdk');\n")
        staged = repo / "target/ah-lib-runtime"
        sdk = staged / "node_modules/@agent-harbor/workflow-sdk/package.json"
        sdk.parent.mkdir(parents=True)
        sdk.write_text("{}\n")
        (staged / "manifest.json").write_text(json.dumps({"packages": ["@agent-harbor/workflow-sdk"]}))
        run(["node", "-e", call])
        sdk.unlink()
        refused = run(["node", "-e", call], expected=1)
        assert "@agent-harbor/workflow-sdk/package.json" in refused.stderr, refused.stderr
        sdk.write_text("{}\n")
        (app / "dist-electron/renderer/health-preload.mjs").unlink()
        refused = run(["node", "-e", call], expected=1)
        assert "renderer/health-preload.mjs" in refused.stderr, refused.stderr


def expected_outputs_cover_what_the_main_process_loads():
    """A new window's preload or page must be added to the check's list."""
    loaded = set()
    for source in (APP / "src/main").rglob("*.ts"):
        if "__tests__" in source.parts:
            continue
        for path in re.findall(r"""join\(__dirname,\s*'((?:\.\./)*renderer/[^']+)'\)""", source.read_text()):
            loaded.add(path.removeprefix("../"))
    assert {"renderer/preload.mjs", "renderer/health-preload.mjs"} <= loaded, f"source scan found only {loaded}"
    missing = loaded - set(expected_outputs())
    assert not missing, f"the main process loads outputs the check does not expect: {sorted(missing)}"


def build_scripts_do_not_mask_failure():
    scripts = json.loads((APP / "package.json").read_text())["scripts"]
    for name, command in scripts.items():
        if "build" in name or "vite build" in command:
            assert not re.search(r"\|\|\s*(true|:)|;\s*true", command), f"{name} ignores a failure: {command}"
    # `build:dev` and `build` must share one definition of a complete build.
    for name in ("build", "build:dev"):
        assert "yarn run build:electron" in scripts[name], f"{name} does not run build:electron"
    complete = scripts["build:electron"]
    for step in ("vite build &&", "--config vite.onboarding.config.ts", "--config vite.health.config.ts",
                 "check-build-outputs.mjs"):
        assert step in complete, f"build:electron lost {step}"


def justfile_recipe(text, name):
    match = re.search(rf"^{re.escape(name)}(?: [^:\n]*)?:.*\n((?:[ \t]+.*\n|\n)*)", text, re.MULTILINE)
    assert match, f"Justfile has no recipe {name}"
    return match.group(1)


def release_recipes_run_the_complete_build():
    workflow = RELEASE_WORKFLOW.read_text()
    justfile = (ROOT / "Justfile").read_text()
    recipes = sorted(set(re.findall(r"just (build-electron-[\w-]+|build-macos-electron-app)\b", workflow)))
    # Every Electron release target must be seen, or the loop below proves little.
    assert {"build-electron-linux-x64", "build-electron-linux-arm64", "build-electron-windows-x64",
            "build-electron-windows-arm64", "build-macos-electron-app"} <= set(recipes), recipes
    for recipe in recipes:
        body = RECIPE_SCRIPTS[recipe].read_text() if recipe in RECIPE_SCRIPTS else justfile_recipe(justfile, recipe)
        assert "yarn vite build" not in body, f"{recipe} runs a partial build"
        build = body.find("yarn build:dev")
        package = body.find("yarn electron-builder")
        assert 0 <= build < package, f"{recipe} does not run `yarn build:dev` before electron-builder"


def main():
    cases = [check_refuses_each_missing_output, before_pack_hook_refuses_incomplete_build,
             expected_outputs_cover_what_the_main_process_loads, build_scripts_do_not_mask_failure,
             release_recipes_run_the_complete_build]
    if "--contract-only" not in sys.argv[1:]:
        cases.insert(0, real_build_produces_every_output)
    failed = 0
    for case in cases:
        try:
            case()
        except Exception:
            failed += 1
            traceback.print_exc()
            print(f"FAIL {case.__name__}")
        else:
            print(f"PASS {case.__name__}")
    print(f"Electron build outputs {'FAILED' if failed else 'passed'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
