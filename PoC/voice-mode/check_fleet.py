# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""voice_poc_fleet_hosts_home_arpa: the prototypes point at the reorganized
fleet, and every prototype dev shell enters (VMP-M1 in
milestones/2026-11-02-Voice-Mode-Prototypes.milestones.org).

    python3 PoC/voice-mode/check_fleet.py            # every check
    python3 PoC/voice-mode/check_fleet.py --static   # only the source checks (no shells)

Source checks, over every file under PoC/voice-mode that git tracks or would
track (lock files excepted, they name no hosts):
  1. No `<host>.local` (mDNS) host name in a script, program or config file,
     and none in a README command (a fenced code block) or as a URL or
     host:port in prose. Those names also resolve to a link-local IPv6
     address first, about 1 s per connection (speech/README.md). Prose that
     explains why they are avoided may name them.
  2. No reference to high-mem-server anywhere: the hub and LLM proxy moved
     to macbook-2012.
  3. Every shell script enters its dev shell through dev-shell.sh only: no
     `nix shell nixpkgs#...`, bare `nix develop` or own `direnv exec`, which
     leave no GC root or skip the prototypes' flake.lock.
Shell checks, for each prototype flake (PoC/voice-mode and each directory
with its own flake.nix):
  4. The directory has a flake.nix and an .envrc of exactly `source_up` and
     `use flake .`; the prototype directories that need one have them.
  5. `direnv exec <dir>` enters it: VOICE_POC_SHELL names the directory,
     the repository's cargo is on PATH, on macOS DEVELOPER_DIR is the Apple
     SDK 15 (not nixpkgs' default 14.4), the shell's profile under
     <dir>/.direnv/ is a registered GC root holding the same store path as
     the profile check 6's nix develop just wrote for this flake (so it is
     this flake's current shell, not a stale one), and (except rust-call-core) uv
     is on PATH and the Python the venvs are built on is kept alive by a GC
     root of the direnv chain (<dir>/.direnv/ or PoC/voice-mode/.direnv/).
  6. The nix develop entry of dev-shell.sh (when direnv is unavailable)
     enters the same flake, its profile under
     ~/.cache/agent-harbor/voice-poc/gcroots/ was written by this entry
     (`nix develop <dir> --profile` stores the shell it realizes for the
     flake there, rewriting the link on every entry) and is a registered GC
     root, and (except rust-call-core) uv and a GC-rooted Python come with it.
  7. A script started by a relative name from its own directory
     (`cd brain && bash run.sh`, where $0 is `run.sh`) re-executes itself in
     the shell through both entries: dev-shell.sh hands `direnv exec` and
     `nix develop -c` the script's absolute path, not a bare name they would
     look up on PATH.

Exits 1 when any check fails. Nothing is mocked: it reads the real files and
enters the real shells with the real direnv and nix.
"""

from __future__ import annotations

import argparse
import os
import platform
import re
import shlex
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent  # PoC/voice-mode
REPO = HERE.parents[1]
SELF = Path(__file__).resolve()

# Directories under PoC/voice-mode that must have their own flake + .envrc
# (VMP-M1 deliverable), besides PoC/voice-mode itself.
REQUIRED_FLAKES = ["livekit", "rust-call-core", "screen-context", "wake-and-voice-id"]
# Shells with no Python of their own: the Rust call core builds a binary.
NO_PYTHON = {"rust-call-core"}

# A host name ending in .local: not a path component (~/.local/state), not a
# Python attribute (transports.local.audio), not part of a longer word.
MDNS_HOST = re.compile(r"(?<![\w/.-])[A-Za-z0-9${}_-]+\.local(?![\w./-])")
MDNS_URL = re.compile(r"://[^\s/'\"`]*\.local\b|\.local:\d")
HIGH_MEM = re.compile("high" + r"[-_ ]?mem(?:ory)?[-_ ]?server", re.IGNORECASE)
AD_HOC_SHELL = re.compile(r"\bnix\b[^\n#]*\b(shell\s+nixpkgs#|develop\b)|\bdirenv\s+exec\b")


def tracked_files() -> list[Path]:
    out = subprocess.run(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", str(HERE)],
        cwd=REPO, capture_output=True, check=True).stdout.decode()
    files = []
    for name in filter(None, out.split("\0")):
        path = REPO / name
        if path.is_file() and path.resolve() != SELF:
            files.append(path)
    return sorted(files)


def text_of(path: Path) -> str | None:
    if path.name.endswith(".lock"):
        return None
    try:
        return path.read_text()
    except UnicodeDecodeError:
        return None  # binary


def static_checks() -> list[str]:
    failures = []
    files = tracked_files()
    if len(files) < 50:
        # Guards against a git query that silently found nothing.
        failures.append(f"only {len(files)} files found under {HERE}; expected the whole prototype tree")
    for path in files:
        text = text_of(path)
        if text is None:
            continue
        rel = path.relative_to(REPO)
        markdown = path.suffix == ".md"
        in_fence = False
        for number, line in enumerate(text.splitlines(), 1):
            if markdown and line.lstrip().startswith("```"):
                in_fence = not in_fence
                continue
            where = f"{rel}:{number}: {line.strip()[:120]}"
            if MDNS_URL.search(line) or ((not markdown or in_fence) and MDNS_HOST.search(line)):
                failures.append(f".local host name: {where}")
            if HIGH_MEM.search(line):
                failures.append(f"high-mem-server reference: {where}")
            if path.suffix == ".sh" and path.name != "dev-shell.sh" and not line.lstrip().startswith("#"):
                if AD_HOC_SHELL.search(line):
                    failures.append(f"ad-hoc shell entry (use dev-shell.sh): {where}")
    return failures


def flake_dirs() -> list[Path]:
    return [HERE] + sorted(p.parent for p in HERE.glob("*/flake.nix"))


def shell_name(directory: Path) -> str:
    return "voice-mode" if directory == HERE else directory.name


def envrc_checks() -> list[str]:
    failures = []
    for name in REQUIRED_FLAKES:
        if not (HERE / name / "flake.nix").is_file():
            failures.append(f"{name}/flake.nix is missing")
    for directory in flake_dirs():
        envrc = directory / ".envrc"
        if not envrc.is_file():
            failures.append(f"{envrc.relative_to(REPO)} is missing")
            continue
        body = [line.strip() for line in envrc.read_text().splitlines()
                if line.strip() and not line.lstrip().startswith("#")]
        if body != ["source_up", "use flake ."]:
            failures.append(f"{envrc.relative_to(REPO)} is {body}, not ['source_up', 'use flake .']")
    return failures


PROBE = ("printf 'shell=%s\\nsdk=%s\\npython=%s\\nuv=%s\\ncargo=%s\\n' "
         "\"${VOICE_POC_SHELL:-}\" \"${DEVELOPER_DIR:-}\" \"${UV_PYTHON:-}\" "
         "\"$(command -v uv || true)\" \"$(command -v cargo || true)\"")


def probe(command: list[str], env: dict | None = None) -> tuple[dict, str]:
    run = subprocess.run(command, cwd=REPO, capture_output=True, text=True, env=env, timeout=1800)
    values = dict(line.split("=", 1) for line in run.stdout.splitlines() if "=" in line)
    return values, (run.stderr[-1500:] if run.returncode else "")


def store_path(path: str) -> str:
    """/nix/store/<hash>-<name>/bin/x -> /nix/store/<hash>-<name>"""
    parts = Path(path).parts
    return str(Path(*parts[:4])) if len(parts) >= 4 and parts[1:3] == ("nix", "store") else ""


def gc_roots(path: str) -> list[str]:
    run = subprocess.run(["nix-store", "--query", "--roots", path], capture_output=True, text=True)
    return [line.split(" -> ")[0] for line in run.stdout.splitlines()]


def is_registered_root(link: Path) -> bool:
    """`link` is a symlink into the store that nix counts as a GC root."""
    if not link.is_symlink() or not link.resolve().exists():
        return False
    return any(Path(r) == link or Path(r).name.startswith(link.name + "-")
               and Path(r).parent == link.parent for r in gc_roots(str(link.resolve())))


def check_shell(directory: Path, values: dict, how: str, profiles: list[Path],
                python_roots: list[Path], shell: str | None) -> list[str]:
    """`profiles`: links of which one must be a registered root resolving to
    `shell`, the store path of this flake's realized shell (None when it
    could not be established; that failure is reported by the caller);
    `python_roots`: directories one of the Python's roots must be in."""
    failures = []
    rel = directory.relative_to(REPO)
    want = shell_name(directory)
    if values.get("shell") != want:
        failures.append(f"{how} {rel}: VOICE_POC_SHELL={values.get('shell')!r}, expected {want!r}")
    if how == "direnv" and not values.get("cargo"):
        failures.append(f"{how} {rel}: cargo (the repository's shell) is not on PATH")
    if platform.system() == "Darwin" and "apple-sdk-15" not in values.get("sdk", ""):
        failures.append(f"{how} {rel}: DEVELOPER_DIR={values.get('sdk')!r} is not the Apple SDK 15")
    rooted = [p for p in profiles if is_registered_root(p)]
    if not rooted:
        failures.append(f"{how} {rel}: no registered GC root among {[str(p) for p in profiles]}")
    elif shell and not any(str(p.resolve()) == shell for p in rooted):
        failures.append(f"{how} {rel}: the GC-rooted profile(s) {[str(p.resolve()) for p in rooted]} "
                        f"do not hold this flake's shell {shell}")
    if want in NO_PYTHON:
        return failures
    if not values.get("uv"):
        failures.append(f"{how} {rel}: uv is not on PATH")
    python = store_path(values.get("python", ""))
    if not python:
        failures.append(f"{how} {rel}: UV_PYTHON={values.get('python')!r} is not a Nix store path")
    else:
        roots = gc_roots(python)
        if not any(str(r).startswith(str(d) + "/") for r in roots for d in python_roots):
            failures.append(f"{how} {rel}: the shell's Python {python} has no GC root in "
                            f"{[str(d) for d in python_roots]} (roots: {roots})")
    return failures


