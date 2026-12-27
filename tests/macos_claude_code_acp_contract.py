#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The macOS app's bundled claude-code-acp runs without Nix, on node on PATH until AHE-M3.

The bundle used to ship `bin/claude-code-acp` from `.#ai-coding-agents`: two
nested Nix shell wrappers that run the store's Node.js on the store's
claude-agent-acp JS tree and point `CLAUDE_CODE_EXECUTABLE` at the store's
`claude`, so it could not start on a Mac without Nix
(issues/2026-11-20-the-macos-app-bundles-a-claude-code-acp-shell-wrapper-that-needs-nix.org).
The operator decided K1 (a) (Zahary Karadjov, 2026-11-23): bundle the
adapter's JS and run it through a launcher relative to the bundle. K1 (a) ran
it on Electron's own Node.js (`ELECTRON_RUN_AS_NODE=1`), which the app's
`RunAsNode` fuse forbids; the target is `ah-node` (K1 (b), AHE-M3), and until
then the launcher runs it on `node` on `PATH`, as on Linux and Windows
(operator, 2026-12-16; specs/Packaging.md PKG-AREQ11 as amended).
specs/Packaging.md "Bundled AI agents" describes the layout this test holds
the pipeline to:

    Contents/Resources/cli/claude-code-acp                    the launcher
    Contents/Resources/cli/claude-code-acp-runtime/launch.mjs the bootstrap
    Contents/Resources/cli/claude-code-acp-runtime/package/   the npm tree
    Contents/Resources/cli/claude-code-acp-runtime/claude     the pinned Claude Code

This contract checks:

1. Statically, that electron-builder.yml ships the runtime directory for both
   macOS triples; that release.yml's "Sign App Bundle" and the fleet signing
   script (scripts/fleet_sign_macos.py) give the bundled `claude` its own
   entitlements file, and that file carries exactly the entitlements
   upstream signs Claude Code with; that release.yml runs
   scripts/check-macos-claude-code-acp.sh on the signed app before the DMG,
   and the fleet script runs it in its verification; that the fleet bundle
   requires the runtime; and that `build-ai-agents-darwin` runs
   fix-macos-nix-refs.sh over the bundled `claude`. Each is re-run on a
   mutated copy that must be rejected.
2. Against a fixture `ai-coding-agents` output with the real shapes (the
   alias symlink, the CLAUDE_CODE_EXECUTABLE wrapper, upstream's node
   wrapper, the npm tree with store shebangs, `.bin` links and the SDK's
   per-platform native `claude`, and the pinned claude-code's
   `makeBinaryWrapper` beside its `.claude-wrapped`), that the staging
   script writes the layout above with the executable the wrapper names, no
   store path, no `.bin` and no second `claude`, and that it refuses each
   broken shape.
