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

Release dry run 44756029326 found a second gap of the same kind: its macOS
job (`build-macos`, job "Build macOS app") stopped in beforePack because
`build-macos-electron-app` never ran `stage-ah-lib-runtime`, which every
`build-electron-*` recipe depends on. `release_recipes_stage_the_ah_lib_runtime`
pins that each release entry point stages ah-lib's runtime before it packages.

The same dry run's Windows x64 job (`build-electron-windows-x64`, which runs
`electron-builder --win --x64`) built an arm64 app and MSI as well, with every
aarch64 CLI binary missing, and then failed on "Lock file is already being
held" when the two architecture builds collided (issue 2026-11-12, "The
Windows x64 release job also builds and publishes arm64 installers").
`windows_recipes_build_only_their_own_arch` pins that each Windows recipe
builds only the architecture whose CLI it depends on. It resolves the
architectures from `electron-builder.yml` and the recipe's arguments with a
model of electron-builder's own resolution, because running electron-builder
for a Windows target on the Linux lint job would download a win32 Electron and
needs the JS dependencies that job does not install. Where those dependencies
are installed, `windows_target_model_matches_electron_builder` checks the
model against electron-builder's real functions on the real config.

Every release target reports `<version> (<revision>)` (specs/Packaging.md
§ "Version and revision stamp", BPP-M2w (b) and (c2)). Before it, only the two
Linux recipes ran `yarn generate-build-info`, which rewrote the tracked
`src/main/build-info.ts`, so the macOS and Windows apps reported
`0.0.0-dev (unknown)` (issue 2026-11-05). `release_targets_package_the_revision`
pins the replacement: the revision is written into the packaged app's
`package.json` (`agentHarbor.revision`) by the beforePack hook, through
electron-builder's `extraMetadata`, and by `nix/macos-app.nix`; no recipe
rewrites a tracked file. It runs the real hook against the same small layout
as `before_pack_hook_refuses_incomplete_build`.

