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
must be `ah-binary`, evaluated from that tree. A second, different modelled
bundle must change that derivation, which is why the image is built in the
job that ran the embed. Nix evaluation and Git are real. Since BPP-M2n
(2026-11-18) build-linux builds no Nix-bundler `agent-harbor` package, which
compiled `ah-binary` first until then: the image step is the CLI-building
step, after the embed, and no earlier build-linux step may evaluate
`ah-binary` again.

BPP-M2m adds two cases. `unified_packages_reuse_electron_linux_x64_app`:
build-linux must wait for the Electron x64 job, receive the app it built as
the `electron-linux-x64-app` artifact, check it before its WebUI embed and
check the unified packages after building them, and build no Electron app
itself; in the snapshot, the producer's record of the release derivations,
packed by scripts/electron-linux-app-artifact.py, must pass the consumer's
check, and a commit with one changed CLI source file must refuse it. The app
tree packed there is a one-file fixture: the derivation check is the subject,
and the archive itself is covered by tests/electron_linux_app_artifact_test.py.
`electron_x64_recipe_builds_no_glibc_cli`: build-electron-linux-x64 no longer
runs the glibc Cargo build whose outputs its portable staging overwrites.
`release_staging_runs_before_webui_embed` now requires the Electron x64 job to
be the only job that stages the release CLI, and also replays build-linux's
evaluation of those derivations, which must precede its embed.
"""

from __future__ import annotations

from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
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
# The channel-to-suffix mapping both stagers (and the nFPM packaging script)
# source since IS-M9; the negative controls break it there.
CHANNEL_LIB = "scripts/lib/build-channel.sh"
RELEASE_SUFFIX = "release) printf -- '-release' ;;"
DEV_SUFFIX_FOR_RELEASE = "release) printf '' ;;"
SHIM = "scripts/nix-override-shim.sh"
RECIPE = "stage-electron-linux-portable-cli-x64"
WORKFLOW = ".github/workflows/release.yml"
EMBED_SCRIPT = "scripts/build-webui-csr-embed.sh"
# Recipes whose step embeds the WebUI (`release-docker-image` depends on the
# embed) and recipes whose step stages the release portable CLI.
EMBED_RECIPES = ("build-webui-csr-embed", "release-docker-image")
STAGING_RECIPES = ("build-electron-linux-x64", RECIPE)
# Recipes whose step evaluates, without building, the release CLI derivations
# the Electron x64 app carries (BPP-M2m): the producer records them before its
# build, and the Linux packages job checks them before it unpacks the app.
EVALUATING_RECIPES = ("record-electron-linux-x64-derivations", "unpack-electron-linux-x64-app")
# IS-M9: build-linux's nFPM package steps build the same release outputs
# (scripts/build-lightweight-packages.sh selects them from AH_BUILD_CHANNEL).
# Matched exactly (runs_exact_recipe), so the Nix bundler's `bundle-*-nix`
# steps after the embed are not taken for them.
NFPM_BUNDLE_RECIPES = tuple(f"bundle-{fmt}{kind}" for fmt in ("deb", "rpm", "apk", "archlinux")
                            for kind in ("", "-fs", "-cli")) + tuple(
    f"bundle-ai-tools-{fmt}" for fmt in ("deb", "rpm", "apk", "arch"))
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

    def run(self, command, *, cwd=None, env=None, expected=0, timeout=180):
        self.log.write(f"command: {shlex.join(map(str, command))}\n")
        self.log.flush()
        result = subprocess.run(command, cwd=cwd or self.snapshot, env=env or self.environment,
                                text=True, capture_output=True, timeout=timeout)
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
    with h.changed(CHANNEL_LIB, lambda source: source.replace(RELEASE_SUFFIX, DEV_SUFFIX_FOR_RELEASE, 1)):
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
    staging_jobs = {name for name, job in jobs.items()
                    if any(runs_recipe(step, STAGING_RECIPES) for step in job["steps"])}
    # BPP-M2m: the Electron x64 app, and with it the release portable CLI, is
    # built once per run, by its own job. build-linux reuses that app and
    # stages nothing, but it still evaluates the release derivations (to
    # check the app it receives), so it is replayed too.
    assert staging_jobs == {"build-electron-linux-x64"}, sorted(staging_jobs)
    evaluating_jobs = {name: job for name, job in jobs.items()
                       if any(runs_recipe(step, STAGING_RECIPES + EVALUATING_RECIPES) for step in job["steps"])}
    # Vacuity guard: the producer and build-linux are found, and the reader
    # sees the embed step the dry run tripped on.
    assert set(evaluating_jobs) == {"build-linux", "build-electron-linux-x64"}, sorted(evaluating_jobs)
    assert any(runs_recipe(step, EMBED_RECIPES) for step in evaluating_jobs["build-linux"]["steps"])
    client = h.snapshot / "webui/app/dist/client"
    for name, job in sorted(evaluating_jobs.items()):
        assert job["release"], f"{name}: stages the release CLI without AH_BUILD_CHANNEL=release"
        assert not client.exists() and not h.git("status", "--porcelain").stdout
        # The nFPM package steps all evaluate the same outputs; replaying the
        # last one is enough to show that none follows the embed.
        nfpm = [index for index, step in enumerate(job["steps"])
                if any(runs_exact_recipe(step, recipe) for recipe in NFPM_BUNDLE_RECIPES)]
        assert name != APP_CONSUMER or len(nfpm) == 16, f"{name}: {len(nfpm)} nFPM package steps, not 16"
        staged = 0
        try:
            for index, step in enumerate(job["steps"]):
                if runs_recipe(step, EMBED_RECIPES):
                    client.mkdir(parents=True, exist_ok=True)
                    (client / "index.html").write_text("<!doctype html><title>BPP-M2h embed model</title>\n")
                    h.run(["bash", "-euo", "pipefail", "-c", embed_lines[0]])
                    assert h.git("status", "--porcelain").stdout, "embed model did not change the index"
                elif runs_recipe(step, STAGING_RECIPES + EVALUATING_RECIPES) or (nfpm and index == nfpm[-1]):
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


# BPP-M2m: build-linux reuses the Electron x64 app the Electron job built.
APP_PRODUCER = "build-electron-linux-x64"
APP_CONSUMER = "build-linux"
APP_ARTIFACT = "electron-linux-x64-app"
APP_SCRIPT = "scripts/electron-linux-app-artifact.py"
# The four steps that build a unified `agent-harbor` package, whose Electron
# tree is the unpacked app (scripts/build-lightweight-packages.sh ELECTRON_DIR).
UNIFIED_BUNDLE_RECIPES = ("bundle-deb", "bundle-rpm", "bundle-apk", "bundle-archlinux")
YARN_COMMAND = re.compile(r"(?:^|[\s;&|(])yarn\s+install(?:\s|$)", re.MULTILINE)


def runs_exact_recipe(step, recipe):
    """Whether the step runs `just <recipe>` itself, not a recipe whose name extends it."""
    return re.search(rf"\bjust {re.escape(recipe)}(?![\w-])", step[0] + "\n" + step[1]) is not None


def unified_packages_reuse_electron_linux_x64_app(h):
    # Release dry runs 43771904139, 43882771512 and 44049785248 cancelled
    # "Build Linux packages" at its 1080-minute limit; its first step built the
    # Electron x64 app for 6 h 48 m to 10 h 05 m while "Build Electron Linux
    # (x64)" built the same derivations on another runner. build-linux must
    # wait for that job, receive its app, check it before the embed and check
    # the unified packages after building them; it must build no Electron app.
    jobs = release_workflow_jobs((h.snapshot / WORKFLOW).read_text())
    assert {APP_PRODUCER, APP_CONSUMER} <= set(jobs), sorted(jobs)
    producer, consumer = jobs[APP_PRODUCER], jobs[APP_CONSUMER]
    assert APP_PRODUCER in consumer["needs"], f"{APP_CONSUMER} needs {consumer['needs']}, not {APP_PRODUCER}"
    for step in consumer["steps"]:
        text = step[0] + "\n" + step[1]
        assert not runs_recipe(step, STAGING_RECIPES) and "electron-builder" not in text \
            and not YARN_COMMAND.search(text), f"{APP_CONSUMER}: {step[0]!r} builds the Electron app itself"

    def find(job_name, description, predicate):
        steps = jobs[job_name]["steps"]
        found = [index for index, step in enumerate(steps) if predicate(step)]
        assert len(found) == 1, f"{job_name}: expected one {description} step, found {len(found)}"
        return found[0]

    def transfers(action, step):
        return f"actions/{action}-artifact@" in step[0] + step[1] and f"name: {APP_ARTIFACT}\n" in step[1]
    download = find(APP_CONSUMER, "app download", lambda step: transfers("download", step))
    unpack = find(APP_CONSUMER, "unpack", lambda step: runs_recipe(step, ("unpack-electron-linux-x64-app",)))
    embed = find(APP_CONSUMER, "WebUI embed", lambda step: runs_recipe(step, EMBED_RECIPES))
    bundles = [find(APP_CONSUMER, f"unified {recipe}", lambda step, recipe=recipe: runs_exact_recipe(step, recipe))
               for recipe in UNIFIED_BUNDLE_RECIPES]
    verify = find(APP_CONSUMER, "unified package check",
                  lambda step: runs_recipe(step, ("verify-unified-electron-app",)))
    # IS-M9: the packages, whose `ah` is the release output, are built before
    # the embed dirties the tree; the embed serves the dev builds after them.
    assert download < unpack < bundles[0] and max(bundles) < verify < embed, (download, unpack, embed, bundles, verify)

    record = find(APP_PRODUCER, "derivation record", lambda step: runs_recipe(step, ("record-electron-linux-x64-derivations",)))
    build = find(APP_PRODUCER, "Electron build", lambda step: runs_recipe(step, ("build-electron-linux-x64",)))
    pack = find(APP_PRODUCER, "pack", lambda step: runs_recipe(step, ("pack-electron-linux-x64-app",)))
    upload = find(APP_PRODUCER, "app upload", lambda step: transfers("upload", step))
    assert record < build < pack < upload, (record, build, pack, upload)
    # The producer's own packages are still uploaded for verify-electron-linux.
    find(APP_PRODUCER, "electron-linux-x64 upload", lambda step: "actions/upload-artifact@" in step[0] + step[1]
         and "name: electron-linux-x64\n" in step[1])

    # Evaluation half: the producer's record, packed, is accepted by the
    # consumer's check in the same commit, and refused by a commit whose
    # source differs. Release channel, clean committed snapshot, real Nix.
    environment = {**h.environment, "AH_BUILD_CHANNEL": "release"}
    work = h.snapshot.parent / "bpp-m2m-app"
    app = work / "linux-unpacked"
    (app / "resources/cli").mkdir(parents=True)
    (app / "resources/cli/ah").write_text("BPP-M2m fixture CLI\n")
    derivations = work / "derivations.tsv"
    try:
        h.run([sys.executable, APP_SCRIPT, "derivations", "--output", str(derivations)], env=environment,
              timeout=900)
        recorded = dict(line.split("\t") for line in derivations.read_text().splitlines())
        expected = {base + "-release" for base in BASE_OUTPUTS} | {HELPER_OUTPUT + "-release"}
        assert expected <= set(recorded), sorted(recorded)
        assert not set(BASE_OUTPUTS) & set(recorded) and HELPER_OUTPUT not in recorded, \
            f"a dev-channel output in the release record: {sorted(recorded)}"
        h.log.write(f"recorded derivations: {recorded}\n")

        def pack_and_unpack(label):
            artifact = work / f"artifact-{label}"
            h.run([sys.executable, APP_SCRIPT, "pack", "--app", str(app), "--derivations", str(derivations),
                   "--output-dir", str(artifact)], env=environment)
            return h.run([sys.executable, APP_SCRIPT, "unpack", "--artifact-dir", str(artifact),
                          "--destination", str(work / f"unpacked-{label}")], env=environment, expected=None,
                         timeout=900)
        accepted = pack_and_unpack("same-source")
        assert accepted.returncode == 0, accepted.stderr[-2000:]
        assert (work / "unpacked-same-source/resources/cli/ah").is_file()

        # Negative control: a manifest of this very commit whose derivations
        # were evaluated from another source (one changed CLI source file).
        with h.changed("crates/ah-cli/src/main.rs", lambda source: source + "\n// BPP-M2m negative control\n"):
            refused = pack_and_unpack("changed-source")
            assert refused.returncode == 1, refused.stderr[-2000:]
            assert "the app's CLI derivations differ from this checkout's evaluation" in refused.stderr, \
                refused.stderr[-2000:]
            assert not (work / "unpacked-changed-source").exists()
    finally:
        shutil.rmtree(work, ignore_errors=True)
    assert not h.git("status", "--porcelain").stdout, "the case left the snapshot dirty"


def electron_x64_recipe_builds_no_glibc_cli(h):
    # BPP-M2m deliverable 7: build-electron-linux-x64 stages the portable musl
    # CLI over every binary the glibc `cargo build` wrote (2 h 30 m and 1 h
    # 25 m in release dry run 44049785248), so it no longer runs that build:
    # it stages the Background Process alone and the portable CLI, then packs.
    # The arm64 recipe keeps its cargo build (it has no portable staging).
    commands = {}
    for arch in ("x64", "arm64"):
        expanded = h.run(["just", "--dry-run", f"build-electron-linux-{arch}"])
        commands[arch] = (expanded.stdout + expanded.stderr).splitlines()
    x64 = commands["x64"]
    assert not any("cargo build" in line or "build-oq-from-cargo-lock" in line for line in x64), \
        "build-electron-linux-x64 still builds the glibc CLI"
    stage = [index for index, line in enumerate(x64) if "scripts/stage-linux-cli-binaries.sh" in line]
    assert len(stage) == 1 and shlex.split(x64[stage[0]])[-2:] == ["x64", "--background-only"], \
        [x64[index] for index in stage]
    portable = [index for index, line in enumerate(x64) if f"just {RECIPE}" in line]
    package = [index for index, line in enumerate(x64) if "yarn electron-builder" in line]
    assert len(portable) == 1 and len(package) == 1 and stage[0] < package[0] and portable[0] < package[0]
    arm64 = commands["arm64"]
    cargo = [index for index, line in enumerate(arm64) if "cargo build --release --target aarch64" in line]
    arm64_stage = [index for index, line in enumerate(arm64) if "scripts/stage-linux-cli-binaries.sh" in line]
    assert len(cargo) == 1 and len(arm64_stage) == 1 and cargo[0] < arm64_stage[0], arm64
    assert shlex.split(arm64[arm64_stage[0]])[-1] == "arm64", arm64[arm64_stage[0]]

    # The background-only mode needs no Cargo output, and refuses a bad channel
    # before building anything.
    environment = {**h.environment, "AH_BUILD_CHANNEL": "invalid-channel",
                   "CARGO_TARGET_DIR": str(h.snapshot.parent / "no Cargo outputs")}
    failure = h.run(["bash", HELPER_STAGER, "x64", "--background-only"], env=environment, expected=2)
    assert "Unsupported AH_BUILD_CHANNEL:" in failure.stderr, failure.stderr


# BPP-M2l: the amd64 Docker image is built by its producer job from the CLI
# that job already compiled, and the Docker job only receives it.
DOCKER_JOB = "build-docker-amd64"
DOCKER_PRODUCER = "build-linux"
DOCKER_ARTIFACT = "docker-image-amd64"
DOCKER_RECIPES = ("build-docker-image", "release-docker-image")
# Recipes whose step evaluates, and so compiles, the dev-channel `ah`
# (`ah-binary`): the Nix-bundler `agent-harbor` .deb/.rpm (bundled
# `packages.<system>.agent-harbor`, which requires it) until BPP-M2n removed
# them, and the Docker image recipes. Since BPP-M2n the image step itself is
# build-linux's only CLI-building step (specs/Packaging.md, "WebUI embedding
# and verification", Build contract).
CLI_BUILDING_RECIPES = ("bundle-deb-nix", "bundle-rpm-nix") + DOCKER_RECIPES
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
    # build the image after its embed, from the same tree, and the image
    # step must be its only step that compiles that CLI (BPP-M2n).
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
    # BPP-M2n: the image step is the one CLI-building step (`producer_step`
    # found exactly one), so no step before it evaluates `ah-binary`.
    assert cli == image, f"{DOCKER_PRODUCER}: {producer['steps'][cli][0]!r} compiles the CLI, not the image step"
    assert embed < image < upload, (embed, image, upload)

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
        cli_name = "-" + cli_drv.split("-", 1)[1]
        assert cli_name.startswith("-agent-harbor-cli-"), cli_drv

        def cli_builds(derivation):
            closure = h.run(["nix-store", "--query", "--requisites", derivation]).stdout.splitlines()
            return sorted({path for path in closure if path.endswith(cli_name)})
        image_clis = cli_builds(image_drv)
        h.log.write(f"ah-binary: {cli_drv}\ndocker-image: {image_drv} (CLI builds {image_clis})\n")
        assert image_clis == [cli_drv], f"the image needs CLI builds {image_clis}, not exactly {cli_drv}"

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
    with h.changed(CHANNEL_LIB, lambda source: source.replace(RELEASE_SUFFIX, DEV_SUFFIX_FOR_RELEASE, 1)):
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
             unified_packages_reuse_electron_linux_x64_app, electron_x64_recipe_builds_no_glibc_cli,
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