def direnv_allowed(directory: Path) -> bool:
    run = subprocess.run(["direnv", "status", "--json"], cwd=directory, capture_output=True, text=True)
    return f'"path": "{directory}/.envrc"' in run.stdout and re.search(
        r'"foundRC":\s*\{\s*"allowed":\s*0,', run.stdout) is not None


def shell_checks() -> list[str]:
    failures = []
    gcroots = Path(os.environ.get("VOICE_POC_GCROOTS", Path.home() / ".cache/agent-harbor/voice-poc/gcroots"))
    for directory in flake_dirs():
        rel = directory.relative_to(REPO)
        print(f"  entering {rel} ...", flush=True)
        allowed = direnv_allowed(directory)
        if not allowed:
            failures.append(f"direnv has not allowed {rel}/.envrc: run `direnv allow {rel}`")
        else:
            direnv_values, error = probe(["direnv", "exec", str(directory), "bash", "-c", PROBE])
            if error:
                failures.append(f"direnv exec {rel} failed: {error}")
        # The fallback entry, exactly as the run.sh scripts reach it. Its
        # `nix develop <dir> --profile` writes the flake's realized shell to
        # the profile, so that store path is the reference for both entries.
        script = (f"source {shlex.quote(str(HERE / 'dev-shell.sh'))}; "
                  f"voice_poc_dev_shell {shlex.quote(str(directory))} bash -c {shlex.quote(PROBE)}")
        env = {k: v for k, v in os.environ.items() if k not in ("VOICE_POC_SHELL", "VOICE_POC_SHELL_ENTERING")}
        env["VOICE_POC_NO_DIRENV"] = "1"
        profile = gcroots / shell_name(directory)
        started = time.time()
        values, error = probe(["bash", "-c", script], env)
        if error:
            failures.append(f"nix develop entry of {rel} failed: {error}")
        # 1 s of slack for file systems with coarse timestamps.
        shell = None
        if profile.is_symlink() and profile.lstat().st_mtime >= started - 1:
            shell = str(profile.resolve())
        else:
            failures.append(f"nix develop {rel}: {profile} was not written by this entry, "
                            "so this flake's shell is unknown")
        if allowed:
            chain = [directory / ".direnv"] + ([HERE / ".direnv"] if directory != HERE else [])
            failures += check_shell(directory, direnv_values, "direnv",
                                    sorted((directory / ".direnv").glob("flake-profile-*[!c]")), chain, shell)
        failures += check_shell(directory, values, "nix develop", [profile], [gcroots], shell)
    return failures