`--contract-only` skips the real build, for CI jobs with no JS dependencies
installed (`electron-tests.yml` runs the real build itself).
"""

from __future__ import annotations

import json
import os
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
HOOK_HELPERS = (APP / "build-resources/appimage-toolset.cjs", APP / "build-resources/source-revision.cjs")
RELEASE_WORKFLOW = ROOT / ".github/workflows/release.yml"
# The release recipes that are a thin call into a script; the build step is there.
RECIPE_SCRIPTS = {"build-macos-electron-app": ROOT / "scripts/build-macos-electron-app.sh"}
BUILDER_CONFIG = APP / "electron-builder.yml"
# Every Windows packaging recipe, and the architecture each one builds the CLI
# for (its `build-cli-windows-<arch>` dependency).
# Windows ships the MSI only (MSI1 (b), Zahary Karadjov, 2026-11-25), so no
# recipe builds an NSIS installer.
WINDOWS_RECIPES = ("build-electron-windows-x64", "build-electron-windows-arm64",
                   "build-electron-windows-msi", "build-electron-windows-msi-arm64")
# The electron-builder release whose target resolution `windows_targets`
# models. A different pin must re-read the code cited there.
MODELLED_ELECTRON_BUILDER = "26.18.1"


# A source revision for the hook copies, which are not a git checkout.
REVISION = "0123456789abcdef0123456789abcdef01234567"
REVISION_ENV = {"AH_SOURCE_REVISION": REVISION}


def run(command, *, cwd=ROOT, expected=0, env=None):
    full_env = None if env is None else {**os.environ, **env}
    result = subprocess.run(command, cwd=cwd, text=True, capture_output=True, timeout=600, env=full_env)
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
            ".default({electronPlatformName: 'darwin', packager: {config: {}}})"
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
        run(["node", "-e", call], env=REVISION_ENV)
        sdk.unlink()
        refused = run(["node", "-e", call], expected=1, env=REVISION_ENV)
        assert "@agent-harbor/workflow-sdk/package.json" in refused.stderr, refused.stderr
        sdk.write_text("{}\n")
        (app / "dist-electron/renderer/health-preload.mjs").unlink()
        refused = run(["node", "-e", call], expected=1, env=REVISION_ENV)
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


def justfile_dependencies(text, name):
    """The names of the recipes `name` depends on, from its header line.

    Just runs a recipe's dependencies before its body, so a dependency runs
    before anything the body (or a script the body calls) does. A dependency
    with arguments is written `(dep arg)`; only its name matters here.
    """
    match = re.search(rf"^{re.escape(name)}(?: [^:\n]*)?:(?!=)(.*)$", text, re.MULTILINE)
    assert match, f"Justfile has no recipe {name}"
    return set(re.findall(r"[A-Za-z_][\w-]*", match.group(1).split("#", 1)[0]))


def release_recipes():
    """The Electron packaging recipes release.yml calls, all of them."""
    workflow = RELEASE_WORKFLOW.read_text()
    recipes = sorted(set(re.findall(r"just (build-electron-[\w-]+|build-macos-electron-app)\b", workflow)))
    # Every Electron release target must be seen, or a loop over them proves little.
    assert {"build-electron-linux-x64", "build-electron-linux-arm64", "build-electron-windows-x64",
            "build-electron-windows-arm64", "build-macos-electron-app"} <= set(recipes), recipes
    return recipes


def release_recipe_body(justfile, recipe):
    return RECIPE_SCRIPTS[recipe].read_text() if recipe in RECIPE_SCRIPTS else justfile_recipe(justfile, recipe)


def release_recipes_run_the_complete_build():
    justfile = (ROOT / "Justfile").read_text()
    for recipe in release_recipes():
        body = release_recipe_body(justfile, recipe)
        assert "yarn vite build" not in body, f"{recipe} runs a partial build"
        build = body.find("yarn build:dev")
        package = body.find("yarn electron-builder")
        assert 0 <= build < package, f"{recipe} does not run `yarn build:dev` before electron-builder"


def release_recipes_stage_the_ah_lib_runtime():
    """Each release entry point stages ah-lib's runtime before electron-builder.

    beforePack.cjs refuses to package without it (check-ah-lib-runtime.mjs),
    so a release recipe that skips `stage-ah-lib-runtime` fails late, on the
    release runner, after its CLI builds. Staging counts as a dependency of
    the recipe or as a `just stage-ah-lib-runtime` in its body (or the script
    it calls) before the first `yarn electron-builder`.
    """
    justfile = (ROOT / "Justfile").read_text()
    for recipe in release_recipes():
        if "stage-ah-lib-runtime" in justfile_dependencies(justfile, recipe):
            continue
        body = release_recipe_body(justfile, recipe)
        stage = body.find("just stage-ah-lib-runtime")
        package = body.find("yarn electron-builder")
        assert package >= 0, f"{recipe} runs no electron-builder"
        assert 0 <= stage < package, (
            f"{recipe} packages the Electron app without staging ah-lib's runtime: "
            "make it depend on stage-ah-lib-runtime"
        )


def config_windows_targets():
    """`win.target` of electron-builder.yml, as [(name, [arch, ...] or None)].

    A minimal reader for the one block this needs: the lint job has no YAML
    library. It accepts the forms electron-builder documents for a target
    (https://www.electron.build/configuration/win, `target`): a bare name, a
    `name:arch` string, and a `{target, arch}` mapping whose arch is a scalar,
    a flow list or a block list.
    """
    lines = BUILDER_CONFIG.read_text().splitlines()
    start = lines.index("win:")
    block = []
    for line in lines[start + 1:]:
        if line and not line[0].isspace() and not line.startswith("#"):
            break
        block.append(line)
    entries, inside, arch_list = [], False, None
    for line in block:
        stripped = line.split(" #", 1)[0].rstrip()
        if not stripped.strip() or stripped.strip().startswith("#"):
            continue
        indent = len(stripped) - len(stripped.lstrip())
        text = stripped.strip()
        if indent == 2:
            inside = text == "target:"
            assert not text.startswith("target:") or inside, f"win.target is not a list: {text}"
            continue
        if not inside:
            continue
        if indent == 4 and text.startswith("- "):
            item = text[2:].strip()
            if item.startswith("target:"):
                entries.append([item.split(":", 1)[1].strip(), None])
            else:
                name, _, arch = item.partition(":")
                entries.append([name, [arch] if arch else None])
            arch_list = None
        elif indent == 6 and text.startswith("arch:"):
            value = text.split(":", 1)[1].strip()
            if value.startswith("["):
                entries[-1][1] = [a.strip() for a in value.strip("[]").split(",") if a.strip()]
            elif value:
                entries[-1][1] = [value]
            else:
                entries[-1][1] = arch_list = []
        elif indent == 8 and text.startswith("- ") and arch_list is not None:
            arch_list.append(text[2:].strip())
        else:
            raise AssertionError(f"win.target has a form this reader does not know: {line!r}")
    assert entries, "electron-builder.yml has no win.target"
    return [(name, archs) for name, archs in entries]


def recipe_builder_args(justfile, recipe):
    """The arguments after `yarn electron-builder` in `recipe`'s body."""
    body = justfile_recipe(justfile, recipe)
    calls = re.findall(r"yarn electron-builder ([^\n]*)", body)
    assert len(calls) == 1, f"{recipe} runs electron-builder {len(calls)} times"
    return calls[0].split()


def windows_targets(args, config_targets, host_arch="x64"):
    """{arch: {target, ...}} electron-builder 26.18.1 builds for `--win` `args`.

    Models electron-builder/out/builder.js `normalizeOptions` (the CLI's arch
    flags and `--win` target names) and app-builder-lib/out/targets/
    targetFactory.js `computeArchToTargetNamesMap`. The second is the
    precedence that matters: when the command line names a target, its names
    and arch flags are used as given; when it names none, every `win.target`
    entry that lists its own `arch` is built for exactly those archs, and the
    command line's arch flags apply only to entries that list none. So an
    `arch` list in the config overrides `--x64` (https://www.electron.build/cli
    names the flags; https://www.electron.build/configuration/win the target
    form).
    """
    flags = [a for a in ("x64", "armv7l", "arm64", "ia32", "universal") if f"--{a}" in args]
    assert "--win" in args, f"not a Windows build: {args}"
    names = []
    for token in args[args.index("--win") + 1:]:
        if token.startswith("-"):
            break
        names.append(token)
    raw = {}
    for name in names:
        name, _, suffix = name.partition(":")
        for arch in [suffix] if suffix else (flags or [host_arch]):
            raw.setdefault(arch, set()).add(name)
    if not names:
        for arch in flags:
            raw[arch] = set()
    if any(raw.values()):
        return raw
    default = list(raw) or [host_arch]
    result = {arch: set(targets) for arch, targets in raw.items()}
    for name, archs in config_targets:
        for arch in archs or default:
            result.setdefault(arch, set()).add(name)
    if not result:
        # electron-builder's own default when nothing names a target.
        result = {arch: {"nsis"} for arch in default}
    return result


def recipe_cli_arch(justfile, recipe):
    built = {dep.rsplit("-", 1)[1] for dep in justfile_dependencies(justfile, recipe)
             if dep.startswith("build-cli-windows-")}
    assert len(built) == 1, f"{recipe} builds the Windows CLI for {sorted(built) or 'no architecture'}"
    return built.pop()


def windows_recipes_build_only_their_own_arch():
    """Each Windows recipe builds installers only for the arch of its CLI.

    Every recipe builds the MSI and nothing else: Windows ships one
    installer (MSI1 (b), Zahary Karadjov, 2026-11-25).
    """
    pin = json.loads((APP / "package.json").read_text())["devDependencies"]["electron-builder"]
    assert pin == MODELLED_ELECTRON_BUILDER, (
        f"electron-builder is pinned at {pin}; re-read its target resolution and update windows_targets"
    )
    justfile = (ROOT / "Justfile").read_text()
    config = config_windows_targets()
    for recipe in WINDOWS_RECIPES:
        arch = recipe_cli_arch(justfile, recipe)
        resolved = windows_targets(recipe_builder_args(justfile, recipe), config)
        expected = {arch: {"msi"}}
        assert resolved == expected, (
            f"{recipe} builds {resolved}, expected {expected}: an `arch` list in win.target "
            "overrides the recipe's arch flag"
        )


def hook_layout(repo):
    """Copy the real beforePack hook, its helpers and checks, and what they check, under `repo`.

    The same layout as `before_pack_hook_refuses_incomplete_build`: a build
    the hook accepts, so the only variable is the source revision.
    """
    app = repo / "electron-app"
    for source in (HOOK, CHECK, AH_LIB_CHECK, *HOOK_HELPERS):
        destination = app / source.relative_to(APP)
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)
    populate(app / "dist-electron", expected_outputs())
    workflow = repo / "ah-lib/dist/workflows/implement.js"
    workflow.parent.mkdir(parents=True)
    workflow.write_text("require('@agent-harbor/workflow-sdk');\n")
    staged = repo / "target/ah-lib-runtime"
    sdk = staged / "node_modules/@agent-harbor/workflow-sdk/package.json"
    sdk.parent.mkdir(parents=True)
    sdk.write_text("{}\n")
    (staged / "manifest.json").write_text(json.dumps({"packages": ["@agent-harbor/workflow-sdk"]}))
    return app / HOOK.relative_to(APP)


