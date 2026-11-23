#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The end-user Docker image is discontinued, and nothing builds or offers it.

specs/Packaging.md, "Discontinued: the Docker image". Decisions D1-D4,
approved by Zahary Karadjov, 2026-11-21:

- D1: no release job builds or pushes ``ghcr.io/agent-harbor/agent-harbor``,
  and the image is no install route. The tags already pushed stay pullable;
  nothing here touches the registry.
- D2: the Helm chart ``deploy/helm/agent-harbor`` deploys that image, so it is
  marked deprecated, unpublished and broken: a README, ``deprecated: true`` in
  Chart.yaml (https://helm.sh/docs/topics/charts/#the-chartyaml-file) and a
  warning at the top of templates/NOTES.txt.
- D3: ``packaging/docker/`` is removed.

The image also leaves the Nix outputs (``packages.<system>.docker-image``) and
the Justfile. What stays: the devcontainer base images, the admin-API image
(``docker-image-admin-api``) and the executor image. Case
``case_kept_images_remain`` guards that the checks did not take those along.

Pages and the install script are covered elsewhere:
tests/public_pages_stale_routes_test.py rejects the image name on every public
page, and tests/install-script-distro-detection-test and
tests/install-script-native-routes-test require the installer's
unsupported-host message not to offer it.

No mocks: the checks read the real tree. ``case_checks_catch_the_old_tree``
runs the same checkers on fixture text shaped like the jobs, recipes and Nix
output that existed before the discontinuation, to show that each one fails
when what it forbids is present.
"""

from __future__ import annotations

from pathlib import Path
import re
import sys
import traceback


ROOT = Path(__file__).resolve().parents[1]
RELEASE_WORKFLOW = ".github/workflows/release.yml"
HELM_CHART = "deploy/helm/agent-harbor"
PACKAGING_DOCKER = "packaging/docker"
NIX_PACKAGES = "nix/packages.nix"
JUSTFILE = "Justfile"
INSTALL_COMMON = "install/lib/common.sh"

# What a release job or step that built, loaded, pushed or published the image
# contained. `packages: write` was granted to the three Docker jobs only, and
# no other release job writes to GHCR.
FORBIDDEN_IN_RELEASE = (
    "docker push",
    "docker manifest",
    "docker-image",
    "docker-load-and-tag",
    "docker-push-ghcr",
    "release-docker-image",
    "build-docker-image",
    "verify-docker",
    "packages: write",
)
# The end-user image name. The lookahead spares the devcontainer base images
# (ghcr.io/agent-harbor/agent-harbor-nixos-devcontainer-base and the like).
IMAGE = re.compile(r"ghcr\.io/(?:agent-harbor|\$\{\{ github\.repository_owner \}\}|\$\{PUBLIC_REPO%%/\*\})"
                   r"/agent-harbor(?![\w-])")
# Recipes that built, loaded, verified or pushed the end-user image. The
# admin-API recipes (build-docker-admin-api, push-docker-admin-api) stay.
REMOVED_RECIPES = ("build-docker", "load-docker", "verify-docker", "push-docker", "build-docker-image",
                   "release-docker-image", "docker-load-and-tag", "docker-push-ghcr")
REMOVED_SCRIPTS = ("scripts/verify-docker.sh", "scripts/push-docker.sh", "scripts/docker-load-and-tag.sh",
                   "scripts/docker-push-ghcr.sh")
HELM_WARNING = "Unpublished and broken"


def read(root: Path, rel: str) -> str:
    return (root / rel).read_text(encoding="utf-8")


def code_lines(text: str) -> list[tuple[int, str]]:
    """The lines that are not YAML comments, numbered from 1. A comment may
    record history; only what runs can build or push."""
    return [(n, line) for n, line in enumerate(text.splitlines(), start=1)
            if line.strip() and not line.lstrip().startswith("#")]


def release_violations(workflow: str) -> list[str]:
    """Each release.yml line that builds or publishes the image, or a job whose
    id names Docker."""
    found = []
    for n, line in code_lines(workflow):
        for token in FORBIDDEN_IN_RELEASE:
            if token in line:
                found.append(f"{RELEASE_WORKFLOW}:{n}: {token!r}: {line.strip()}")
        if IMAGE.search(line):
            found.append(f"{RELEASE_WORKFLOW}:{n}: names the image: {line.strip()}")
        job = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if job and "docker" in job.group(1).lower():
            found.append(f"{RELEASE_WORKFLOW}:{n}: job {job.group(1)!r}")
    return found


def helm_violations(root: Path) -> list[str]:
    found = []
    chart = read(root, f"{HELM_CHART}/Chart.yaml")
    if not re.search(r"^deprecated:\s*true\s*$", chart, re.MULTILINE):
        found.append(f"{HELM_CHART}/Chart.yaml has no top-level `deprecated: true`")
    readme = root / HELM_CHART / "README.md"
    if not readme.is_file() or HELM_WARNING not in readme.read_text(encoding="utf-8"):
        found.append(f"{HELM_CHART}/README.md does not say {HELM_WARNING!r}")
    notes = read(root, f"{HELM_CHART}/templates/NOTES.txt")
    # The warning comes before anything the chart prints about the deployment.
    if HELM_WARNING not in notes or (
            "has been deployed" in notes and notes.index(HELM_WARNING) > notes.index("has been deployed")):
        found.append(f"{HELM_CHART}/templates/NOTES.txt does not start with {HELM_WARNING!r}")
    return found


def nix_violations(packages: str) -> list[str]:
    """`docker-image` defined or exported; `docker-image-admin-api` is another
    output and stays."""
    return [f"{NIX_PACKAGES}:{n}: {line.strip()}" for n, line in enumerate(packages.splitlines(), start=1)
            if re.search(r"(?<![\w-])docker-image(?![\w-])", line) and not line.lstrip().startswith("#")]


def justfile_violations(justfile: str) -> list[str]:
    found = []
    for recipe in REMOVED_RECIPES:
        if re.search(rf"^{re.escape(recipe)}(?:\s[^:]*)?:(?!=)", justfile, re.MULTILINE):
            found.append(f"{JUSTFILE}: recipe {recipe!r}")
    return found


# --- cases --------------------------------------------------------------------

def case_no_release_job_builds_or_pushes_the_image() -> None:
    found = release_violations(read(ROOT, RELEASE_WORKFLOW))
    assert not found, "release.yml still builds or publishes the image:\n  " + "\n  ".join(found)


def case_the_helm_chart_is_marked_deprecated() -> None:
    found = helm_violations(ROOT)
    assert not found, "\n  ".join(["the Helm chart is not marked deprecated:", *found])


def case_packaging_docker_is_gone() -> None:
    assert not (ROOT / PACKAGING_DOCKER).exists(), f"{PACKAGING_DOCKER}/ still exists"


def case_no_nix_output_or_recipe_builds_the_image() -> None:
    found = nix_violations(read(ROOT, NIX_PACKAGES)) + justfile_violations(read(ROOT, JUSTFILE))
    found += [f"{path} still exists" for path in REMOVED_SCRIPTS if (ROOT / path).exists()]
    assert not found, "the image can still be built:\n  " + "\n  ".join(found)


def case_the_installer_offers_no_image() -> None:
    text = read(ROOT, INSTALL_COMMON)
    assert not IMAGE.search(text) and "docker pull" not in text, \
        f"{INSTALL_COMMON} still offers the Docker image"


def case_kept_images_remain() -> None:
    """Vacuity guard: the checks read the files that held the image, and what
    D1 keeps is still there."""
    workflow = read(ROOT, RELEASE_WORKFLOW)
    assert re.search(r"^  publish:\s*$", workflow, re.MULTILINE), "release.yml has no publish job"
    assert re.search(r"^  public-channels-gate:\s*$", workflow, re.MULTILINE), \
        "release.yml has no public-channels-gate job"
    packages = read(ROOT, NIX_PACKAGES)
    assert "docker-image-admin-api" in packages, "the admin-API image left nix/packages.nix"
    justfile = read(ROOT, JUSTFILE)
    for recipe in ("build-docker-admin-api", "push-docker-admin-api"):
        assert re.search(rf"^{recipe}(?:\s[^:]*)?:", justfile, re.MULTILINE), f"Justfile lost {recipe}"
    assert (ROOT / "nix/sc28-devcontainer-images.nix").is_file(), "the devcontainer base images are gone"
    assert (ROOT / "packaging/devcontainers").is_dir(), "packaging/devcontainers/ is gone"
    assert (ROOT / HELM_CHART / "Chart.yaml").is_file(), "the Helm chart is marked, not removed (D2 (a))"


def case_checks_catch_the_old_tree() -> None:
    """Falsification: text shaped like the tree before the discontinuation
    fails every checker."""
    old_workflow = """jobs:
  build-linux:
    steps:
      - name: Build Docker image (amd64) from this job's CLI
        run: just build-docker-image x86_64
  build-docker-arm64:
    permissions:
      packages: write
    steps:
      # docker push is mentioned in a comment, which is not flagged
      - run: just release-docker-image aarch64
      - run: just docker-push-ghcr "$V" "${{ github.repository_owner }}" arm64
  create-docker-manifest:
    steps:
      - run: docker manifest create "ghcr.io/${{ github.repository_owner }}/agent-harbor:latest"
  summary:
    steps:
      - run: echo "Docker push to ghcr.io/${PUBLIC_REPO%%/*}/agent-harbor"
"""
    found = release_violations(old_workflow)
    for needle in ("build-docker-image", "job 'build-docker-arm64'", "packages: write", "release-docker-image",
                   "docker-push-ghcr", "job 'create-docker-manifest'", "docker manifest", "names the image"):
        assert any(needle in f for f in found), f"release check missed {needle!r}: {found}"
    assert not any(":10:" in f for f in found), f"a comment line was flagged: {found}"
    assert not release_violations("jobs:\n  publish:\n    steps:\n      - run: echo ok\n")

    old_nix = "  docker-image = pkgs.dockerTools.buildImage {\n  inherit docker-image docker-image-admin-api;\n"
    assert len(nix_violations(old_nix)) == 2, nix_violations(old_nix)
    assert not nix_violations("  docker-image-admin-api = pkgs.dockerTools.buildImage {\n")

    old_just = "build-docker-image arch='x86_64':\n    nix build\nbuild-docker-admin-api:\n    nix build\n"
    assert justfile_violations(old_just) == [f"{JUSTFILE}: recipe 'build-docker-image'"], \
        justfile_violations(old_just)
    assert not justfile_violations("build-docker-admin-api:\npush-docker-admin-api tag:\nx := 'build-docker'\n")

    assert IMAGE.search("docker pull ghcr.io/agent-harbor/agent-harbor:latest")
    assert not IMAGE.search("FROM ghcr.io/agent-harbor/agent-harbor-nixos-devcontainer-base:latest")


def case_ci_runs_this_check() -> None:
    justfile = read(ROOT, JUSTFILE)
    assert re.search(r"^test-end-user-docker-image-discontinued:", justfile, re.MULTILINE), \
        "Justfile has no test-end-user-docker-image-discontinued recipe"
    ci = read(ROOT, ".github/workflows/ci.yml")
    lint = re.search(r"^  lint:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n)", ci, re.MULTILINE | re.DOTALL)
    assert lint, "ci.yml has no lint job"
    assert "run: just test-end-user-docker-image-discontinued" in lint.group(1), \
        "ci.yml's lint job does not run just test-end-user-docker-image-discontinued"


CASES = (
    case_checks_catch_the_old_tree,
    case_kept_images_remain,
    case_no_release_job_builds_or_pushes_the_image,
    case_the_helm_chart_is_marked_deprecated,
    case_packaging_docker_is_gone,
    case_no_nix_output_or_recipe_builds_the_image,
    case_the_installer_offers_no_image,
    case_ci_runs_this_check,
)


def main() -> int:
    failed = 0
    for case in CASES:
        try:
            case()
        except AssertionError as err:
            failed += 1
            print(f"FAIL {case.__name__}: {err}")
        except Exception:  # noqa: BLE001 - report any crash as a failure of that case
            failed += 1
            print(f"FAIL {case.__name__}: crashed")
            traceback.print_exc()
        else:
            print(f"ok   {case.__name__}")
    print(f"{len(CASES) - failed} of {len(CASES)} cases passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