3. That the staged launcher, run from a fixture app bundle under `env -i`,
   runs the adapter on the `node` on `PATH` and never on the app's
   executable (which, in the fixture, refuses to start as anything but the
   GUI app, as the fused Electron does), loads the tree, sets
   `CLAUDE_CODE_EXECUTABLE` to the bundled `claude` (overriding the caller's,
   as the Nix wrapper's `--set` does), leaves no `ELECTRON_RUN_AS_NODE` for
   the adapter, forwards its arguments, works through a symlink, fails
   outside an app bundle, and with no `node` on `PATH` exits 127 with a
   message that names the fix. The release check script passes on that app,
   whose `RunAsNode` fuse is disabled as electron-builder's afterPack flips
   it (build-resources/fuses.config.cjs), and fails without the bundled
   `claude`, with a wrong Claude Code version, and with a launcher that does
   not fail cleanly without `node`. It reads the fuse wire before it starts
   anything and fails at once, naming the fuse, when `RunAsNode` is enabled
   or the wire cannot be read: the guard that keeps the fuse from quietly
   coming back. A `node` that is killed makes it name the signal and the
   processes it had started. Its per-command bound covers a first launch of
   a freshly signed executable (up to 46 s observed) with margin.
4. With `--stage-host`, the same on the real flake: it builds this host's
   `ai-coding-agents`, stages it, and runs the real adapter through the
   launcher with the host's Node.js on `PATH`: `--version`
   prints the adapter's version, an ACP `initialize` request is answered,
   `--cli --help` reaches the pinned Claude Code through the adapter, and
   the staged `claude --version` runs.

Why fixtures and stand-ins (mocks must be justified): this runs on Linux CI,
where neither a macOS app nor Electron's macOS executable exists. The fixture
output models broken shapes the real flake must not produce; the fixture app's
executable is a shell script that only ever "starts the GUI app" (exits 97),
standing in for the fused Electron, which ignores `ELECTRON_RUN_AS_NODE`
(https://www.electronjs.org/docs/latest/tutorial/fuses#runasnode), so a
launcher that ran it would fail;
and in (3) the bundled `claude` is replaced, after the staged bytes were
checked, by a script that prints its version, because a fixture cannot hold
a real Claude Code. The staging script, the launcher, the bootstrap and the
check script are the real ones, run as processes on the real filesystem. The
signed app itself is checked on macOS by the release job's step and the fleet
verification, which run the same check script.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import importlib.util

import yaml

ROOT = Path(__file__).resolve().parents[1]
STAGE_SCRIPT = "scripts/stage-macos-ai-agents.sh"
CHECK_SCRIPT = "scripts/check-macos-claude-code-acp.sh"
FLEET_SCRIPT = "scripts/fleet_sign_macos.py"
DARWIN_TRIPLES = ("aarch64-apple-darwin", "x86_64-apple-darwin")
LAUNCHER = "claude-code-acp"
RUNTIME = "claude-code-acp-runtime"
CLAUDE_REL = f"Contents/Resources/cli/{RUNTIME}/claude"
CLAUDE_ENTITLEMENTS = "electron-app/build-resources/entitlements.mac.claude-code.plist"
# The entitlements Anthropic signs the darwin-arm64 Claude Code 2.1.322 with
# (read from the code signature of
# https://downloads.claude.ai/claude-code-releases/2.1.322/darwin-arm64/claude,
# sha256 a9d23794..., on 2026-11-23). Re-signing inside our app replaces
# Anthropic's signature, so the bundle must grant the same set: Bun's
# JavaScriptCore needs the JIT pair, and the others keep plugins, voice input
# and AppleScript automation working as upstream ships them.
UPSTREAM_CLAUDE_ENTITLEMENTS = {
    "com.apple.security.cs.allow-jit",
    "com.apple.security.cs.allow-unsigned-executable-memory",
    "com.apple.security.cs.disable-library-validation",
    "com.apple.security.device.audio-input",
    "com.apple.security.automation.apple-events",
}
SCOPED_ENTITLEMENTS = f'--entitlements-xml-file "{CLAUDE_REL}:{CLAUDE_ENTITLEMENTS}"'
HASHED_STORE = rb"/[0-9a-df-np-sv-z]{32}-"
# @electron/fuses V1: the sentinel, the wire version, the wire length, then
# one byte per fuse ('0' disabled, '1' enabled); RunAsNode is fuse 0. On macOS
# the wire is in the framework, not in Contents/MacOS.
# <https://github.com/electron/fuses/blob/main/src/constants.ts>,
# <https://github.com/electron/fuses/blob/main/src/index.ts> (pathToFuseFile)
FUSE_SENTINEL = b"dL7pKGdnNz796PbbjQWNKmHXBZaB9tsX"
FUSE_FILE = "Contents/Frameworks/Electron Framework.framework/Electron Framework"
# The slowest first launch of a freshly signed, not yet notarized executable
# measured on the macOS release runners (runs 45043650560, 45140727924 and
# 45219458527: 46 s, 35 s and 36 s; issues/2026-11-22-*notar*). The check's
# default per-command bound must leave at least twice that.
SLOWEST_FIRST_LAUNCH_SECS = 46


# --- 1. static wiring --------------------------------------------------------


def justfile_recipe(justfile: str, name: str) -> str | None:
    match = re.search(rf"^{re.escape(name)}:[^\n]*\n((?:[ \t]+[^\n]*\n|\n)*)", justfile, re.MULTILINE)
    return match.group(1) if match else None


def macos_steps(workflow: dict) -> list[dict]:
    return ((workflow.get("jobs") or {}).get("build-macos") or {}).get("steps") or []


def step_index(steps: list[dict], name: str) -> int | None:
    for index, step in enumerate(steps):
        if step.get("name") == name:
            return index
    return None


def load_fleet(source: str):
    spec = importlib.util.spec_from_loader("fleet_sign_macos_under_test", loader=None)
    module = importlib.util.module_from_spec(spec)
    module.__file__ = str(ROOT / FLEET_SCRIPT)
    # dataclasses resolve the module through sys.modules while the class body runs.
    sys.modules[spec.name] = module
    try:
        exec(compile(source, str(ROOT / FLEET_SCRIPT), "exec"), module.__dict__)
    finally:
        sys.modules.pop(spec.name, None)
    return module


def static_violations(builder: dict, workflow: dict, justfile: str, fleet_source: str, entitlements: bytes) -> list[str]:
    found: list[str] = []
    resources = (builder.get("mac") or {}).get("extraResources") or []
    for triple in DARWIN_TRIPLES:
        for name in (LAUNCHER, RUNTIME):
            entry = {"from": f"../target/{triple}/release/{name}", "to": f"cli/{name}"}
            if not any(isinstance(r, dict) and all(r.get(k) == v for k, v in entry.items()) for r in resources):
                found.append(f"electron-builder.yml: mac.extraResources does not ship {entry['from']} as {entry['to']}")

    try:
        granted = plistlib.loads(entitlements)
    except Exception as error:  # noqa: BLE001 - any parse failure is the finding
        found.append(f"{CLAUDE_ENTITLEMENTS} is not a property list: {error}")
        granted = {}
    keys = {k for k, v in granted.items() if v is True}
    if keys != UPSTREAM_CLAUDE_ENTITLEMENTS or len(granted) != len(keys):
        found.append(
            f"{CLAUDE_ENTITLEMENTS} grants {sorted(granted)}, not upstream Claude Code's "
            f"{sorted(UPSTREAM_CLAUDE_ENTITLEMENTS)}"
        )

    steps = macos_steps(workflow)
    sign = step_index(steps, "Sign App Bundle")
    if sign is None:
        found.append("release.yml build-macos: no 'Sign App Bundle' step")
    elif SCOPED_ENTITLEMENTS not in str(steps[sign].get("run", "")):
        found.append(f"release.yml 'Sign App Bundle' does not pass {SCOPED_ENTITLEMENTS}")
    check = next((i for i, s in enumerate(steps) if CHECK_SCRIPT in str(s.get("run", ""))), None)
    # The DMG is made and signed before the check, inside the signing window
    # (tests/macos_signing_window_contract.py); nothing is uploaded before it.
    upload = step_index(steps, "Upload macOS artifact")
    if check is None:
        found.append(f"release.yml build-macos never runs {CHECK_SCRIPT}")
    elif sign is None or upload is None or not sign < check < upload:
        found.append(f"release.yml runs {CHECK_SCRIPT} outside 'Sign App Bundle' .. 'Upload macOS artifact'")
    elif "--expect-claude-version" not in str(steps[check].get("run", "")):
        found.append(f"release.yml runs {CHECK_SCRIPT} without --expect-claude-version")

    recipe = justfile_recipe(justfile, "build-ai-agents-darwin") or ""
    if f"{RUNTIME}/claude" not in recipe or "fix-macos-nix-refs.sh" not in recipe:
        found.append(f"Justfile: build-ai-agents-darwin does not run fix-macos-nix-refs.sh over {RUNTIME}/claude")

    try:
        fleet = load_fleet(fleet_source)
    except Exception as error:  # noqa: BLE001
        return [*found, f"{FLEET_SCRIPT} does not load: {error}"]
    args = fleet.app_entitlement_args(ROOT)
    if f"--entitlements-xml-file={CLAUDE_REL}:{ROOT / CLAUDE_ENTITLEMENTS}" not in args:
        found.append(f"{FLEET_SCRIPT}: app_entitlement_args gives {CLAUDE_REL} no {CLAUDE_ENTITLEMENTS}")
    required = {rel for rel, _ in fleet.REQUIRED_COMPONENTS}
    for rel in (f"Contents/Resources/cli/{LAUNCHER}", CLAUDE_REL, f"Contents/Resources/cli/{RUNTIME}/launch.mjs"):
        if rel not in required:
            found.append(f"{FLEET_SCRIPT}: the fleet bundle does not require {rel}")
    verify_source = re.search(r"^def verify\(.*?(?=^def |\Z)", fleet_source, re.MULTILINE | re.DOTALL)
    if not verify_source or "check-macos-claude-code-acp.sh" not in verify_source.group(0):
        found.append(f"{FLEET_SCRIPT}: verify() does not run {CHECK_SCRIPT}")
    prepare = re.search(r"^def prepare_app\(.*?(?=^def |\Z)", fleet_source, re.MULTILINE | re.DOTALL)
    if not prepare or not ("CLAUDE_CODE_REL" in prepare.group(0) or f"{RUNTIME}/claude" in prepare.group(0)):
        found.append(f"{FLEET_SCRIPT}: prepare_app does not run fix-macos-nix-refs.sh over {RUNTIME}/claude")
    return found


def check_script_violations(source: str) -> list[str]:
    """The check script's default per-command bound covers a slow first launch."""
    match = re.search(r"AH_CLAUDE_CODE_ACP_CHECK_MAX_SECS:-([0-9]+)\}", source)
    if not match:
        return [f"{CHECK_SCRIPT}: no default for AH_CLAUDE_CODE_ACP_CHECK_MAX_SECS"]
    if int(match.group(1)) < 2 * SLOWEST_FIRST_LAUNCH_SECS:
        return [f"{CHECK_SCRIPT}: default bound {match.group(1)} s is under twice the slowest first launch "
                f"({SLOWEST_FIRST_LAUNCH_SECS} s)"]
    return []


def static_mutations(builder: dict, workflow: dict, justfile: str, fleet_source: str, entitlements: bytes):
    import copy

    dropped = copy.deepcopy(builder)
    dropped["mac"]["extraResources"] = [
        r for r in dropped["mac"]["extraResources"] if not str(r.get("to", "")).endswith(RUNTIME)
    ]
    yield "electron-builder.yml without the runtime", dropped, workflow, justfile, fleet_source, entitlements

    narrowed = plistlib.dumps({"com.apple.security.cs.allow-jit": True})
    yield "an entitlements file with only allow-jit", builder, workflow, justfile, fleet_source, narrowed

    unscoped = copy.deepcopy(workflow)
    for step in macos_steps(unscoped):
        if step.get("name") == "Sign App Bundle":
            step["run"] = step["run"].replace(SCOPED_ENTITLEMENTS, "")
    yield "Sign App Bundle without the claude entitlements", builder, unscoped, justfile, fleet_source, entitlements

    unchecked = copy.deepcopy(workflow)
    unchecked["jobs"]["build-macos"]["steps"] = [
        s for s in macos_steps(unchecked) if CHECK_SCRIPT not in str(s.get("run", ""))
    ]
    yield "release.yml without the bundled claude-code-acp check", builder, unchecked, justfile, fleet_source, entitlements

    late = copy.deepcopy(workflow)
    steps = macos_steps(late)
    check = next((s for s in steps if CHECK_SCRIPT in str(s.get("run", ""))), None)
    if check is not None:  # without the step, the check above already fails
        steps.remove(check)
        steps.append(check)
        yield "the check after the DMG", builder, late, justfile, fleet_source, entitlements

    yield (
        "build-ai-agents-darwin without fix-macos-nix-refs on the bundled claude",
        builder,
        workflow,
        justfile.replace(f"{RUNTIME}/claude", f"{RUNTIME}/unused"),
        fleet_source,
        entitlements,
    )
    yield (
        "the fleet script without the claude entitlements",
        builder,
        workflow,
        justfile,
        fleet_source.replace("scoped(CLAUDE_CODE_REL, CLAUDE_CODE_ENTITLEMENTS)", "scoped(CLAUDE_CODE_REL, INHERIT_ENTITLEMENTS)"),
        entitlements,
    )
    yield (
        "the fleet verification without the check",
        builder,
        workflow,
        justfile,
        fleet_source.replace("check-macos-claude-code-acp.sh", "true"),
        entitlements,
    )


# --- 2. staging a fixture output --------------------------------------------

FIXTURE_ADAPTER_VERSION = "0.52.0"
FIXTURE_CLAUDE_VERSION = "2.1.322"

# A stand-in for the adapter's dist/index.js: answers --version like the real
# one, runs the configured Claude Code for --cli, and otherwise reports what it
# was started with. It imports the SDK by its package name, so the staged
# node_modules must resolve.
FIXTURE_INDEX = r"""#!/usr/bin/env node
import { sdkMarker } from "@anthropic-ai/claude-agent-sdk";
import packageJson from "../package.json" with { type: "json" };
import { spawnSync } from "node:child_process";
// The real adapter's order: --version first, then --cli.
if (process.argv.includes("--version") || process.argv.includes("-v")) {
  console.log(packageJson.version);
  process.exit(0);
}
if (process.argv.includes("--cli")) {
  const args = process.argv.slice(2).filter((arg) => arg !== "--cli");
  const r = spawnSync(process.env.CLAUDE_CODE_EXECUTABLE, args, { stdio: "inherit" });
  process.exit(r.status ?? 1);
}
console.log(JSON.stringify({
  argv: process.argv.slice(2),
  sdk: sdkMarker,
  claude: process.env.CLAUDE_CODE_EXECUTABLE ?? null,
  runAsNode: process.env.ELECTRON_RUN_AS_NODE ?? null,
  autoUpdater: process.env.DISABLE_AUTOUPDATER ?? null,
}));
"""

# The stand-in Claude Code (see the module docstring): the two answers the
# check script reads.
STAND_IN_CLAUDE = f"""#!/bin/sh
case "$1" in
  --version) echo "{FIXTURE_CLAUDE_VERSION} (Claude Code)" ;;
  --help) echo "Usage: claude [options] [command] [prompt]" ;;
  *) exit 64 ;;
esac
"""


def h(n: int) -> str:
    """A fake 32-character Nix base32 hash (the alphabet has no e, o, t or u)."""
    return str(n) * 32


def make_fixture(root: Path, store: Path) -> Path:
    """An `ai-coding-agents`-shaped output with the claude-code-acp shapes of the real one."""
    node = store / f"{h(1)}-nodejs-24.16.0/bin/node"
    bash = store / f"{h(2)}-bash-5.3p9/bin/bash"
    upstream = store / f"{h(3)}-claude-agent-acp-{FIXTURE_ADAPTER_VERSION}"
    tree = upstream / "lib/node_modules/@agentclientprotocol/claude-agent-acp"
    (tree / "dist").mkdir(parents=True)
    (tree / "package.json").write_text(
        json.dumps({"name": "@agentclientprotocol/claude-agent-acp", "version": FIXTURE_ADAPTER_VERSION, "type": "module"}, indent=2)
    )
    (tree / "dist/index.js").write_text(FIXTURE_INDEX)
    sdk = tree / "node_modules/@anthropic-ai/claude-agent-sdk"
    sdk.mkdir(parents=True)
    (sdk / "package.json").write_text(
        json.dumps({"name": "@anthropic-ai/claude-agent-sdk", "type": "module", "exports": "./sdk.mjs"})
    )
    (sdk / "sdk.mjs").write_text('export const sdkMarker = "fixture-sdk";\n')
    platform = tree / "node_modules/@anthropic-ai/claude-agent-sdk-darwin-arm64"
    platform.mkdir(parents=True)
    (platform / "claude").write_bytes(b"\xcf\xfa\xed\xfe the SDK's own claude")
    which = tree / "node_modules/which/bin"
    which.mkdir(parents=True)
    (which / "node-which").write_text(f"#!{node}\nrequire('../lib/index.js')\n")
    (tree / "node_modules/.bin").mkdir()
    (tree / "node_modules/.bin/node-which").symlink_to("../which/bin/node-which")
    (upstream / "bin").mkdir()
    (upstream / "bin/.claude-agent-acp-wrapped").write_text(
        f'#! {bash} -e\nexec "{node}"  {tree}/dist/index.js "$@"\n'
    )
    (upstream / "bin/claude-agent-acp").write_text(
        f'#! {bash} -e\nexec "{upstream}/bin/.claude-agent-acp-wrapped"  "$@"\n'
    )

    claude_code = store / f"{h(4)}-claude-code-{FIXTURE_CLAUDE_VERSION}"
    (claude_code / "bin").mkdir(parents=True)
    (claude_code / "bin/.claude-wrapped").write_bytes(b"\xcf\xfa\xed\xfe upstream claude, no store path\0")
    (claude_code / "bin/claude").write_bytes(
        b"\xcf\xfa\xed\xfe makeCWrapper '" + str(claude_code / "bin/.claude-wrapped").encode() + b"'\0"
    )

    # claude-code-acp-package: a symlinkJoin whose bin wrapper sets
    # CLAUDE_CODE_EXECUTABLE (nix/package-sets/tools.nix).
    package = store / f"{h(5)}-claude-agent-acp-{FIXTURE_ADAPTER_VERSION}"
    (package / "bin").mkdir(parents=True)
    (package / "lib").symlink_to(upstream / "lib")
    (package / "bin/claude-agent-acp").write_text(
        f"#! {bash} -e\nexport CLAUDE_CODE_EXECUTABLE='{claude_code}/bin/claude'\n"
        f'exec "{upstream}/bin/claude-agent-acp"  "$@"\n'
    )
    alias = store / f"{h(6)}-claude-code-acp-bin-alias"
    (alias / "bin").mkdir(parents=True)
    (alias / "bin/claude-code-acp").symlink_to(package / "bin/claude-agent-acp")

    # The codex side, so the whole script runs (macos_release_codex_contract.py
    # tests those shapes).
    codex = store / f"{h(7)}-codex-0.154.0"
    (codex / "bin").mkdir(parents=True)
    (codex / "bin/.codex-wrapped").write_bytes(b"\x7fELF upstream codex")
    (codex / "bin/codex-code-mode-host").write_bytes(b"\x7fELF upstream code-mode host")

    out = root / "ai-coding-agents"
    (out / "bin").mkdir(parents=True)
    (out / "lib").symlink_to(package / "lib")
    (out / "bin/.codex-wrapped").symlink_to(codex / "bin/.codex-wrapped")
    (out / "bin/codex-code-mode-host").symlink_to(codex / "bin/codex-code-mode-host")
    (out / "bin/codex-acp").write_bytes(b"\x7fELF codex-acp")
    (out / "bin/claude-code-acp").symlink_to(alias / "bin/claude-code-acp")
    (out / "bin/claude-agent-acp").symlink_to(package / "bin/claude-agent-acp")
    return out


def run_stage(nix_out: Path, target: Path, store: Path | None) -> subprocess.CompletedProcess:
    env = dict(os.environ)
    if store is not None:
        env["NIX_STORE"] = str(store)
    return subprocess.run(
        ["bash", str(ROOT / STAGE_SCRIPT), str(nix_out), str(target)],
        capture_output=True,
        text=True,
        check=False,
        env=env,
    )


def staged_violations(cli: Path, expected_claude: bytes | None) -> list[str]:
    found: list[str] = []
    launcher = cli / LAUNCHER
    runtime = cli / RUNTIME
    for path in (launcher, runtime / "launch.mjs", runtime / "claude", runtime / "package/package.json",
                 runtime / "package/dist/index.js", runtime / "package/node_modules/@anthropic-ai/claude-agent-sdk"):
        if not path.exists():
            found.append(f"staged layout has no {path.relative_to(cli)}")
    if launcher.is_file():
        text = launcher.read_bytes()
        if not text.startswith(b"#!/bin/sh\n"):
            found.append("staged claude-code-acp is not the /bin/sh launcher")
        if b"ELECTRON_RUN_AS_NODE" in text:
            found.append("staged claude-code-acp still runs the app's Electron as Node.js (ELECTRON_RUN_AS_NODE)")
        if b"command -v node" not in text:
            found.append("staged claude-code-acp does not take node from PATH (PKG-AREQ11 until AHE-M3)")
        if not os.access(launcher, os.X_OK):
            found.append("staged claude-code-acp is not executable")
    for path in [launcher, *(p for p in runtime.rglob("*") if p.is_file() and p.name != "claude")]:
        if path.is_file() and re.search(rb"/nix/store" + HASHED_STORE, path.read_bytes()):
            found.append(f"staged {path.relative_to(cli)} contains a /nix/store path")
    if (runtime / "package/node_modules/.bin").exists():
        found.append("staged npm tree keeps node_modules/.bin")
    extra = sorted(p.relative_to(runtime) for p in runtime.rglob("claude-agent-sdk-*"))
    if extra:
        found.append(f"staged npm tree keeps the SDK's per-platform Claude Code: {extra}")
    if any(p.is_symlink() for p in runtime.rglob("*")):
        found.append("staged runtime contains symlinks (they would point into the build host)")
    claude = runtime / "claude"
    if expected_claude is not None and claude.is_file() and claude.read_bytes() != expected_claude:
        found.append("staged claude is not the executable the adapter's CLAUDE_CODE_EXECUTABLE wrapper names")
    return found


def make_app(root: Path, executable: str = "Fixture App", run_as_node_fuse: bool | None = False,
             body: str | None = None, second_slice_fuse: bool | None = None) -> Path:
    """A fixture app bundle whose executable, like the fused Electron's, only starts the GUI app.

    Unless `run_as_node_fuse` is None, the bundle has an Electron framework
    whose fuse wire has RunAsNode in that state (disabled by default, as the
    shipped app's is); `second_slice_fuse` adds a second wire, as a
    universal binary has one per slice; `body` replaces the executable's
    script after its shebang.
    """
    contents = root / "Fixture.app/Contents"
    (contents / "MacOS").mkdir(parents=True)
    (contents / "Resources/cli").mkdir(parents=True)
    (contents / "Info.plist").write_bytes(plistlib.dumps({"CFBundleExecutable": executable, "CFBundleName": "Fixture"}))
    exe = contents / "MacOS" / executable
    if body is None:
        body = 'echo "started as the GUI app" >&2\nexit 97\n'
    exe.write_text("#!/bin/sh\n" + body)
    exe.chmod(0o755)
    if run_as_node_fuse is not None:
        fuse_file = contents.parent / FUSE_FILE
        fuse_file.parent.mkdir(parents=True)
        def wire_bytes(enabled: bool) -> bytes:
            wire = (b"1" if enabled else b"0") + b"10011"
            return FUSE_SENTINEL + bytes([1, len(wire)]) + wire
        image = b"\0" * 64 + wire_bytes(run_as_node_fuse) + b"\0" * 64
        if second_slice_fuse is not None:
            image += wire_bytes(second_slice_fuse) + b"\0" * 64
        fuse_file.write_bytes(image)
    return contents.parent


# The tools the launcher may use from macOS's /usr/bin and /bin. NixOS has
# neither, so the launcher gets a directory holding just these; on a Mac the
# check script passes /usr/bin:/bin.
SYSTEM_TOOLS = ("readlink", "sed")


def system_path() -> str:
    """A PATH with only SYSTEM_TOOLS, made once per run, standing in for macOS's /usr/bin:/bin."""
    global _SYSTEM_PATH
    if _SYSTEM_PATH is None:
        directory = Path(tempfile.mkdtemp(prefix="claude-code-acp-sysbin-"))
        for tool in SYSTEM_TOOLS:
            found = shutil.which(tool)
            if found is None:
                raise SystemExit(f"FAIL: {tool} is not on PATH")
            (directory / tool).symlink_to(found)
        _SYSTEM_PATH = str(directory)
    return _SYSTEM_PATH


_SYSTEM_PATH: str | None = None


def run_env_i(argv: list[str], home: Path, extra: dict[str, str] | None = None, stdin: str | None = None,
              timeout: int = 120, node_dir: str | None = None) -> subprocess.CompletedProcess:
    """Run under env -i with SYSTEM_TOOLS on PATH, and `node_dir` after them when given."""
    path = system_path() + (f":{node_dir}" if node_dir else "")
    env = ["/usr/bin/env", "-i", f"PATH={path}", f"HOME={home}"]
    env += [f"{k}={v}" for k, v in (extra or {}).items()]
    return subprocess.run([*env, *argv], capture_output=True, text=True, check=False, input=stdin, timeout=timeout)


def launcher_violations(node: str) -> list[str]:
    found: list[str] = []
    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        store = tmp_path / "store"
        out = make_fixture(tmp_path, store)
        app = make_app(tmp_path)
        node_dir = str(Path(node).parent)
        cli = app / "Contents/Resources/cli"
        proc = run_stage(out, cli, store)
        if proc.returncode != 0:
            return [f"staging the fixture failed ({proc.returncode}):\n{proc.stderr.strip()}"]
        expected = (store / f"{h(4)}-claude-code-{FIXTURE_CLAUDE_VERSION}/bin/.claude-wrapped").read_bytes()
        found.extend(f"fixture: {v}" for v in staged_violations(cli, expected))
        if found:
            return found

        # The stand-in Claude Code (see the module docstring).
        claude = cli / RUNTIME / "claude"
        claude.unlink()
        claude.write_text(STAND_IN_CLAUDE)
        claude.chmod(0o755)
        home = tmp_path / "home"
        home.mkdir()
        launcher = cli / LAUNCHER
        real_claude = str(claude.resolve())

        def report(argv: list[str], extra: dict[str, str] | None = None) -> dict | str:
            run = run_env_i(argv, home, extra, node_dir=node_dir)
            if run.returncode != 0:
                return f"exited {run.returncode}: {run.stderr.strip()[-800:]}"
            try:
                return json.loads(run.stdout.strip().splitlines()[-1])
            except (ValueError, IndexError):
                return f"printed no report: {run.stdout!r} {run.stderr!r}"

        expected_report = {
            "argv": ["--report", "a b", "c"],
            "sdk": "fixture-sdk",
            "claude": real_claude,
            "runAsNode": None,
            "autoUpdater": "1",
        }
        got = report([str(launcher), "--report", "a b", "c"])
        if got != expected_report:
            found.append(f"launcher under env -i: {got!r}, expected {expected_report!r}")
        got = report([str(launcher), "--report", "a b", "c"], {"CLAUDE_CODE_EXECUTABLE": "/elsewhere/claude"})
        if not isinstance(got, dict) or got.get("claude") != real_claude:
            found.append(f"launcher kept the caller's CLAUDE_CODE_EXECUTABLE: {got!r}")
        # A caller's ELECTRON_RUN_AS_NODE must not reach the adapter (launch.mjs drops it).
        got = report([str(launcher), "--report", "a b", "c"], {"ELECTRON_RUN_AS_NODE": "1"})
        if got != expected_report:
            found.append(f"launcher passed the caller's ELECTRON_RUN_AS_NODE to the adapter: {got!r}")
        link_dir = tmp_path / "bin"
        link_dir.mkdir()
        (link_dir / LAUNCHER).symlink_to(launcher)
        got = report([str(link_dir / LAUNCHER), "--report", "a b", "c"])
        if got != expected_report:
            found.append(f"launcher through a symlink: {got!r}")
        run = run_env_i([str(launcher), "--version"], home, node_dir=node_dir)
        if run.returncode != 0 or run.stdout.strip() != FIXTURE_ADAPTER_VERSION:
            found.append(f"launcher --version: exit {run.returncode}, {run.stdout!r} {run.stderr!r}")
        # No node on PATH: the launcher must say what to install, not fall back
        # to the app's executable or fail with env's bare "not found".
        run = run_env_i([str(launcher), "--version"], home)
        if run.returncode != 127 or "Node.js" not in run.stderr or "PATH" not in run.stderr:
            found.append(f"launcher with no node on PATH: exit {run.returncode}, {run.stderr.strip()[-400:]!r} "
                         "(expected 127 and a message naming Node.js on PATH)")

        outside = tmp_path / "loose/cli"
        shutil.copytree(cli, outside, symlinks=True)
        run = run_env_i([str(outside / LAUNCHER), "--version"], home, node_dir=node_dir)
        if run.returncode == 0:
            found.append("launcher outside an app bundle succeeded")

        check = [str(ROOT / CHECK_SCRIPT), "--expect-claude-version", FIXTURE_CLAUDE_VERSION, str(app)]
        # The check takes node from its caller's PATH (the runner's), and gives
        # the launcher only that directory beside the system tools.
        check_env = {**os.environ, "AH_CLAUDE_CODE_ACP_CHECK_PATH": system_path(),
                     "PATH": f"{node_dir}:{os.environ.get('PATH', '')}"}
        run = subprocess.run(check, capture_output=True, text=True, check=False, env=check_env)
        if run.returncode != 0:
            found.append(f"{CHECK_SCRIPT} rejected the fixture app ({run.returncode}): {run.stderr.strip()[-800:]}")
        run = subprocess.run([*check[:2], "9.9.9", str(app)], capture_output=True, text=True, check=False, env=check_env)
        if run.returncode == 0:
            found.append(f"{CHECK_SCRIPT} accepted the wrong Claude Code version")
        claude.rename(claude.with_name("claude.away"))
        if subprocess.run(check, capture_output=True, text=True, check=False, env=check_env).returncode == 0:
            found.append(f"{CHECK_SCRIPT} accepted an app without the bundled claude")
        claude.with_name("claude.away").rename(claude)

        def app_with(name: str, **kwargs) -> Path:
            other = make_app(tmp_path / name, **kwargs)
            shutil.rmtree(other / "Contents/Resources/cli")
            shutil.copytree(cli, other / "Contents/Resources/cli", symlinks=True)
            return other

        def check_says(app_path: Path, env: dict[str, str] | None = None) -> tuple[int, str]:
            run = subprocess.run([*check[:3], str(app_path)], capture_output=True, text=True, check=False,
                                 env=env or check_env)
            return run.returncode, run.stdout + run.stderr

        # The vacuity guard: the RunAsNode fuse must read disabled. An enabled
        # fuse, or a wire the check cannot find, fails before anything starts,
        # so the fuse cannot quietly come back (PKG-AREQ11).
        cases = (("unfused", {"run_as_node_fuse": True}, "enabled"),
                 ("no-wire", {"run_as_node_fuse": None}, "unreadable"),
                 ("mixed-slices", {"run_as_node_fuse": False, "second_slice_fuse": True},
                  "enabled in one slice of a universal binary"))
        for name, kwargs, what in cases:
            code, said = check_says(app_with(name, **kwargs))
            if code == 0:
                found.append(f"{CHECK_SCRIPT} accepted an app whose RunAsNode fuse is {what}")
            elif "RunAsNode" not in said or " took " in said:
                found.append(f"{CHECK_SCRIPT} did not refuse a RunAsNode fuse that is not disabled ({name}) "
                             f"before starting the launcher: {said.strip()[-800:]}")

        # A launcher that does not fail cleanly without node is refused.
        lax = app_with("lax-launcher")
        # It prints the right version, so only the no-node probe can refuse it.
        (lax / "Contents/Resources/cli" / LAUNCHER).write_text(f"#!/bin/sh\necho {FIXTURE_ADAPTER_VERSION}\n")
        code, said = check_says(lax)
        if code == 0:
            found.append(f"{CHECK_SCRIPT} accepted a launcher that does not fail without node on PATH: "
                         f"{said.strip()[-400:]}")

        # A node that is killed: the check names the signal and the processes
        # the command started.
        sleep = shutil.which("sleep") or "/bin/sleep"
        bad_node = tmp_path / "killed-node"
        bad_node.mkdir()
        (bad_node / "node").write_text(f'#!/bin/sh\n"{sleep}" 3 &\n"{sleep}" 2\nkill -9 $$\n')
        (bad_node / "node").chmod(0o755)
        code, said = check_says(app, {**check_env, "PATH": f"{bad_node}:{os.environ.get('PATH', '')}"})
        if code == 0 or "SIGKILL" not in said or "sleep" not in said:
            found.append(f"{CHECK_SCRIPT} did not name the signal and the started processes of a killed command: "
                         f"{said.strip()[-800:]}")
    return found


def refusal_violations() -> list[str]:
    found: list[str] = []

    def without_tree(out: Path, store: Path) -> None:
        shutil.rmtree(store / f"{h(3)}-claude-agent-acp-{FIXTURE_ADAPTER_VERSION}/lib")

    def without_executable_setting(out: Path, store: Path) -> None:
        wrapper = store / f"{h(5)}-claude-agent-acp-{FIXTURE_ADAPTER_VERSION}/bin/claude-agent-acp"
        wrapper.write_text("\n".join(l for l in wrapper.read_text().splitlines() if "CLAUDE_CODE_EXECUTABLE" not in l) + "\n")

    def only_the_claude_wrapper(out: Path, store: Path) -> None:
        (store / f"{h(4)}-claude-code-{FIXTURE_CLAUDE_VERSION}/bin/.claude-wrapped").unlink()

    def store_path_in_the_tree(out: Path, store: Path) -> None:
        tree = store / f"{h(3)}-claude-agent-acp-{FIXTURE_ADAPTER_VERSION}/lib/node_modules/@agentclientprotocol/claude-agent-acp"
        (tree / "dist/helper.js").write_text(f'export const rg = "{store}/{h(8)}-ripgrep/bin/rg";\n')

    for name, mutate in (
        ("no claude-agent-acp npm tree", without_tree),
        ("a wrapper that names no CLAUDE_CODE_EXECUTABLE", without_executable_setting),
        ("only claude-code's makeBinaryWrapper, no .claude-wrapped", only_the_claude_wrapper),
        ("a JS file naming a hashed store path", store_path_in_the_tree),
    ):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            store = tmp_path / "store"
            out = make_fixture(tmp_path, store)
            mutate(out, store)
            if run_stage(out, tmp_path / "staged", store).returncode == 0:
                found.append(f"staging script accepted a broken output: {name}")
    return found


# --- 4. the real flake --------------------------------------------------------


def stage_host_violations(node: str) -> list[str]:
    nix = shutil.which("nix")
    if nix is None:
        return ["nix is not on PATH (needed by --stage-host)"]
    found: list[str] = []
    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        link = tmp_path / "ai-coding-agents"
        proc = subprocess.run([nix, "build", "--out-link", str(link), ".#ai-coding-agents"],
                              cwd=ROOT, capture_output=True, text=True, check=False)
        if proc.returncode != 0:
            return [f"nix build .#ai-coding-agents failed ({proc.returncode}):\n{proc.stderr.strip()[-2000:]}"]
        app = make_app(tmp_path)
        node_dir = str(Path(node).parent)
        cli = app / "Contents/Resources/cli"
        proc = run_stage(link.resolve(), cli, None)
        if proc.returncode != 0:
            return [f"staging the host's ai-coding-agents failed ({proc.returncode}):\n{proc.stderr.strip()}"]
        found.extend(f"host: {v}" for v in staged_violations(cli, None))
        home = tmp_path / "home"
        home.mkdir()
        launcher = str(cli / LAUNCHER)
        version = json.loads((cli / RUNTIME / "package/package.json").read_text())["version"]
        run = run_env_i([launcher, "--version"], home, node_dir=node_dir)
        if run.returncode != 0 or run.stdout.strip() != version:
            found.append(f"host: launcher --version exited {run.returncode}: {run.stdout!r} {run.stderr[-800:]!r}")
        request = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                              "params": {"protocolVersion": 1, "clientCapabilities": {}}})
        try:
            run = run_env_i([launcher], home, stdin=request + "\n", timeout=60, node_dir=node_dir)
            answers = [json.loads(l) for l in run.stdout.splitlines() if l.startswith("{")]
            if not any(a.get("id") == 1 and "protocolVersion" in (a.get("result") or {}) for a in answers):
                found.append(f"host: no ACP initialize result: {run.stdout[-800:]!r} {run.stderr[-800:]!r}")
        except subprocess.TimeoutExpired:
            found.append("host: the adapter did not exit within 60 s after stdin closed")
        run = run_env_i([launcher, "--cli", "--help"], home, node_dir=node_dir)
        if run.returncode != 0 or "Usage: claude" not in run.stdout:
            found.append(f"host: launcher --cli --help exited {run.returncode}: {run.stdout[-400:]!r} {run.stderr[-800:]!r}")
        run = run_env_i([str(cli / RUNTIME / "claude"), "--version"], home)
        if run.returncode != 0 or "(Claude Code)" not in run.stdout:
            found.append(f"host: the staged claude --version exited {run.returncode}: {run.stdout!r} {run.stderr[-800:]!r}")
    return found


