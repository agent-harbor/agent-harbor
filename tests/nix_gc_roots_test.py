#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Release build outputs must survive a garbage collection until they are copied.

Release dry run 41948982353 failed `cp: cannot stat .../ah-portable-release/bin/ah`:
the stager built its outputs with `--no-link`, and something collected the first one
while the others built. Each case runs against the real Nix store, with tiny fixture
paths this test creates and only ever deletes by exact path.

`unrooted_path_is_deleted_rooted_path_is_kept` needs no mock. The stager and recipe cases
need one: a `nix` executable first on PATH (`STUB_NIX`) that maps each flake attribute
to a fixture store path, so they do not compile the release closure (hours and tens of
GB) to reach a `cp` that needs only a path. It runs the real `nix build` on that path
with the caller's own arguments, then models the collection with a real
`nix-store --delete`: refused if the caller rooted the output, as a collector would skip
it, and effective otherwise. Everything after the build, the scripts' copying included,
is the production code.
"""

from __future__ import annotations

import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import traceback
import uuid


ROOT = Path(__file__).resolve().parents[1]
RELEASE_WORKFLOW = ROOT / ".github/workflows/release.yml"
NIX_STORE = shutil.which("nix-store")
NIX = shutil.which("nix")
# Not the cost of these commands, which is seconds. On a host short of space each Nix
# command can wait minutes for the collector's lock or run an automatic collection
# itself: on m4 with /nix under `min-free`, one `nix-store --add` waited over two minutes,
# and a stager makes three add, build and delete rounds.
COMMAND_TIMEOUT_SECONDS = 1800

STUB_NIX = """#!/usr/bin/env bash
# Test-only: see the test header. The store path never enters this process's
# environment: Nix's collector treats a path in a live environment as a root.
set -euo pipefail
case " $* " in
*" build "*) ;;
*) exec "$AH_TEST_REAL_NIX" "$@" ;;
esac
if [[ -n "${AH_TEST_NIX_BUILD_FAILS:-}" ]]; then
  echo "fixture: nix build failed" >&2
  exit 1
fi
installable=
arguments=()
for argument in "$@"; do
  case "$argument" in
  .\\#*) installable="$argument" ;;
  *) arguments+=("$argument") ;;
  esac
done
attribute="${installable##*.}"
attribute="${attribute#\\#}"
fixture="$AH_TEST_FIXTURES/$attribute"
# The path has no root between `--add` and the build, so a collection already running
# on a host short of space can take it in that gap. Add it again in that case only: a
# build that fails while the path is still valid is a real failure.
attempt=0
while :; do
  attempt=$((attempt + 1))
  output="$("$AH_TEST_NIX_STORE" --add "$fixture")"
  status=0
  "$AH_TEST_REAL_NIX" "${arguments[@]}" "$output" >/dev/null || status=$?
  [[ "$status" -ne 0 ]] || break
  if ((attempt >= 5)) || "$AH_TEST_NIX_STORE" --check-validity "$output" 2>/dev/null; then
    exit "$status"
  fi
done
echo "$output" >>"$AH_TEST_RECORD"
# The collection the release run met: after the build returned, before the copy.
# A caller that rooted its output has this refused. When it is NOT refused the
# caller's root did not hold, and the only symptom the caller can report is a
# missing file several steps later ("Missing executable .../bin/ah"), which says
# nothing about why. So say it here, where the state still exists.
roots="$("$AH_TEST_NIX_STORE" --query --roots "$output" 2>/dev/null | tr '\n' ' ')" || roots=
if "$AH_TEST_NIX_STORE" --delete "$output" >/dev/null 2>&1; then
  {
    echo "stub: --delete SUCCEEDED on $output -- the caller's root did not hold"
    echo "stub: roots this client could see: ${roots:-<none>}"
    echo "stub: a root the daemon cannot resolve is ignored without a word"
    echo "stub: (private /tmp -- see the note in scripts/lib/nix-gc-roots.sh)"
  } >&2