def stamped_metadata(hook, env, extra_metadata=None):
    """Run the real hook on a darwin context; return (exit status, extraMetadata after, stderr)."""
    config = {} if extra_metadata is None else {"extraMetadata": extra_metadata}
    call = (
        f"const config = {json.dumps(config)};"
        f"require({json.dumps(str(hook))}).default({{electronPlatformName: 'darwin', packager: {{config}}}})"
        ".then(() => console.log(JSON.stringify(config.extraMetadata ?? null)))"
        ".catch(e => { console.error(e.message); process.exit(1); })"
    )
    clean = {key: value for key, value in os.environ.items() if key != "AH_SOURCE_REVISION"}
    result = subprocess.run(["node", "-e", call], cwd=hook.parent, text=True, capture_output=True, timeout=120,
                            env={**clean, **env})
    metadata = json.loads(result.stdout.strip().splitlines()[-1]) if result.returncode == 0 else None
    return result.returncode, metadata, result.stderr


def release_targets_package_the_revision():
    """Every release target packages the revision; no recipe rewrites a tracked file.

    specs/Packaging.md § "Version and revision stamp". The version is the
    packaged package.json's (`app.getVersion()`); the revision is
    `agentHarbor.revision` in the same file, which beforePack writes through
    electron-builder's extraMetadata for every electron-builder recipe, and
    nix/macos-app.nix through assemble-macos-app.py for the Nix-built app.
    """
    justfile = (ROOT / "Justfile").read_text()
    # No build edits a tracked file to stamp it.
    assert not (APP / "scripts/generate-build-info.mjs").exists(), "generate-build-info.mjs still exists"
    assert not (APP / "src/main/build-info.ts").exists(), "src/main/build-info.ts still exists"
    # electron-app/package.json still lists the dead `generate-build-info`
    # script: removing it changes the WebUI dependency fingerprint, so it goes
    # with the next `just repin-webui-deps`. No recipe may run it.
    for recipe in release_recipes():
        body = release_recipe_body(justfile, recipe)
        assert "generate-build-info" not in body, f"{recipe} still rewrites build-info.ts"
        assert "package.json" not in body or "extraMetadata.version" in body, (
            f"{recipe} touches package.json without stamping through extraMetadata"
        )
    # The macOS script stamps its version into the packaged app, not into
    # electron-app/package.json (it used to rewrite the tracked file).
    macos = RECIPE_SCRIPTS["build-macos-electron-app"].read_text()
    assert "write_text" not in macos and 'package["version"]' not in macos, (
        "build-macos-electron-app.sh rewrites electron-app/package.json"
    )
    assert re.search(r'yarn electron-builder [^\n]*-c\.extraMetadata\.version="\$VERSION"', macos), (
        "build-macos-electron-app.sh does not pass its version as extraMetadata"
    )
    # The Nix-built app stamps the same revision as Info.plist.
    nix = (ROOT / "nix/macos-app.nix").read_text()
    assert "--source-revision ${sourceRevision}" in nix, "nix/macos-app.nix does not stamp the revision"
    assert "generate-build-info" not in nix, "nix/macos-app.nix still refers to generate-build-info"

    with tempfile.TemporaryDirectory() as temporary:
        hook = hook_layout(Path(temporary))
        # The full revision and a 12-character one both stamp the 12-character form,
        # and existing extraMetadata is kept.
        for given in (REVISION, REVISION[:12], REVISION.upper()):
            status, metadata, stderr = stamped_metadata(hook, {"AH_SOURCE_REVISION": given},
                                                        {"version": "0.0.0-dev"})
            assert status == 0, stderr
            assert metadata == {"version": "0.0.0-dev", "agentHarbor": {"revision": REVISION[:12]}}, metadata
        # Neither a value that is not a commit nor no revision at all packages:
        # the copy is not a git checkout, so without the variable git fails.
        for env in ({"AH_SOURCE_REVISION": "unknown"}, {"AH_SOURCE_REVISION": "0123456"},
                    {"AH_SOURCE_REVISION": REVISION + "-dirty"}, {"GIT_DIR": str(Path(temporary) / "no-git")}):
            status, _, stderr = stamped_metadata(hook, env)
            assert status == 1, f"the hook packaged with {env}"
            assert "source revision" in stderr, stderr
    # In the real checkout, with no variable, the hook takes git's HEAD.
    head = run(["git", "rev-parse", "HEAD"]).stdout.strip()
    with tempfile.TemporaryDirectory() as temporary:
        hook = hook_layout(Path(temporary))
        status, metadata, stderr = stamped_metadata(hook, {"AH_SOURCE_REVISION_DIR": str(ROOT)})
        assert status == 0, stderr
        assert metadata == {"agentHarbor": {"revision": head[:12]}}, metadata