def main(argv: list[str]) -> int:
    stage_host = "--stage-host" in argv[1:]
    builder = yaml.safe_load((ROOT / "electron-app/electron-builder.yml").read_text())
    workflow = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text())
    justfile = (ROOT / "Justfile").read_text()
    fleet_source = (ROOT / FLEET_SCRIPT).read_text()
    ent_path = ROOT / CLAUDE_ENTITLEMENTS
    entitlements = ent_path.read_bytes() if ent_path.is_file() else b""
    failures = static_violations(builder, workflow, justfile, fleet_source, entitlements)
    check_source = (ROOT / CHECK_SCRIPT).read_text()
    failures.extend(check_script_violations(check_source))
    if not check_script_violations(re.sub(r"(CHECK_MAX_SECS:-)[0-9]+", r"\g<1>5", check_source)):
        failures.append("mutation not rejected: a 5 s default bound in the check script")
    for name, *inputs in static_mutations(builder, workflow, justfile, fleet_source, entitlements):
        if not static_violations(*inputs):
            failures.append(f"mutation not rejected: {name}")
    node = shutil.which("node")
    if node is None:
        failures.append("node is not on PATH (the launcher runs the adapter on it until AHE-M3)")
    else:
        failures.extend(launcher_violations(node))
        failures.extend(refusal_violations())
        if stage_host:
            failures.extend(stage_host_violations(node))
    for line in failures:
        print(f"FAIL: {line}", file=sys.stderr)
    if failures:
        return 1
    scope = "static checks, fixture staging and the launcher"
    if stage_host:
        scope += ", and the host's real adapter staged and run"
    print(f"ok: the macOS app's claude-code-acp runs from the bundle on node on PATH, RunAsNode off ({scope})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