fi
echo "$output"
"""


class Sandbox:
    """A scratch tree with a copy of the sources under test and fixture store paths."""

    def __init__(self, temporary):
        # Canonical, so no case depends on the symlink behaviour tested elsewhere.
        self.base = Path(temporary).resolve()
        self.tree = self.base / "tree"
        self.fixtures = self.base / "fixtures"
        self.record = self.base / "built-paths"
        self.bin = self.base / "bin"
        self.tmp = self.base / "tmp"
        for directory in (self.tree, self.fixtures, self.bin, self.tmp):
            directory.mkdir()
        self.record.touch()
        # The file names make each fixture store path unique to this run, so no
        # other root or user can hold it and the deletes touch nothing else.
        self.run_id = uuid.uuid4().hex
        shutil.copytree(ROOT / "scripts", self.tree / "scripts", symlinks=True)
        shutil.copy2(ROOT / "Justfile", self.tree / "Justfile")
        stub = self.bin / "nix"
        stub.write_text(STUB_NIX)
        stub.chmod(0o755)

    def environment(self, **extra):
        environment = {key: value for key, value in os.environ.items()
                       if key not in ("BASH_ENV", "AH_PLATFORM_DIR", "AH_BUILD_CHANNEL")}
        environment.update({
            "PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}",
            "TMPDIR": str(self.tmp),
            "AH_TEST_REAL_NIX": NIX,
            "AH_TEST_NIX_STORE": NIX_STORE,
            "AH_TEST_FIXTURES": str(self.fixtures),
            "AH_TEST_RECORD": str(self.record),
            # Run recipes in this shell's environment, not a real dev-shell entry.
            "IN_NIX_SHELL": "impure",
        })
        environment.update(extra)
        return environment

    def fixture(self, attribute, *files):
        for name in files:
            path = self.fixtures / attribute / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f"#!/bin/sh\n# {self.run_id} {attribute} {name}\n")
            path.chmod(0o755)

    def run(self, command, *, expected=0, **extra):
        result = subprocess.run(command, cwd=self.tree, env=self.environment(**extra), text=True,
                                capture_output=True, timeout=COMMAND_TIMEOUT_SECONDS)
        if expected is not None and result.returncode != expected:
            raise AssertionError(f"{command} exited {result.returncode}, expected {expected}\n"
                                 f"{result.stdout}\n{result.stderr}")
        return result

    def built_paths(self):
        return self.record.read_text().split()

    def recipe(self, name, **kwargs):
        return self.run(["just", "--justfile", str(self.tree / "Justfile"),
                         "--working-directory", str(self.tree), name], **kwargs)

    def cleanup_store(self):
        """Drop what this run added; each is unique to it and now unrooted."""
        # One call: every delete scans the host's roots, which is slow on a large store.
        outputs = [output for output in set(self.built_paths()) if is_valid(output)]
        if outputs:
            subprocess.run([NIX_STORE, "--delete", *outputs], capture_output=True, check=False)


def is_valid(path):
    return subprocess.run([NIX_STORE, "--check-validity", path], capture_output=True, check=False).returncode == 0


def sandbox_parent():
    """Where a sandbox may live: a path the Nix *daemon* can resolve.

    A sandbox holds the out-links whose indirect roots the daemon reads, so it
    cannot live in TMPDIR. Under `nix develop` TMPDIR is /tmp/nix-shell.XXXXXX,
    and every self-hosted runner here is a systemd service with PrivateTmp=yes
    whose /tmp the daemon cannot see. A root it cannot resolve is ignored without
    a word, so a rooted path stays collectable and the two cases that exercise
    the real mechanism fail with "the caller's root did not hold" -- which is
    what they did, from /tmp/nix-shell.dXqXIA, in `lint` job 128815734438.
    `target/` is a real path on the host and is gitignored.
    """
    parent = ROOT / "target"
    parent.mkdir(parents=True, exist_ok=True)
    return parent


def unrooted_path_is_deleted_rooted_path_is_kept(sandbox):
    """The mechanism itself, on the real helper and the real `nix build`."""
    sandbox.fixture("mechanism", "bin/tool")
    source = sandbox.fixtures / "mechanism"

    def add():
        return subprocess.run([NIX_STORE, "--add", str(source)], check=True, capture_output=True,
                              text=True).stdout.strip()

    # No root: the store path is gone after a delete, as a collection removes it. A
    # collection already running can take it first, which proves the same thing.
    output = add()
    with open(sandbox.record, "a") as record:
        record.write(output + "\n")
    subprocess.run([NIX, "--extra-experimental-features", "nix-command flakes", "build", output,
                    "--no-link"], check=False, capture_output=True)
    subprocess.run([NIX_STORE, "--delete", output], check=True, capture_output=True)
    assert not is_valid(output), "an unrooted path survived deletion"

    # Rooted through the helper: refused while the shell lives, free once it exits. The
    # validity check belongs inside the shell: once it exits the path has no root, and a
    # collection already running on this host may take it at any moment. The loop closes
    # the same gap between `--add` and the build as STUB_NIX.
    script = f"""