# Check 7's probe script: enters PoC/voice-mode's shell the way every run.sh
# does, then reports the shell it found itself in.
RELATIVE_SCRIPT = """#!/usr/bin/env bash
set -euo pipefail
source {dev_shell}
voice_poc_dev_shell {flake} "$0" "$@"
printf 'shell=%s\\n' "${{VOICE_POC_SHELL:-}}"
"""


def relative_script_checks() -> list[str]:
    failures = []
    entries = [("nix develop", {"VOICE_POC_NO_DIRENV": "1"})]
    if direnv_allowed(HERE):
        entries.insert(0, ("direnv", {}))
    with tempfile.TemporaryDirectory(prefix="voice-poc-relative-") as scratch:
        script = Path(scratch) / "run.sh"
        script.write_text(RELATIVE_SCRIPT.format(dev_shell=shlex.quote(str(HERE / "dev-shell.sh")),
                                                 flake=shlex.quote(str(HERE))))
        script.chmod(0o755)  # as git checks out every run.sh
        for how, extra in entries:
            print(f"  bash run.sh through {how} ...", flush=True)
            env = {k: v for k, v in os.environ.items() if k not in ("VOICE_POC_SHELL", "VOICE_POC_SHELL_ENTERING")}
            env.update(extra)
            # Relative on purpose: `bash run.sh` from the script's directory.
            run = subprocess.run(["bash", "run.sh"], cwd=scratch, capture_output=True, text=True,
                                 env=env, timeout=1800)
            if run.returncode or "shell=voice-mode" not in run.stdout.splitlines():
                failures.append(f"`bash run.sh` from its own directory did not re-enter through {how} "
                                f"(exit {run.returncode}): {run.stderr[-600:]}")
    return failures


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--static", action="store_true", help="only the source checks; do not enter the shells")
    args = ap.parse_args(argv)
    sections = [("no .local / high-mem-server defaults, no ad-hoc shells", static_checks),
                ("flake.nix + .envrc per prototype", envrc_checks)]
    if not args.static:
        sections.append(("every dev shell enters, GC-rooted", shell_checks))
        sections.append(("a script run by a relative name re-enters", relative_script_checks))
    failed = 0
    for title, check in sections:
        print(f"{title}:", flush=True)
        failures = check()
        for failure in failures:
            print(f"  FAIL {failure}")
        if not failures:
            print("  ok")
        failed += len(failures)
    print("PASS" if not failed else f"FAIL: {failed} problem(s)")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
