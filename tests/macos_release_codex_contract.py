#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The macOS release bundles the prebuilt codex and has a stated time limit.

Release dry run 44565465437 lost its macOS job to GitHub's default 360-minute
limit while it built `codex-0.128.0` (nixpkgs' `pkgs.codex`) from source: that
derivation is not on cache.nixos.org, release jobs cannot push to Attic, and
the build took one to more than three hours (resolved issue, in git history:
issues/2026-11-20-the-release-macos-job-hits-the-six-hour-default-limit-while-it-builds-codex-from-source.org).
The operator decided (C1 (a), Zahary Karadjov, 2026-11-20) that the bundle
takes upstream's prebuilt codex at 0.154.0, today's `codex-default`, through
`mkCodexVersionEntry` (nix/package-sets/tools.nix), and that `build-macos`
sets an explicit `timeout-minutes`.

This contract checks:

1. Statically, that `build-macos` in .github/workflows/release.yml sets
   `timeout-minutes` of at least 480, and that `ai-coding-agents` in
   nix/packages.nix takes `codex-default-package`, not `pkgs.codex`. It then
   re-runs those checks on mutated copies (the timeout removed or lowered,
   the wiring switched back to `pkgs.codex`) and requires each mutation to be
   rejected, so the static check cannot pass vacuously.
2. By evaluation (`nix eval`, nothing is built), that the codex inside
   `packages.aarch64-darwin.ai-coding-agents` is the store path of
   `codex-versions.<codex-default>`, that this entry is the prebuilt override
   (`passthru.agentHarborVersionOverride`, which `mkCodexVersionEntry` sets
   only on the upstream-tarball branch, never on `pkgs.codex`), and that its
   source is upstream's GitHub release tarball for aarch64-apple-darwin, and
   that `codex-default` is still the decided 0.154.0 (`DECIDED_CODEX_VERSION`).
   `--static-only` skips this part, for hosts without Nix.

It also checks that the files the bundle ships run without Nix
(resolved issue, in git history:
issues/2026-11-20-the-macos-app-bundles-a-codex-wrapper-that-execs-a-nix-store-path.org).
In the Nix package `bin/codex` is a `makeBinaryWrapper` wrapper that execs an
absolute /nix/store path, and codex >= 0.143.0 needs `codex-code-mode-host`
beside its real executable:

3. Statically, that `build-ai-agents-darwin` stages through
   scripts/stage-macos-ai-agents.sh and that electron-app/electron-builder.yml
   ships `cli/codex-code-mode-host` for both macOS triples, each re-run on a
   mutated copy that must be rejected.
4. Against a fixture output shaped like the real one (a wrapper `bin/codex`
   naming a store path, the real `bin/.codex-wrapped`, `codex-code-mode-host`,
   `codex-acp` and the smallest valid `claude-code-acp`), that the staging script ships
   the real executable as `codex`, ships `codex-code-mode-host`, and refuses
   each broken shape: the wrapper copied as `codex`, no code-mode host, a
   wrapped `codex-acp`.
5. By evaluation, that the aarch64-darwin codex entry installs upstream's
   `codex-code-mode-host` for its own triple.
6. With `--stage-host` (it builds `ai-coding-agents` for the host system,
   which downloads upstream's codex), that the staging script, run on the real
   output, produces a `codex` and `codex-code-mode-host` with no /nix/store
   string and a `codex` that reports the decided version under
   `env -i PATH=/usr/bin:/bin`. The wrapper shape is the same on every system,
   so an x86_64-linux run exercises the copy logic the macOS job uses.

The fixture in (4) stands in for a Nix output only to model broken shapes that
the real flake does not (and must not) produce; it runs the real staging
script on the real filesystem. Everything else parses the files the pipeline
runs, evaluates the real flake, or builds it.
"""

from __future__ import annotations

import copy
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

import yaml

ROOT = Path(__file__).resolve().parents[1]
JOB = "build-macos"
# One successful dry run (43882771512) took 3 h 35 min with codex built from
# source; 480 is that plus headroom. The prebuilt codex removes the longest
# phase, so a lower limit would also hold, but a limit below a known passing
# run would turn a slow host into a failed release.
MIN_TIMEOUT_MINUTES = 480
SYSTEM = "aarch64-darwin"
# The version the operator decided the bundle ships (C1 (a)). The wiring
# follows `codex-default` so the bundle and the dev shell run one codex, but
# `codex-default` also moves with the Windows pin
# (scripts/agent_versions_common.py), and a bump there would otherwise change
# the released macOS codex without anyone deciding it. Moving this constant is
# that decision: update it together with `codex-default`, deliberately.
DECIDED_CODEX_VERSION = "0.154.0"


def ai_coding_agents_paths(packages_nix: str) -> str | None:
    """Return the `paths = [ ... ];` text of the `ai-coding-agents` symlinkJoin."""
    match = re.search(
        r"^\s*ai-coding-agents = pkgs\.symlinkJoin \{.*?paths = \[(.*?)\];",
        packages_nix,
        re.MULTILINE | re.DOTALL,
    )
    return match.group(1) if match else None


def static_violations(workflow: dict, packages_nix: str) -> list[str]:
    found: list[str] = []
    job = (workflow.get("jobs") or {}).get(JOB) or {}
    timeout = job.get("timeout-minutes")
    if not isinstance(timeout, int) or timeout < MIN_TIMEOUT_MINUTES:
        found.append(
            f"{JOB}: timeout-minutes must be an integer of at least {MIN_TIMEOUT_MINUTES}, is {timeout!r}"
        )
    setup_nix = [
        step
        for step in job.get("steps") or []
        if "setup-nix" in str(step.get("uses", ""))
    ]
    if not setup_nix:
        found.append(f"{JOB}: no setup-nix step")
    elif (setup_nix[0].get("with") or {}).get("nix-github-token") != "${{ steps.submodule-token.outputs.token }}":
        found.append(
            f"{JOB}: Setup Nix must pass `nix-github-token: ${{{{ steps.submodule-token.outputs.token }}}}`; "
            "without it Nix fetches the private platform input anonymously and gets a 404 "
            "whenever the pin is not already in the runner's store"
        )
    paths = ai_coding_agents_paths(packages_nix)
    if paths is None:
        found.append("nix/packages.nix: no `ai-coding-agents = pkgs.symlinkJoin { ... paths = [ ... ]; }`")
        return found
    # Strip comments so a comment that names `pkgs.codex` does not count.
    code = "\n".join(line.split("#", 1)[0] for line in paths.splitlines())
    if re.search(r"\bpkgs\.codex\b(?!-)", code):
        found.append("nix/packages.nix: ai-coding-agents still bundles `pkgs.codex` (built from source)")
    if "codex-default-package" not in code:
        found.append("nix/packages.nix: ai-coding-agents does not bundle `codex-default-package`")
    return found


def static_mutations(workflow: dict, packages_nix: str):
    gone = copy.deepcopy(workflow)
    gone["jobs"][JOB].pop("timeout-minutes", None)
    yield f"{JOB} without timeout-minutes", gone, packages_nix
    default = copy.deepcopy(workflow)
    default["jobs"][JOB]["timeout-minutes"] = 360
    yield f"{JOB} at GitHub's default 360 minutes", default, packages_nix
    anonymous = copy.deepcopy(workflow)
    for step in anonymous["jobs"][JOB].get("steps") or []:
        if "setup-nix" in str(step.get("uses", "")):
            (step.get("with") or {}).pop("nix-github-token", None)
    yield f"{JOB} Setup Nix without nix-github-token", anonymous, packages_nix
    reverted = re.sub(
        r"(ai-coding-agents = pkgs\.symlinkJoin \{.*?paths = \[\s*)\S*codex-default-package",
        r"\1pkgs.codex",
        packages_nix,
        count=1,
        flags=re.DOTALL,
    )
    yield "ai-coding-agents back on pkgs.codex", workflow, reverted


STAGE_SCRIPT = "scripts/stage-macos-ai-agents.sh"
DARWIN_TRIPLES = ("aarch64-apple-darwin", "x86_64-apple-darwin")


def justfile_recipe(justfile: str, name: str) -> str | None:
    """Return the body of a Justfile recipe (its indented lines)."""
    match = re.search(rf"^{re.escape(name)}:[^\n]*\n((?:[ \t]+[^\n]*\n|\n)*)", justfile, re.MULTILINE)
    return match.group(1) if match else None


def bundle_violations(justfile: str, builder: dict) -> list[str]:
    found: list[str] = []
    recipe = justfile_recipe(justfile, "build-ai-agents-darwin")
    if recipe is None:
        found.append("Justfile: no `build-ai-agents-darwin` recipe")
    elif STAGE_SCRIPT not in recipe:
        found.append(
            f"Justfile: build-ai-agents-darwin does not stage through {STAGE_SCRIPT}, "
            "so nothing keeps the Nix wrapper out of the bundle"
        )
    resources = (builder.get("mac") or {}).get("extraResources") or []
    for triple in DARWIN_TRIPLES:
        for name in ("codex", "codex-code-mode-host"):
            entry = {"from": f"../target/{triple}/release/{name}", "to": f"cli/{name}"}
            if not any(isinstance(r, dict) and all(r.get(k) == v for k, v in entry.items()) for r in resources):
                found.append(f"electron-builder.yml: mac.extraResources does not ship {entry['from']} as {entry['to']}")
    return found


def bundle_mutations(justfile: str, builder: dict):
    yield (
        "build-ai-agents-darwin copying bin/codex itself",
        justfile.replace(f"./{STAGE_SCRIPT}", 'cp -f "$NIX_OUT/bin/codex"'),
        builder,
    )
    dropped = copy.deepcopy(builder)
    dropped["mac"]["extraResources"] = [
        r for r in dropped["mac"]["extraResources"] if not str(r.get("to", "")).endswith("codex-code-mode-host")
    ]
    yield "electron-builder.yml without codex-code-mode-host", justfile, dropped


# The staged files the bundle needs, and the ones that must hold no store path.
STAGED = ("codex", "codex-code-mode-host", "codex-acp", "claude-code-acp")
STORE_FREE = ("codex", "codex-code-mode-host")


def is_nix_wrapper(data: bytes) -> bool:
    return data.startswith(b"#!") or b"makeCWrapper" in data


def staged_violations(target: Path, store_dir: str = "/nix/store") -> list[str]:
    """Check the files the staging script left in `target`."""
    found: list[str] = []
    for name in STAGED:
        if not (target / name).is_file():
            found.append(f"staged bundle has no {name}")
    for name in STORE_FREE:
        path = target / name
        if not path.is_file():
            continue
        data = path.read_bytes()
        if re.search(re.escape(store_dir).encode() + rb"/[0-9a-df-np-sv-z]{32}-", data):
            found.append(f"staged {name} contains a {store_dir} path, so it cannot run without Nix")
        if is_nix_wrapper(data):
            found.append(f"staged {name} is a Nix wrapper, not the executable it wraps")
    acp = target / "codex-acp"
    if acp.is_file() and is_nix_wrapper(acp.read_bytes()):
        found.append("staged codex-acp is a Nix wrapper, not the executable it wraps")
    return found


def run_stage(nix_out: Path, target: Path, store_dir: str | None = None) -> subprocess.CompletedProcess:
    env = dict(os.environ)
    if store_dir is not None:
        env["NIX_STORE"] = store_dir
    return subprocess.run(
        ["bash", str(ROOT / STAGE_SCRIPT), str(nix_out), str(target)],
        capture_output=True,
        text=True,
        check=False,
        env=env,
    )


def make_fixture(root: Path, store: Path) -> Path:
    """An `ai-coding-agents`-shaped output: the shapes the real one has on every system."""
    pkg = store / "00000000000000000000000000000000-codex-0.154.0"
    out = root / "ai-coding-agents"
    (pkg / "bin").mkdir(parents=True)
    (out / "bin").mkdir(parents=True)
    real = pkg / "bin" / ".codex-wrapped"
    # Upstream's release binary has no store path, but its read-only data holds the
    # literal `/nix/store` right before `/mnt/c/Windows/System32` and other path
    # literals, so the bytes `<store>/mnt/c/...` occur by adjacency. Modelled here
    # so the check is held to the real shape: no hash, no store path.
    real.write_bytes(
        b"\x7fELF upstream codex, no store path\0" + str(store).encode() + b"/mnt/c/Windows/System32/opt/homebrew/bin\0"
    )
    (pkg / "bin" / "codex").write_bytes(
        b"\x7fELF makeCWrapper '" + str(real).encode() + b"' --prefix PATH : " + str(store).encode() + b"/rg/bin\0"
    )
    (pkg / "bin" / "codex-code-mode-host").write_bytes(b"\x7fELF upstream code-mode host")
    for name in ("codex", ".codex-wrapped", "codex-code-mode-host"):
        (out / "bin" / name).symlink_to(pkg / "bin" / name)
    (out / "bin" / "codex-acp").write_bytes(b"\x7fELF codex-acp")
    # The smallest claude-code-acp the staging script accepts: the adapter's
    # npm tree and a wrapper naming the pinned Claude Code
    # (tests/macos_claude_code_acp_contract.py tests these shapes).
    adapter = out / "lib/node_modules/@agentclientprotocol/claude-agent-acp"
    (adapter / "dist").mkdir(parents=True)
    (adapter / "package.json").write_text('{"name": "@agentclientprotocol/claude-agent-acp", "version": "0.52.0"}')
    (adapter / "dist/index.js").write_text("export {};\n")
    claude = store / "11111111111111111111111111111111-claude-code-2.1.322/bin"
    claude.mkdir(parents=True)
    (claude / ".claude-wrapped").write_bytes(b"\xcf\xfa\xed\xfe upstream claude")
    (out / "bin" / "claude-code-acp").write_text(
        f"#! {store}/bash/bin/bash -e\nexport CLAUDE_CODE_EXECUTABLE='{claude}/claude'\nexec node index.js\n"
    )
    return out


def fixture_violations() -> list[str]:
    found: list[str] = []
    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        store = tmp_path / "store"
        out = make_fixture(tmp_path, store)
        target = tmp_path / "staged"
        proc = run_stage(out, target, str(store))
        if proc.returncode != 0:
            found.append(f"staging the fixture failed ({proc.returncode}):\n{proc.stderr.strip()}")
        found.extend(f"fixture: {v}" for v in staged_violations(target, str(store)))
        if (target / "codex").is_file() and (target / "codex").read_bytes() != (out / "bin" / ".codex-wrapped").read_bytes():
            found.append("fixture: staged codex is not the executable the wrapper runs (bin/.codex-wrapped)")

    def without_real_codex(out: Path) -> None:
        (out / "bin" / ".codex-wrapped").unlink()

    def without_code_mode_host(out: Path) -> None:
        (out / "bin" / "codex-code-mode-host").unlink()

    def codex_embedding_a_store_path(out: Path) -> None:
        pkg = Path(os.readlink(out / "bin" / ".codex-wrapped")).parent.parent
        (out / "bin" / ".codex-wrapped").write_bytes(b"\x7fELF execv " + str(pkg).encode() + b"/bin/helper\0")

    def wrapped_codex_acp(out: Path) -> None:
        (out / "bin" / "codex-acp").unlink()
        (out / "bin" / "codex-acp").write_bytes(b"\x7fELF makeCWrapper '/nix/store/x-codex-acp/bin/.codex-acp-wrapped'")

    for name, mutate in (
        ("only the wrapper bin/codex available", without_real_codex),
        ("no codex-code-mode-host", without_code_mode_host),
        ("a codex embedding a hashed store path", codex_embedding_a_store_path),
        ("a wrapped codex-acp with no .codex-acp-wrapped", wrapped_codex_acp),
    ):
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            store = tmp_path / "store"
            out = make_fixture(tmp_path, store)
            mutate(out)
            if run_stage(out, tmp_path / "staged", str(store)).returncode == 0:
                found.append(f"staging script accepted a broken output: {name}")
    return found


def stage_host_violations() -> list[str]:
    """Build the host's ai-coding-agents, stage it, and run the staged codex without Nix."""
    nix = shutil.which("nix")
    if nix is None:
        return ["nix is not on PATH (needed by --stage-host)"]
    found: list[str] = []
    with tempfile.TemporaryDirectory() as tmp:
        tmp_path = Path(tmp)
        link = tmp_path / "ai-coding-agents"
        proc = subprocess.run(
            [nix, "build", "--out-link", str(link), ".#ai-coding-agents"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            return [f"nix build .#ai-coding-agents failed ({proc.returncode}):\n{proc.stderr.strip()[-2000:]}"]
        target = tmp_path / "staged"
        proc = run_stage(link.resolve(), target)
        if proc.returncode != 0:
            found.append(f"staging the host's ai-coding-agents failed ({proc.returncode}):\n{proc.stderr.strip()}")
        found.extend(f"host: {v}" for v in staged_violations(target))
        codex = target / "codex"
        if codex.is_file():
            home = tmp_path / "home"
            home.mkdir()
            run = subprocess.run(
                ["/usr/bin/env", "-i", "PATH=/usr/bin:/bin", f"HOME={home}", str(codex), "--version"],
                capture_output=True,
                text=True,
                check=False,
            )
            if run.returncode != 0 or DECIDED_CODEX_VERSION not in run.stdout:
                found.append(
                    f"staged codex --version under env -i exited {run.returncode} with "
                    f"stdout {run.stdout.strip()!r}, stderr {run.stderr.strip()[-500:]!r}"
                )
    return found


EVAL_EXPR = r"""
let
  flake = builtins.getFlake (toString ROOT);
  legacy = flake.legacyPackages.SYSTEM;
  bundle = flake.packages.SYSTEM.ai-coding-agents;
  default = legacy.agentVersions.codex-default;
  codex = legacy.codex-versions.${default};
in {
  inherit default;
  codexName = codex.name;
  codexVersion = codex.version;
  prebuilt = codex.passthru.agentHarborVersionOverride or false;
  srcUrls = codex.src.urls or [ ];
  installsCodeModeHost = builtins.match ".*codex-code-mode-host-aarch64-apple-darwin.*" codex.installPhase != null;
  bundled = builtins.elem codex.outPath bundle.paths;
  bundlePaths = map (p: builtins.unsafeDiscardStringContext (toString p)) bundle.paths;
}
"""


def eval_violations() -> list[str]:
    nix = shutil.which("nix")
    if nix is None:
        return ["nix is not on PATH (pass --static-only to skip the evaluation)"]
    expr = EVAL_EXPR.replace("ROOT", json.dumps(str(ROOT))).replace("SYSTEM", SYSTEM)
    proc = subprocess.run(
        [nix, "eval", "--json", "--impure", "--expr", expr],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return [f"nix eval failed ({proc.returncode}):\n{proc.stderr.strip()[-2000:]}"]
    data = json.loads(proc.stdout)
    found: list[str] = []
    if not data["prebuilt"]:
        found.append(
            f"codex-versions.{data['default']} ({data['codexName']}) is not the prebuilt override: "
            "mkCodexVersionEntry returned pkgs.codex, which builds from source"
        )
    if data["default"] != DECIDED_CODEX_VERSION:
        found.append(
            f"codex-default is {data['default']!r}, but the bundled codex was decided at "
            f"{DECIDED_CODEX_VERSION!r} (C1 (a)); moving the released codex needs that decision "
            "revisited and DECIDED_CODEX_VERSION updated with it"
        )
    if data["codexVersion"] != data["default"]:
        found.append(f"codex entry version {data['codexVersion']!r} != codex-default {data['default']!r}")
    expected_url = (
        f"https://github.com/openai/codex/releases/download/rust-v{data['default']}/"
        "codex-aarch64-apple-darwin.tar.gz"
    )
    if expected_url not in data["srcUrls"]:
        found.append(f"codex src is {data['srcUrls']!r}, expected {expected_url}")
    if not data["installsCodeModeHost"]:
        found.append(
            f"codex-versions.{data['default']} for {SYSTEM} does not install upstream's "
            "codex-code-mode-host-aarch64-apple-darwin, which Code Mode needs beside codex"
        )
    if not data["bundled"]:
        found.append(
            f"packages.{SYSTEM}.ai-coding-agents does not contain codex-versions.{data['default']}; "
            f"its paths are {data['bundlePaths']!r}"
        )
    return found


def main(argv: list[str]) -> int:
    static_only = "--static-only" in argv[1:]
    stage_host = "--stage-host" in argv[1:]
    workflow = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text())
    packages_nix = (ROOT / "nix/packages.nix").read_text()
    failures = static_violations(workflow, packages_nix)
    for name, wf, pn in static_mutations(workflow, packages_nix):
        if not static_violations(wf, pn):
            failures.append(f"mutation not rejected: {name}")
    justfile = (ROOT / "Justfile").read_text()
    builder = yaml.safe_load((ROOT / "electron-app/electron-builder.yml").read_text())
    failures.extend(bundle_violations(justfile, builder))
    for name, jf, eb in bundle_mutations(justfile, builder):
        if not bundle_violations(jf, eb):
            failures.append(f"mutation not rejected: {name}")
    if (ROOT / STAGE_SCRIPT).is_file():
        failures.extend(fixture_violations())
    else:
        failures.append(f"{STAGE_SCRIPT} does not exist")
    if not static_only:
        failures.extend(eval_violations())
    if stage_host:
        failures.extend(stage_host_violations())
    for line in failures:
        print(f"FAIL: {line}", file=sys.stderr)
    if failures:
        return 1
    scope = "static checks" if static_only else "static checks and evaluation"
    if stage_host:
        scope += ", and the host's ai-coding-agents staged and run without Nix"
    print(
        "ok: the macOS release bundles the prebuilt codex, self-contained with its code-mode host, "
        f"and sets timeout-minutes ({scope})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