set -euo pipefail
source {sandbox.tree}/scripts/lib/nix-gc-roots.sh
ah_nix_gc_roots_begin
for attempt in 1 2 3 4 5; do
  "$AH_TEST_NIX_STORE" --add {source} >/dev/null
  if ah_nix_build_rooted fixture {output} >/dev/null; then
    break
  fi
  if ((attempt == 5)) || "$AH_TEST_NIX_STORE" --check-validity {output} 2>/dev/null; then
    echo "the helper could not build a valid path" >&2
    exit 71
  fi
done
if "$AH_TEST_NIX_STORE" --delete {output} >/dev/null 2>&1; then
  echo "the store deleted a rooted path" >&2
  exit 70
fi
"$AH_TEST_NIX_STORE" --check-validity {output}
printf '%s' "$AH_NIX_GC_ROOTS_DIR" >"$AH_TEST_ROOTS_RECORD"
"""
    roots_record = sandbox.base / "roots-dir"
    # The real nix, not the stub: this case is about the helper alone.
    environment = sandbox.environment(AH_TEST_ROOTS_RECORD=str(roots_record),
                                      PATH=os.environ["PATH"])
    subprocess.run(["bash", "-c", script], env=environment, check=True, cwd=sandbox.tree)
    assert not Path(roots_record.read_text()).exists(), "the trap left the roots directory behind"
    # Refused if the root outlived the shell; a path a collection already took deletes cleanly.
    subprocess.run([NIX_STORE, "--delete", output], check=True, capture_output=True)
    assert not is_valid(output), "the root outlived the shell that held it"


def roots_live_where_the_daemon_can_resolve_them(sandbox):
    """`--out-link` records an *indirect* root -- a link under
    /nix/var/nix/gcroots/auto pointing at the out-link -- and the daemon resolves it
    when it decides what is live. A root it cannot resolve is ignored without a
    word. A systemd service with `PrivateTmp=yes`, which is every self-hosted runner
    here, has its own /tmp, so a root in TMPDIR is dangling for the daemon and the
    output is collectable the moment the build returns. Proven on gpu-server-001:
    run inside `systemd-run -p PrivateTmp=yes`, `nix-store --delete` took a rooted
    path; run outside it, the same delete was refused. So the roots belong under the
    tree, never in TMPDIR.
    """
    sandbox.fixture("mechanism", "bin/tool")
    record = sandbox.base / "roots-dir"
    reported = sandbox.base / "daemon-roots"
    script = f"""
