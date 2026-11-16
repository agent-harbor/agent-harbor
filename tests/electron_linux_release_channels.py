#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Exercise the real x64 portable selector, Nix wrapper and derivation closures.

The Linux CLI stager's Background Process selection is checked the same way,
for x64 and arm64 (BPP-M2).

An isolated, genuinely committed Git snapshot includes the current working-tree
changes and the exact platform gitlink/checkout. No source revision, Nix command,
derivation, channel-bearing Cargo graph or recipe is mocked. Inspection uses the
production selector's non-building mode; it does not claim release binaries were
compiled or executed. All Git writes are confined to the disposable snapshot.
It is a separate git-init repository, not a product worktree. Its fixture-only
commits use an owned empty hooks directory; product Git hooks are unchanged.

BPP-M2h adds two cases for the regressions release dry run 41732659870 found:

* `release_platform_source_is_local` commits a fixture platform revision that
  GitHub cannot serve and evaluates the release selection with every proxy
  variable pointing at a closed local port. It needs one fault injector: a
  `nix` executable placed first on PATH that, before the first non-prefetch
  Nix call, deletes the fixture's freshly authenticated, unrooted source path
  from the store with `nix-store --delete`, then runs the real Nix unchanged.
  This models what the dry run's ephemeral runner showed (the source was not
  valid when the release evaluation started) on a host whose store would
  otherwise still hold it; nothing else can make this host's store lose one
  path without a store-wide garbage collection. It deletes only the
  fixture's unique path and fails the case if it cannot.
* `release_staging_runs_before_webui_embed` replays every release.yml job
  that stages the Electron x64 CLI, in workflow order. A WebUI embed step is
  modelled by its index effect alone: one file in webui/app/dist/client/ and
  the exact `git add --force` line read from scripts/build-webui-csr-embed.sh.
  Building the real bundle takes minutes and network, and only the index
  change reaches the release guard. Staging runs the real recipe.

BPP-M2l adds `docker_amd64_reuses_build_linux_cli`: release.yml's Docker
amd64 job must wait for build-linux and only receive the image it built, and
in a snapshot after the same modelled embed, the image's only CLI derivation
must be the one the Nix-bundler `agent-harbor` package builds. A second,
different modelled bundle must change that derivation, which is why the image
is built in the job that built the CLI. Nix evaluation and Git are real.
"""

from __future__ import annotations

from contextlib import contextmanager
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import traceback
import uuid


ROOT = Path(__file__).resolve().parents[1]
BASE_OUTPUTS = ("ah-portable", "ah-fs-snapshots-daemon-portable", "llm-api-proxy-portable")
SELECTOR = "scripts/stage-electron-linux-portable-cli.sh"
SHIM = "scripts/nix-override-shim.sh"
RECIPE = "stage-electron-linux-portable-cli-x64"
WORKFLOW = ".github/workflows/release.yml"
EMBED_SCRIPT = "scripts/build-webui-csr-embed.sh"
# Recipes whose step embeds the WebUI (`release-docker-image` depends on the
# embed) and recipes whose step stages the release portable CLI.
EMBED_RECIPES = ("build-webui-csr-embed", "release-docker-image")
STAGING_RECIPES = ("build-electron-linux-x64", RECIPE)
# Every proxy variable curl reads, pointed at the discard port, which nothing
# listens on: any download Nix attempts fails at once and never leaves the host.
NO_NETWORK = {name: "http://127.0.0.1:9" for name in
              ("http_proxy", "https_proxy", "all_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY")}
COLLECTOR = """#!/usr/bin/env bash
# Test-only fault injector (see the test header): collect the fixture source
# once, before the first flake evaluation or build that is neither the shim's
# fetchTree prefetch nor Just's `nix develop` entry into the dev shell.
# The path arrives split in two: Nix's collector treats a store path found in
# any live process environment as a root, and would refuse to delete it.
set -euo pipefail
collect="$AH_TEST_STORE_DIR/$AH_TEST_COLLECT_BASENAME"
case " $* " in
*" --impure --expr "* | *" develop "*) ;;
*" eval "* | *" build "*)
  if [[ ! -e "$AH_TEST_COLLECTED" ]]; then
    "$AH_TEST_NIX_STORE" --check-validity "$collect"
    "$AH_TEST_NIX_STORE" --delete "$collect" >&2
    if "$AH_TEST_NIX_STORE" --check-validity "$collect" 2>/dev/null; then
      echo "fixture source is still valid after collection" >&2
      exit 70
    fi
    echo "$collect" >"$AH_TEST_COLLECTED"
  fi
  ;;