def windows_target_model_matches_electron_builder():
    """`windows_targets` agrees with electron-builder's own code, where installed."""
    modules = ROOT / "node_modules"
    if not (modules / "app-builder-lib").is_dir() or not (modules / "js-yaml").is_dir():
        print("SKIP windows_target_model_matches_electron_builder: JS dependencies not installed")
        return
    justfile = (ROOT / "Justfile").read_text()
    config = config_windows_targets()
    script = r"""
const [config, ...args] = process.argv.slice(1);
const yaml = require("js-yaml");
const { normalizeOptions } = require("electron-builder/out/builder");
const { computeArchToTargetNamesMap } = require("app-builder-lib/out/targets/targetFactory");
const { Platform, Arch } = require("app-builder-lib");
const win = yaml.load(require("fs").readFileSync(config, "utf8")).win;
const cli = { win: [] };
for (let i = args.indexOf("--win") + 1; i < args.length && !args[i].startsWith("-"); i++) cli.win.push(args[i]);
for (const a of ["x64", "armv7l", "arm64", "ia32", "universal"]) if (args.includes("--" + a)) cli[a] = true;
const raw = normalizeOptions(cli).targets.get(Platform.WINDOWS);
const result = computeArchToTargetNamesMap(raw, { platformSpecificBuildOptions: win,
  defaultTarget: ["nsis"] /* electron-builder's own default */ }, Platform.WINDOWS);
const out = {};
for (const [arch, names] of result) out[Arch[arch]] = [...new Set(names)].sort();
console.log(JSON.stringify(out));
"""
    for recipe in WINDOWS_RECIPES:
        args = recipe_builder_args(justfile, recipe)
        real = json.loads(run(["node", "-e", script, str(BUILDER_CONFIG), *args], cwd=ROOT).stdout)
        model = {arch: sorted(names) for arch, names in windows_targets(args, config).items()}
        assert real == model, f"{recipe}: electron-builder resolves {real}, the model {model}"


def main():
    cases = [check_refuses_each_missing_output, before_pack_hook_refuses_incomplete_build,
             expected_outputs_cover_what_the_main_process_loads, build_scripts_do_not_mask_failure,
             release_recipes_run_the_complete_build, release_recipes_stage_the_ah_lib_runtime,
             windows_recipes_build_only_their_own_arch, release_targets_package_the_revision]
    if "--contract-only" not in sys.argv[1:]:
        cases.insert(0, real_build_produces_every_output)
        cases.append(windows_target_model_matches_electron_builder)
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