set -euo pipefail
source {sandbox.tree}/scripts/lib/nix-gc-roots.sh
ah_nix_gc_roots_begin
[[ -d "$AH_NIX_GC_ROOTS_DIR" ]]
printf '%s' "$AH_NIX_GC_ROOTS_DIR" >"$AH_TEST_ROOTS_RECORD"
added="$("$AH_TEST_NIX_STORE" --add {sandbox.fixtures}/mechanism)"
built="$(ah_nix_build_rooted fixture "$added")"
echo "$built" >>"$AH_TEST_RECORD"
# The daemon resolves indirect roots, so ask it: an out-link it cannot see
# yields nothing here, which is the whole failure this case exists to catch.
"$AH_TEST_NIX_STORE" --query --roots "$built" >"$AH_TEST_DAEMON_ROOTS"
"""
    sandbox.run(["bash", "-c", script], AH_TEST_ROOTS_RECORD=str(record),
                AH_TEST_DAEMON_ROOTS=str(reported))
    daemon_roots = reported.read_text().strip()
    assert daemon_roots, (
        "the daemon reported no root for the path the helper had just rooted, so the "
        "out-link is at a path it cannot resolve (a private /tmp): see the note in "
        "scripts/lib/nix-gc-roots.sh"
    )
    roots = Path(record.read_text())
    assert roots.parent == sandbox.tree / "target", f"roots went to {roots}, not <tree>/target"
    assert sandbox.tmp not in roots.parents, f"roots went to TMPDIR ({sandbox.tmp}): {roots}"
    assert not list(sandbox.tmp.glob("ah-nix-gc-roots.*")), "a roots directory was left in TMPDIR"
    assert not roots.exists(), "the trap left the roots directory behind"


JOB_ROOTS_VARIABLE = "AH_NIX_JOB_GC_ROOTS_DIR"


def job_roots_outlive_the_recipe(sandbox):
    """With a job-scoped roots directory, a root outlives the shell that made it.

    Release dry run 44885723023 built `onnxruntime-portable` in "Build Electron
    App", lost it to an auto-GC once that recipe's EXIT trap dropped the root,
    and rebuilt the same derivation in "Package CLI tarball" (38 min). A job that
    exports AH_NIX_JOB_GC_ROOTS_DIR owns the roots and removes them itself, so the
    helper must use that directory and must not remove it.
    """
    sandbox.fixture("mechanism", "bin/tool")
    job_roots = sandbox.tree / "target" / "job-roots"
    job_roots.mkdir(parents=True)
    record = sandbox.base / "roots-dir"
    script = f"""