esac
exec "$AH_TEST_REAL_NIX" "$@"
"""


class Harness:
    def __init__(self, temporary: Path, log):
        self.snapshot = temporary / "snapshot"
        self.metadata = temporary / "cargo-metadata.json"
        self.fixture_hooks = temporary / "empty-fixture-hooks"
        self.fixture_hooks.mkdir()
        self.log = log
        self.environment = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
        self.environment.update({"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull})
        self.environment.pop("AH_BUILD_CHANNEL", None)

    def run(self, command, *, cwd=None, env=None, expected=0):
        self.log.write(f"command: {shlex.join(map(str, command))}\n")
        self.log.flush()
        result = subprocess.run(command, cwd=cwd or self.snapshot, env=env or self.environment,
                                text=True, capture_output=True, timeout=180)
        self.log.write(result.stdout + result.stderr + f"\nexit: {result.returncode}\n")
        self.log.flush()
        if expected is not None and result.returncode != expected:
            raise AssertionError(f"command exited {result.returncode}, expected {expected}; see retained log")
        return result

    def git(self, *arguments):
        return self.run(["git", "-c", "user.name=BPP channel regression",
                         "-c", "user.email=bpp-channel-regression@localhost",
                         # Just may install product hooks in this disposable
                         # repository. Fixture commits deliberately contain bad
                         # locks; the real Nix source guard must reject them,
                         # rather than an unrelated commit hook stopping setup.
                         "-c", f"core.hooksPath={self.fixture_hooks}",
                         "-c", "commit.gpgsign=false", *arguments])

    def commit(self, message):
        self.git("add", "--all", "--force", ".")
        self.git("commit", "--quiet", "--allow-empty", "-m", message)

    def prepare(self):
        self.snapshot.mkdir()
        tracked = self.run(["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"], cwd=ROOT)
        for name in tracked.stdout.split("\0"):
            if not name:
                continue
            source = ROOT / name
            destination = self.snapshot / name
            if source.is_symlink():
                destination.parent.mkdir(parents=True, exist_ok=True)
                destination.symlink_to(os.readlink(source))
            elif source.is_file():
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(source, destination)
        self.git("init", "--quiet", "--initial-branch=bpp-channel-regression")
        self.run(["git", "clone", "--quiet", "--shared", "--no-checkout", str(ROOT / "platform"),
                  str(self.snapshot / "platform")])
        revision = json.loads((ROOT / "flake.lock").read_text())["nodes"]["platform"]["locked"]["rev"]
        self.run(["git", "checkout", "--quiet", "--detach", revision], cwd=self.snapshot / "platform")
        self.commit("Snapshot current packaging sources for channel regression")
        assert self.git("rev-parse", "HEAD:platform").stdout.strip() == revision
        self.environment.update({"AH_PLATFORM_DIR": str(self.snapshot / "platform"),
                                 "BASH_ENV": str(self.snapshot / SHIM)})
        metadata = self.run(["cargo", "metadata", "--locked", "--offline", "--format-version", "1", "--all-features"], cwd=ROOT)
        self.metadata.write_text(metadata.stdout)

    def inspect(self, channel=None, *, expected=0):
        environment = self.environment.copy()
        if channel is not None:
            environment["AH_BUILD_CHANNEL"] = channel
        return self.run(["just", RECIPE, "--print-derivations"], env=environment, expected=expected)

    def records(self, output):
        records = {}
        for line in output.splitlines():
            parts = line.split("\t")
            if len(parts) == 2 and parts[0].startswith(BASE_OUTPUTS):
                assert parts[0] not in records, "duplicate selected output"
                assert parts[1].startswith("/nix/store/") and parts[1].endswith(".drv")
                records[parts[0]] = parts[1]
        assert len(records) == 3, "selector must evaluate all three required outputs"
        return records

    def check_closure(self, label, derivation, channel, *, expected=0):
        return self.run([sys.executable, str(ROOT / "tests/nix_package_channel_closure.py"),
                         "--drv", derivation, "--label", label, "--expect", channel,
                         "--cargo-metadata", str(self.metadata)], expected=expected)

    @contextmanager
    def changed(self, name, transform, *, commit=True):
        file = self.snapshot / name
        original = file.read_text()
        altered = transform(original)
        assert altered != original, "negative control did not change its input"
        file.write_text(altered)
        try:
            if commit:
                self.commit(f"Negative control: {name}")
            yield
        finally:
            file.write_text(original)
            if commit:
                self.commit(f"Restore production source: {name}")


def clean_recipe_and_closures(h):
    expanded = h.run(["just", "--dry-run", "build-electron-linux-x64"])
    commands = expanded.stdout + expanded.stderr
    assert commands.count(f"just {RECIPE}") == 1, "installer must invoke the tested portable stage"
    assert commands.index(f"just {RECIPE}") < commands.index("yarn generate-build-info") < commands.index("yarn electron-builder")
    release = h.records(h.inspect("release").stdout)
    assert set(release) == {name + "-release" for name in BASE_OUTPUTS}
    for label, derivation in release.items():
        h.check_closure(label, derivation, "release")
    dev = h.records(h.inspect().stdout)
    assert set(dev) == set(BASE_OUTPUTS)
    assert h.records(h.inspect("dev").stdout) == dev, "default dev selection changed"
    for label, derivation in dev.items():
        h.check_closure(label, derivation, "dev")
    assert not h.git("status", "--porcelain").stdout, "evaluation changed the committed source/lock"


HELPER_STAGER = "scripts/stage-linux-cli-binaries.sh"
HELPER_OUTPUT = "ah-background-portable"


def helper_selection(h, architecture, channel=None):
    """The Background Process output the real Linux CLI stager selects."""
    environment = h.environment.copy()
    if channel is not None:
        environment["AH_BUILD_CHANNEL"] = channel
    output = h.run(["bash", HELPER_STAGER, architecture, "--print-derivation"], env=environment).stdout
    records = [line.split("\t") for line in output.splitlines() if line.startswith(HELPER_OUTPUT)]
    assert len(records) == 1 and len(records[0]) == 2, "the stager must select exactly one helper output"
    attribute, derivation = records[0]
    assert derivation.startswith("/nix/store/") and derivation.endswith(".drv")
    return attribute, derivation


def background_helper_follows_channel(h):
    # BPP-M2: build-cli-linux-{x64,arm64} stage the portable Background Process
    # beside the BPP-M2c CLI outputs, so a release installer must not bundle a
    # dev-channel helper. The closure check reads .drv files only, so the
    # arm64 selection is checked here too, although this host cannot build it.
    for architecture in ("x64", "arm64"):
        attribute, derivation = helper_selection(h, architecture, "release")
        assert attribute == HELPER_OUTPUT + "-release"
        h.check_closure(f"{attribute} ({architecture})", derivation, "release")
        dev_attribute, dev_derivation = helper_selection(h, architecture)
        assert dev_attribute == HELPER_OUTPUT
        assert helper_selection(h, architecture, "dev") == (dev_attribute, dev_derivation), "default dev selection changed"
        h.check_closure(f"{dev_attribute} ({architecture})", dev_derivation, "dev")
    with h.changed(HELPER_STAGER, lambda source: source.replace("channel_suffix=-release", "channel_suffix=", 1)):
        attribute, derivation = helper_selection(h, "x64", "release")
        assert attribute == HELPER_OUTPUT
        failure = h.check_closure(attribute, derivation, "release", expected=1)
        assert "a release output must build it with AH_BUILD_CHANNEL=release" in failure.stdout
    assert not h.git("status", "--porcelain").stdout, "evaluation changed the committed source/lock"


def platform_git(h, *arguments):
    return h.git("-C", str(h.snapshot / "platform"), *arguments)


def release_platform_source_is_local(h):
    # BPP-M2h, regression 1 (run 41732659870, Docker amd64): a release
    # evaluation must take platform from the authenticated local checkout,
    # never from GitHub or from whatever the store happens to hold.
    platform = h.snapshot / "platform"
    original_revision = platform_git(h, "rev-parse", "HEAD").stdout.strip()
    lock_file = h.snapshot / "flake.lock"
    original_lock = lock_file.read_text()
    marker = platform / "bpp-m2h-offline-release-fixture"
    marker.write_text(f"{uuid.uuid4()}\n")
    platform_git(h, "add", marker.name)
    platform_git(h, "commit", "--quiet", "-m", "Fixture platform revision GitHub cannot serve")
    revision = platform_git(h, "rev-parse", "HEAD").stdout.strip()
    tools = h.snapshot.parent / "collector"
    try:
        # The same fetchTree the shim authenticates with, so the fixture lock
        # carries the identity the shim and Nix both verify.
        fetched = json.loads(h.run([
            "nix", "eval", "--json", "--impure", "--expr",
            'let tree = builtins.fetchTree { type = "git"; url = "file://" + builtins.getEnv "AH_PLATFORM_DIR"; '
            'rev = builtins.getEnv "AH_PLATFORM_REV"; shallow = true; }; '
            'in { narHash = tree.narHash; lastModified = tree.lastModified; path = tree.outPath; }',
        ], env={**h.environment, "AH_PLATFORM_DIR": str(platform), "AH_PLATFORM_REV": revision}).stdout)
        lock = json.loads(original_lock)
        lock["nodes"]["platform"]["locked"].update(
            rev=revision, narHash=fetched["narHash"], lastModified=fetched["lastModified"])
        lock_file.write_text(json.dumps(lock, indent=2) + "\n")
        h.commit("Fixture: lock platform to a revision GitHub cannot serve")
        assert h.git("rev-parse", "HEAD:platform").stdout.strip() == revision

        tools.mkdir()
        collector = tools / "nix"
        collector.write_text(COLLECTOR)
        collector.chmod(0o755)
        collected = tools / "collected"
        real_nix = shutil.which("nix", path=h.environment["PATH"])
        nix_store = shutil.which("nix-store", path=h.environment["PATH"])
        assert real_nix and nix_store and Path(real_nix).resolve() != collector.resolve()
        environment = {
            **h.environment, **NO_NETWORK, "AH_BUILD_CHANNEL": "release",
            "PATH": f"{tools}{os.pathsep}{h.environment['PATH']}",
            "AH_TEST_REAL_NIX": real_nix, "AH_TEST_NIX_STORE": nix_store,
            "AH_TEST_STORE_DIR": str(Path(fetched["path"]).parent),
            "AH_TEST_COLLECT_BASENAME": Path(fetched["path"]).name, "AH_TEST_COLLECTED": str(collected),
        }
        environment.pop("NO_PROXY", None)
        environment.pop("no_proxy", None)
        result = h.run(["just", RECIPE, "--print-derivations"], env=environment, expected=None)
        # Vacuity guard: the release evaluation really started without the
        # source in the store, behind a dead proxy, for a revision only the
        # local checkout has.
        assert collected.is_file() and collected.read_text().strip() == fetched["path"], \
            "the fault injector never collected the fixture source"
        assert result.returncode == 0, (
            "release evaluation needed a platform source the local checkout does not serve: "
            + result.stderr[-2000:])
        selected = h.records(result.stdout)
        assert set(selected) == {name + "-release" for name in BASE_OUTPUTS}
        for label, derivation in selected.items():
            h.check_closure(label, derivation, "release")
        assert not h.git("status", "--porcelain").stdout, "evaluation changed the committed source/lock"
    finally:
        shutil.rmtree(tools, ignore_errors=True)
        platform_git(h, "checkout", "--quiet", "--detach", original_revision)
        lock_file.write_text(original_lock)
        h.commit("Restore production platform pin")
        assert h.git("rev-parse", "HEAD:platform").stdout.strip() == original_revision


def release_lock_path_is_canonical(h):
    # Release dry run 41948982353 (macOS): the shim wrote its reference lock under
    # TMPDIR, which defaults to /tmp, a symlink on macOS, and Nix refused the path:
    # `error: path '/tmp' is a symlink`. A symlinked TMPDIR reproduces that on any
    # host. This drives the Linux CLI stager, whose flake attribute names its system
    # and so evaluates on every OS, and runs the script rather than a Just recipe so
    # that a dev-shell entry cannot change TMPDIR before the shim reads it.
    real = h.snapshot.parent / "real-tmp"
    real.mkdir()
    link = h.snapshot.parent / "linked-tmp"
    link.symlink_to(real)
    try:
        environment = {**h.environment, "AH_BUILD_CHANNEL": "release", "TMPDIR": str(link)}
        result = h.run(["bash", "scripts/stage-linux-cli-binaries.sh", "x64", "--print-derivation"],
                       env=environment, expected=None)
        assert "is a symlink" not in result.stderr, result.stderr[-2000:]
        assert result.returncode == 0, result.stderr[-2000:]
        attribute, derivation = result.stdout.strip().split("\t")
        assert attribute == "ah-background-portable-release", attribute
        assert derivation.startswith("/nix/store/") and derivation.endswith(".drv"), derivation
        assert not list(real.iterdir()), "the shim left a reference lock behind"
    finally:
        link.unlink()
        shutil.rmtree(real, ignore_errors=True)


def release_workflow_jobs(text):
    """Map each release.yml job to its channel, `needs` and steps.

    Each job maps to {"release": sets AH_BUILD_CHANNEL=release?, "needs":
    [job names], "steps": [[step name, step text]]}. A narrow reader for this
    workflow's layout (jobs at two spaces, job keys at four, steps at six),
    not general YAML: PyYAML is not in this test's interpreter. The vacuity
    checks in the callers fail if the layout stops matching.
    """
    jobs = {}
    lines = text[text.index("\njobs:\n"):].splitlines()[2:]
    current = None
    for line in lines:
        if line.startswith("  ") and not line.startswith("   ") and line.rstrip().endswith(":") \
                and not line.lstrip().startswith("#"):
            current = jobs.setdefault(line.strip()[:-1], {"release": False, "needs": [], "steps": []})
        elif current is None:
            continue
        elif line.strip() == "AH_BUILD_CHANNEL: release":
            current["release"] = True
        elif line.startswith("    needs:"):
            value = line.split(":", 1)[1].strip()
            current["needs"] = [name.strip() for name in value.strip("[]").split(",") if name.strip()]
        elif line.startswith("      - "):
            current["steps"].append([line.strip()[2:], ""])
        elif current["steps"] and line.startswith("        ") and not line.lstrip().startswith("#"):
            step = current["steps"][-1]
            if line.strip().startswith("name:") and not step[0].startswith("name:"):
                step[0] = line.strip()
            step[1] += line.strip() + "\n"
    return jobs


def runs_recipe(step, recipes):
    text = step[0] + "\n" + step[1]
    return any(f"just {recipe}" in text for recipe in recipes)


def release_staging_runs_before_webui_embed(h):
    # BPP-M2h, regression 2 (run 41732659870, Build Linux packages): replay
    # each job that stages the release portable CLI in workflow order. The
    # WebUI embed dirties the index, and the release outputs must refuse that.
    embed_lines = [line.strip() for line in (h.snapshot / EMBED_SCRIPT).read_text().splitlines()
                   if line.strip().startswith("git add --force ")]
    assert embed_lines == ["git add --force webui/app/dist/client/"], "embed index effect changed; update the model"
    jobs = release_workflow_jobs((h.snapshot / WORKFLOW).read_text())
    staging_jobs = {name: job for name, job in jobs.items()
                    if any(runs_recipe(step, STAGING_RECIPES) for step in job["steps"])}
    # Vacuity guard: both jobs that ship the x64 installer payload are found,
    # and the reader sees the embed step the dry run tripped on.
    assert {"build-linux", "build-electron-linux-x64"} <= set(staging_jobs), sorted(staging_jobs)
    assert any(runs_recipe(step, EMBED_RECIPES) for step in staging_jobs["build-linux"]["steps"])
    client = h.snapshot / "webui/app/dist/client"
    for name, job in sorted(staging_jobs.items()):
        assert job["release"], f"{name}: stages the release CLI without AH_BUILD_CHANNEL=release"
        assert not client.exists() and not h.git("status", "--porcelain").stdout
        staged = 0
        try:
            for step in job["steps"]:
                if runs_recipe(step, EMBED_RECIPES):
                    client.mkdir(parents=True, exist_ok=True)
                    (client / "index.html").write_text("<!doctype html><title>BPP-M2h embed model</title>\n")
                    h.run(["bash", "-euo", "pipefail", "-c", embed_lines[0]])
                    assert h.git("status", "--porcelain").stdout, "embed model did not change the index"
                elif runs_recipe(step, STAGING_RECIPES):
                    result = h.inspect("release", expected=None)
                    assert result.returncode == 0, (
                        f"{name}: {step[0]!r} evaluates the release portable CLI after the WebUI embed "
                        f"dirtied the tree: {result.stderr[-1500:]}")
                    selected = h.records(result.stdout)
                    assert set(selected) == {base + "-release" for base in BASE_OUTPUTS}
                    # Staged before the embed, the release `ah` must still
                    # embed the WebUI: the flake builds the bundle itself when
                    # none is git-tracked (nix/packages.nix webuiClientDir).
                    closure = h.run(["nix-store", "--query", "--requisites", selected["ah-portable-release"]])
                    assert any(line.endswith("-ah-webui-csr.drv") for line in closure.stdout.splitlines()), \
                        f"{name}: the staged release ah does not embed the Nix-built WebUI"
                    staged += 1
        finally:
            h.git("reset", "--quiet", "--", "webui/app/dist")
            shutil.rmtree(h.snapshot / "webui/app/dist", ignore_errors=True)
        assert staged >= 1, f"{name}: no staging step replayed"
    assert not h.git("status", "--porcelain").stdout, "replay left the snapshot dirty"


# BPP-M2l: the amd64 Docker image is built by its producer job from the CLI
# that job already compiled, and the Docker job only receives it.
DOCKER_JOB = "build-docker-amd64"
DOCKER_PRODUCER = "build-linux"
DOCKER_ARTIFACT = "docker-image-amd64"
DOCKER_RECIPES = ("build-docker-image", "release-docker-image")
# The Nix-bundler .deb step: scripts/bundle-linux-package.sh bundles
# `packages.<system>.agent-harbor` by default, so this is the step that
# compiles the dev-channel `ah` (`ah-binary`) in the producer job.
CLI_BUILDING_RECIPES = ("bundle-deb-nix",)
SYSTEM = "x86_64-linux"


def drv_path(h, attribute, environment):
    result = h.run(["bash", "-euo", "pipefail", "-c", 'nix eval --raw ".#$1.drvPath"', "bpp-m2l-eval", attribute],
                   env=environment)
    path = result.stdout.strip()
    assert path.startswith("/nix/store/") and path.endswith(".drv"), path
    return path


def docker_amd64_reuses_build_linux_cli(h):
    # Release run 42434308640 (v0.6.17): the Docker amd64 job evaluated its
    # own `agent-harbor-cli-0.6.17.drv` (56gqj…), not the one build-linux
    # built (zcngs…), and an ephemeral guest never finished compiling it
    # within the job's 180 minutes. The Docker job must wait for build-linux,
    # receive the image as an artifact and compile nothing; build-linux must
    # build the image after the step that compiles the CLI, from the same
    # tree, so the image costs it no second CLI.
    jobs = release_workflow_jobs((h.snapshot / WORKFLOW).read_text())
    assert {DOCKER_JOB, DOCKER_PRODUCER} <= set(jobs), sorted(jobs)
    docker, producer = jobs[DOCKER_JOB], jobs[DOCKER_PRODUCER]
    assert DOCKER_PRODUCER in docker["needs"], f"{DOCKER_JOB} needs {docker['needs']}, not {DOCKER_PRODUCER}"
    # Vacuity guard: the reader sees the consumer's steps.
    assert any("docker-load-and-tag" in step[1] for step in docker["steps"]), docker["steps"]
    for step in docker["steps"]:
        text = step[0] + "\n" + step[1]
        assert not runs_recipe(step, DOCKER_RECIPES + EMBED_RECIPES + STAGING_RECIPES) and "nix build" not in text, \
            f"{DOCKER_JOB}: {step[0]!r} builds or embeds instead of reusing {DOCKER_PRODUCER}'s image"
    downloads = [step for step in docker["steps"] if "actions/download-artifact@" in step[0] + step[1]]
    assert len(downloads) == 1 and f"name: {DOCKER_ARTIFACT}\n" in downloads[0][1], downloads

    def producer_step(description, predicate):
        found = [index for index, step in enumerate(producer["steps"]) if predicate(step)]
        assert len(found) == 1, f"{DOCKER_PRODUCER}: expected one {description} step, found {len(found)}"
        return found[0]
    embed = producer_step("WebUI embed", lambda step: runs_recipe(step, EMBED_RECIPES))
    cli = producer_step("CLI-building", lambda step: runs_recipe(step, CLI_BUILDING_RECIPES))
    image = producer_step("Docker image", lambda step: runs_recipe(step, DOCKER_RECIPES))
    upload = producer_step("image upload", lambda step: "actions/upload-artifact@" in step[0] + step[1]
                           and f"name: {DOCKER_ARTIFACT}\n" in step[1])
    assert "just build-docker-image x86_64" in producer["steps"][image][1], producer["steps"][image]
    assert embed < cli < image < upload, (embed, cli, image, upload)

    # Evaluate both, as build-linux does at its image step: release channel,
    # after the embed (modelled by its index effect, as in
    # release_staging_runs_before_webui_embed).
    embed_line = next(line.strip() for line in (h.snapshot / EMBED_SCRIPT).read_text().splitlines()
                      if line.strip().startswith("git add --force "))
    environment = {**h.environment, "AH_BUILD_CHANNEL": "release"}
    client = h.snapshot / "webui/app/dist/client"
    assert not client.exists() and not h.git("status", "--porcelain").stdout
    try:
        def embed_bundle(marker):
            client.mkdir(parents=True, exist_ok=True)
            (client / "index.html").write_text(f"<!doctype html><title>BPP-M2l embed model {marker}</title>\n")
            h.run(["bash", "-euo", "pipefail", "-c", embed_line])
            assert h.git("status", "--porcelain").stdout, "embed model did not change the index"
        embed_bundle("build-linux")
        cli_drv = drv_path(h, f"legacyPackages.{SYSTEM}.ah-binary", environment)
        image_drv = drv_path(h, f"packages.{SYSTEM}.docker-image", environment)
        package_drv = drv_path(h, f"packages.{SYSTEM}.agent-harbor", environment)
        cli_name = "-" + cli_drv.split("-", 1)[1]
        assert cli_name.startswith("-agent-harbor-cli-"), cli_drv

        def cli_builds(derivation):
            closure = h.run(["nix-store", "--query", "--requisites", derivation]).stdout.splitlines()
            return sorted({path for path in closure if path.endswith(cli_name)})
        image_clis = cli_builds(image_drv)
        h.log.write(f"ah-binary: {cli_drv}\ndocker-image: {image_drv} (CLI builds {image_clis})\n"
                    f"agent-harbor: {package_drv}\n")
        assert image_clis == [cli_drv], f"the image needs CLI builds {image_clis}, not exactly {cli_drv}"
        assert cli_drv in cli_builds(package_drv), "the Nix-bundler package does not build the image's CLI"

        # Negative control, the v0.6.17 mechanism: a WebUI bundle built
        # separately (as the Docker job's own embed did) differs in bytes, and
        # so does the CLI derivation. Only the producer's own tree yields its CLI.
        h.git("reset", "--quiet", "--", "webui/app/dist")
        shutil.rmtree(h.snapshot / "webui/app/dist")
        embed_bundle("separate build")
        other_drv = drv_path(h, f"legacyPackages.{SYSTEM}.ah-binary", environment)
        assert other_drv != cli_drv, "the CLI derivation does not depend on the embedded bundle"
        h.log.write(f"ah-binary with a separately built bundle: {other_drv}\n")
    finally:
        h.git("reset", "--quiet", "--", "webui/app/dist")
        shutil.rmtree(h.snapshot / "webui/app/dist", ignore_errors=True)
    assert not h.git("status", "--porcelain").stdout, "the case left the snapshot dirty"


def rejects_old_dev_selection(h):
    with h.changed(SELECTOR, lambda source: source.replace("suffix=-release", "suffix=", 1)):
        selected = h.records(h.inspect("release").stdout)
        assert set(selected) == set(BASE_OUTPUTS)
        for label, derivation in selected.items():
            failure = h.check_closure(label, derivation, "release", expected=1)
            assert "a release output must build it with AH_BUILD_CHANNEL=release" in failure.stdout


def rejects_unwritten_override(h):
    with h.changed(SHIM, lambda source: source.replace('[[ "${AH_BUILD_CHANNEL:-}" == release ]]', 'false', 1)):
        failure = h.inspect("release", expected=None)
        assert failure.returncode != 0
        assert "refuses a source without a committed revision" in failure.stderr


def rejects_dirty_tree(h):
    with h.changed("Cargo.toml", lambda source: source + "\n# BPP dirty-source negative control\n", commit=False):
        failure = h.inspect("release", expected=None)
        assert failure.returncode != 0
        assert "refuses a dirty tree" in failure.stderr
        assert set(h.records(h.inspect().stdout)) == set(BASE_OUTPUTS)


def rejects_missing_revision(h):
    environment = {**h.environment, "AH_BUILD_CHANNEL": "release"}
    for attribute in BASE_OUTPUTS:
        reference = f"path:{h.snapshot}#{attribute}-release.drvPath"
        failure = h.run(["bash", "-euo", "pipefail", "-c", 'nix eval --raw "$1"', "bpp-path-source", reference],
                        env=environment, expected=None)
        assert failure.returncode != 0
        assert "refuses a source without a committed revision" in failure.stderr


def rejects_dirty_platform(h):
    marker = h.snapshot / "platform/bpp-untracked-source-negative-control"
    marker.write_text("uncommitted platform content\n")
    try:
        failure = h.inspect("release", expected=None)
        assert failure.returncode != 0
        assert "Nix platform source identity failed: gitlink, lock, checkout, or clean-tree identity differs" in failure.stderr
    finally:
        marker.unlink()


def rejects_wrong_platform_nar(h):
    def wrong_nar(source):
        lock = json.loads(source)
        lock["nodes"]["platform"]["locked"]["narHash"] = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="
        return json.dumps(lock)
    with h.changed("flake.lock", wrong_nar):
        failure = h.inspect("release", expected=None)
        assert failure.returncode != 0
        assert "Nix platform source identity failed: local platform Git NAR or modification time differs from lock" in failure.stderr


def rejects_invalid_channel(h):
    for channel in ("", "invalid-channel"):
        failure = h.inspect(channel, expected=None)
        assert failure.returncode != 0
        assert "Unsupported AH_BUILD_CHANNEL:" in failure.stderr


def main():
    log_root = Path(os.environ.get("AH_TEST_LOG_DIR", ROOT / ".result/test-logs"))
    log_root.mkdir(parents=True, exist_ok=True)
    logs = Path(tempfile.mkdtemp(prefix="electron-linux-release-channels-", dir=log_root))
    cases = (clean_recipe_and_closures, background_helper_follows_channel, rejects_old_dev_selection,
             rejects_unwritten_override, release_platform_source_is_local, release_lock_path_is_canonical,
             release_staging_runs_before_webui_embed, docker_amd64_reuses_build_linux_cli,
             rejects_dirty_tree, rejects_missing_revision, rejects_dirty_platform, rejects_wrong_platform_nar,
             rejects_invalid_channel)
    # Arguments select cases by name, for a focused local run.
    if sys.argv[1:]:
        unknown = set(sys.argv[1:]) - {case.__name__ for case in cases}
        if unknown:
            print(f"Unknown cases: {sorted(unknown)}")
            return 2
        cases = tuple(case for case in cases if case.__name__ in sys.argv[1:])
    with tempfile.TemporaryDirectory(prefix="bpp-linux-channels-") as temporary:
        try:
            with (logs / "setup.log").open("w") as log:
                h = Harness(Path(temporary), log)
                h.prepare()
        except Exception:
            with (logs / "setup.log").open("a") as log:
                traceback.print_exc(file=log)
            cases = ()
            failed = 1
        else:
            failed = 0
        for case in cases:
            with (logs / f"{case.__name__}.log").open("w") as log:
                h.log = log
                try:
                    case(h)
                except Exception:
                    failed += 1
                    traceback.print_exc(file=log)
                    print(f"FAIL {case.__name__}")
                else:
                    print(f"PASS {case.__name__}")
    if failed:
        for log in sorted(logs.glob("*.log")):
            print(f"{log} ({log.stat().st_size} bytes)")
    print(f"Electron Linux release channels {'FAILED' if failed else 'passed'}; logs: {logs}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