set -euo pipefail
source {sandbox.tree}/scripts/lib/nix-gc-roots.sh
ah_nix_gc_roots_begin
printf '%s' "$AH_NIX_GC_ROOTS_DIR" >"$AH_TEST_ROOTS_RECORD"
added="$("$AH_TEST_NIX_STORE" --add {sandbox.fixtures}/mechanism)"
built="$(ah_nix_build_rooted fixture "$added")"
echo "$built" >>"$AH_TEST_RECORD"
"""
    try:
        # The real nix, not the stub: this case is about the helper alone.
        sandbox.run(["bash", "-c", script], AH_TEST_ROOTS_RECORD=str(record),
                    PATH=os.environ["PATH"], **{JOB_ROOTS_VARIABLE: str(job_roots)})
        assert Path(record.read_text()) == job_roots, (
            f"the helper rooted into {record.read_text()}, not the job's {job_roots}")
        assert job_roots.is_dir(), "the recipe removed the job's roots directory"
        [output] = sandbox.built_paths()
        # The next step's view: the recipe has exited, its root must still hold.
        deleted = subprocess.run([NIX_STORE, "--delete", output], capture_output=True, check=False)
        assert deleted.returncode != 0 and is_valid(output), (
            "the store deleted an output the job still roots")
    finally:
        # The job's final step releases the roots, and so does this case, so that
        # cleanup_store can drop the fixture path.
        shutil.rmtree(job_roots, ignore_errors=True)
    subprocess.run([NIX_STORE, "--delete", output], check=True, capture_output=True)
    assert not is_valid(output), "the output outlived the job's roots"


def job_roots_directory_is_validated(sandbox):
    """A job roots directory the daemon may not resolve is refused, not used."""
    sandbox.fixture("mechanism", "bin/tool")
    real = sandbox.tree / "target" / "job-roots"
    real.mkdir(parents=True)
    link = sandbox.tree / "target" / "job-roots-link"
    link.symlink_to(real)
    for value, why in (
        ("target/job-roots", "a relative path"),
        (str(sandbox.tree / "target" / "missing"), "a missing directory"),
        (str(link), "a symlinked directory"),
        (str(sandbox.tmp), "TMPDIR, which may be private to the runner service"),
    ):
        result = sandbox.run(
            ["bash", "-c", f"source {sandbox.tree}/scripts/lib/nix-gc-roots.sh; ah_nix_gc_roots_begin"],
            expected=None, PATH=os.environ["PATH"], **{JOB_ROOTS_VARIABLE: value})
        assert result.returncode != 0, f"ah_nix_gc_roots_begin accepted {why}: {value}"


RELEASE_JOB_ROOTS_HOLD = "Hold Nix GC roots for the job"
RELEASE_JOB_ROOTS_RELEASE = "Release the job's Nix GC roots"


def workflow_job(text, name):
    lines = text.splitlines()
    start = lines.index(f"  {name}:")
    end = start + 1
    while end < len(lines) and not (lines[end].strip() and len(lines[end]) - len(lines[end].lstrip()) <= 2):
        end += 1
    return lines[start:end]


def workflow_steps(job_lines):
    """(name, text) per step of a job, in order."""
    steps = []
    for line in job_lines:
        if line.startswith("      - "):
            steps.append([line])
        elif steps:
            steps[-1].append(line)
    named = []
    for step in steps:
        text = "\n".join(step)
        match = re.search(r"^      - name: (.+)$|^        name: (.+)$", text, flags=re.MULTILINE)
        named.append(((match.group(1) or match.group(2)).strip() if match else "", text))
    return named


def macos_release_job_roots_its_outputs_across_steps(sandbox):
    """The macOS release job holds its Nix outputs' roots from build to package.

    "Build Electron App" and "Package CLI tarball" both run
    `build-onnxruntime-portable-darwin`; the second must find the first's output.
    """
    del sandbox
    steps = workflow_steps(workflow_job(RELEASE_WORKFLOW.read_text(), "build-macos"))
    names = [name for name, _ in steps]
    for name in (RELEASE_JOB_ROOTS_HOLD, RELEASE_JOB_ROOTS_RELEASE, "Build Electron App",
                 "Package CLI tarball", "Reclaim runner disk space"):
        assert names.count(name) == 1, f"build-macos must have exactly one step {name!r}: {names}"
    hold = names.index(RELEASE_JOB_ROOTS_HOLD)
    release = names.index(RELEASE_JOB_ROOTS_RELEASE)
    assert names.index("Reclaim runner disk space") < hold < names.index("Build Electron App"), (
        f"{RELEASE_JOB_ROOTS_HOLD!r} must run after the reclamation and before the first Nix build")
    assert release == len(names) - 1, f"{RELEASE_JOB_ROOTS_RELEASE!r} must be the job's last step"
    hold_text = steps[hold][1]
    release_text = steps[release][1]
    assert "if:" not in hold_text and "continue-on-error" not in hold_text, (
        f"{RELEASE_JOB_ROOTS_HOLD!r} must run unconditionally and fail the job")
    assert f'{JOB_ROOTS_VARIABLE}=' in hold_text and '>> "$GITHUB_ENV"' in hold_text, (
        f"{RELEASE_JOB_ROOTS_HOLD!r} must export {JOB_ROOTS_VARIABLE} to later steps")
    # Under the checkout, which the daemon can resolve; never RUNNER_TEMP or /tmp.
    assert '"$GITHUB_WORKSPACE/target/' in hold_text and "RUNNER_TEMP" not in hold_text \
        and "/tmp" not in hold_text, f"{RELEASE_JOB_ROOTS_HOLD!r} must root under the checkout"
    assert "if: always()" in release_text and JOB_ROOTS_VARIABLE in release_text, (
        f"{RELEASE_JOB_ROOTS_RELEASE!r} must always remove {JOB_ROOTS_VARIABLE}")
    # The removal stays inside the checkout: the hold step refuses a symlinked
    # `target`, and the release step removes only the path the hold step made.
    assert '[[ -L "$GITHUB_WORKSPACE/target" ]]' in hold_text, (
        f"{RELEASE_JOB_ROOTS_HOLD!r} must refuse a symlinked target directory")
    assert 'expected="$(cd "$GITHUB_WORKSPACE" && pwd -P)/target/ah-job-nix-gc-roots"' in release_text \
        and '[[ "$roots" != "$expected" ]]' in release_text and 'rm -rf -- "${roots:?}"' in release_text, (
        f"{RELEASE_JOB_ROOTS_RELEASE!r} must remove only the hold step's directory")
    for name, text in steps[hold + 1:release]:
        assert JOB_ROOTS_VARIABLE not in text, f"step {name!r} overrides {JOB_ROOTS_VARIABLE}"
    # Both steps reach the recipe, and the recipe roots through the helper.
    justfile = (ROOT / "Justfile").read_text()
    assert "just build-onnxruntime-portable-darwin" in (ROOT / "scripts/build-macos-electron-app.sh").read_text()
    assert re.search(r"^package-macos-cli-tarball: .*\bbuild-onnxruntime-portable-darwin\b", justfile,
                     flags=re.MULTILINE), "package-macos-cli-tarball must stage onnxruntime-portable"
    recipe = justfile.split("\nbuild-onnxruntime-portable-darwin:\n", 1)[1].split("\n\n", 1)[0]
    assert "ah_nix_gc_roots_begin" in recipe and "ah_nix_build_rooted onnxruntime-portable" in recipe, (
        "build-onnxruntime-portable-darwin must root its output through scripts/lib/nix-gc-roots.sh")


def electron_stager_survives_collection(sandbox):
    if platform.system() != "Linux":
        # `stage-electron-linux-portable-cli.sh` stages
        # `target/x86_64-unknown-linux-gnu/release` from the musl portable
        # derivations, and unlike the macOS recipes below it does not refuse to
        # run elsewhere -- so off Linux it tries to build Linux binaries and
        # hangs until this test's 1800-second timeout, failing the whole suite.
        # Skipped symmetrically with `macos_recipes_survive_collection`; the
        # source scan (`release_sources_have_no_unrooted_build`) still covers
        # the contract this case checks at runtime.
        print("  skipped: the Linux portable stager only runs on Linux; the source scan still covers it")
        return
    # `oq` and `ah-mcp-connector` have no build channel, so the stager selects
    # `oq-portable` and `ah-mcp-connector-portable` in either channel, which is
    # also the name this fixture gives them.
    binaries = ("ah", "ah-fs-snapshots-daemon", "ah-mcp-connector", "llm-api-proxy", "oq")
    for binary in binaries:
        sandbox.fixture(f"{binary}-portable", f"bin/{binary}")
    sandbox.run(["bash", "scripts/stage-electron-linux-portable-cli.sh"])
    destination = sandbox.tree / "target/x86_64-unknown-linux-gnu/release"
    for binary in binaries:
        assert (destination / binary).is_file(), f"{binary} was not staged"
    assert len(sandbox.built_paths()) == len(binaries), sandbox.built_paths()
    leftovers = (list((sandbox.tree / "target").glob("ah-nix-gc-roots.*"))
                 + list(sandbox.tmp.glob("ah-nix-gc-roots.*")))
    assert not leftovers, f"roots directory left behind: {leftovers}"


def macos_recipes_survive_collection(sandbox):
    if platform.system() != "Darwin":
        print("  skipped: these recipes refuse to run off macOS; the source scan still covers them")
        return
    triple = f"{'aarch64' if platform.machine() == 'arm64' else 'x86_64'}-apple-darwin"
    sandbox.fixture("ai-coding-agents", "bin/codex", "bin/codex-acp", "bin/claude-code-acp")
    sandbox.fixture("sandbox-tools-portable", "bin/tool", "lib/library")
    sandbox.fixture("onnxruntime-portable", "lib/libonnxruntime.dylib")
    sandbox.recipe("build-ai-agents-darwin")
    assert (sandbox.tree / f"target/{triple}/release/codex").is_file()
    sandbox.recipe("build-sandbox-tools-darwin")
    assert (sandbox.tree / "nix-out/sandbox-tools/bin/tool").is_file(), "sandbox-tools bin was not staged"
    assert (sandbox.tree / "nix-out/sandbox-tools/lib/library").is_file(), "sandbox-tools lib was not staged"
    sandbox.recipe("build-onnxruntime-portable-darwin")
    assert (sandbox.tree / "nix-out/onnxruntime/lib/libonnxruntime.dylib").is_file()


def macos_recipes_fail_when_the_build_fails(sandbox):
    """An empty build result must stop the recipe, not reach `cp -r "$empty/bin"`."""
    if platform.system() != "Darwin":
        print("  skipped: these recipes refuse to run off macOS")
        return
    for recipe in ("build-ai-agents-darwin", "build-sandbox-tools-darwin", "build-onnxruntime-portable-darwin"):
        result = sandbox.recipe(recipe, expected=None, AH_TEST_NIX_BUILD_FAILS="1")
        assert result.returncode != 0, f"{recipe} succeeded after its nix build failed"
    assert not (sandbox.tree / "nix-out/sandbox-tools/bin").exists(), "the host's /bin was staged as sandbox-tools"


# `nix build` sites whose output is unrooted, and why each may stay that way. The
# release workflow reaches none of them. Anything new must be rooted or listed here.
UNROOTED_ALLOWED = {
    # CI's package publisher (nix-ci.yml), not the release pipeline.
    "scripts/nix-pkg-build.sh",
    # Ad-hoc developer cross-compile, "NO LONGER part of the critical path".
    "scripts/cross-compile/aarch64-linux.sh",
    # Developer tools and test runners.
    "scripts/repin-webui-deps.sh",
    "scripts/test-ah-migrate-reproducibility.sh",
    "scripts/probe_agent_credential_switch.py",
    "scripts/capture-agent-archives.sh",
    "scripts/dev-vm/prepare.sh",
    "scripts/dev-vm/stage1-toolchain.sh",
    "scripts/dev-vm/stage2-project.sh",
    "scripts/dev-vm/stage3-starting-point.sh",
    # Local documentation docsets.
    "scripts/local-docs/build-linux-manpages-docset",
    "scripts/local-docs/build-python-docsets",
}


# Justfile recipes outside the `test-*` namespace with an unrooted build. The agent
# matrix is a local test environment; release.yml does not reach it.
UNROOTED_ALLOWED_RECIPES = {"agent-matrix-env"}


def unrooted_flag(line):
    """Either flag alone: a build split over lines names `nix` on a different one."""
    return ("--no-link" in line or "--no-out-link" in line) and not line.lstrip().startswith("#")


def release_sources_have_no_unrooted_build(sandbox):
    del sandbox
    offenders = []
    for path in sorted((ROOT / "scripts").rglob("*")):
        relative = path.relative_to(ROOT).as_posix()
        if not path.is_file() or relative in UNROOTED_ALLOWED or path.suffix == ".md":
            continue
        try:
            text = path.read_text()
        except UnicodeDecodeError:
            continue
        for number, line in enumerate(text.splitlines(), 1):
            if unrooted_flag(line):
                offenders.append(f"{relative}:{number}: {line.strip()}")
    for number, line in enumerate(RELEASE_WORKFLOW.read_text().splitlines(), 1):
        if unrooted_flag(line):
            offenders.append(f"{RELEASE_WORKFLOW.relative_to(ROOT).as_posix()}:{number}: {line.strip()}")
    # A recipe is release-reachable when it stages from Nix; the test recipes
    # (`test-*` and their helpers) keep their own lifetime and are exempt.
    recipe = None
    for number, line in enumerate((ROOT / "Justfile").read_text().splitlines(), 1):
        match = re.match(r"^([a-zA-Z][\w-]*)(?: [^:=]*)?:(?!=)", line)
        if match:
            recipe = match.group(1)
        if unrooted_flag(line) and not (recipe or "").startswith("test-") and recipe not in UNROOTED_ALLOWED_RECIPES:
            offenders.append(f"Justfile:{number} ({recipe}): {line.strip()}")
    assert not offenders, "unrooted `nix build` outside the allowlist:\n" + "\n".join(offenders)


def main():
    if NIX is None or NIX_STORE is None:
        print("nix is required")
        return 1
    failed = 0
    for case in (unrooted_path_is_deleted_rooted_path_is_kept,
                 roots_live_where_the_daemon_can_resolve_them, job_roots_outlive_the_recipe,
                 job_roots_directory_is_validated, macos_release_job_roots_its_outputs_across_steps,
                 electron_stager_survives_collection,
                 macos_recipes_survive_collection, macos_recipes_fail_when_the_build_fails,
                 release_sources_have_no_unrooted_build):
        with tempfile.TemporaryDirectory(prefix="ah-nix-gc-roots-test-",
                                         dir=sandbox_parent()) as temporary:
            sandbox = Sandbox(temporary)
            try:
                case(sandbox)
            except Exception:
                failed += 1
                traceback.print_exc()
                print(f"FAIL {case.__name__}")
            else:
                print(f"PASS {case.__name__}")
            finally:
                sandbox.cleanup_store()
    print(f"Nix GC roots {'FAILED' if failed else 'passed'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
