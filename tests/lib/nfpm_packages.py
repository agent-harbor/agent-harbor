# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Build the real packaging/nfpm configs with stand-in payloads, and read them back.

Shared by the nFPM package tests (tests/nfpm_*_test.py). Each test builds
real packages with nfpm, the tool scripts/build-lightweight-packages.sh uses,
from the repository's packaging/nfpm/*.yaml, expanded the way that script
expands them, and reads the result the way each package manager does:
bsdtar for the apk and Arch archives, dpkg-deb for the .deb, rpm -qp for the
.rpm.

The payload binaries, the ah-lib tree, the Appium tree and the Electron app
are stand-in files (see each test's mock justification). The launchers,
systemd units, OpenRC service, polkit policy, desktop entry and maintainer
scripts are the repository's real files, and so are the OpenPGP keyrings: they
are built from packaging/keys/ by scripts/archive_keyring.py, as the release
builds them. The Alpine key of agent-harbor-keys is the stand-in public key
in tests/fixtures/apk-keys/, because packaging/keys/apk/ holds no key until
the production key is minted (its README).

The container helpers run a shell script in a throwaway container created
from a local image with no network, and remove that container by its ID.
"""

from __future__ import annotations

import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# The readers are the release check's own (scripts/check_nfpm_packages.py),
# so the tests read packages exactly as the release does.
sys.path.insert(0, str(ROOT / "scripts"))
from check_nfpm_packages import NAMES as CONFIGS  # noqa: E402,F401
from check_nfpm_packages import (FORMATS, PACKAGERS, apk_hooks, arch_hooks, files, member,  # noqa: E402,F401
                                 packager_only_paths, parity_problems, pkginfo, run)
import apk_keys  # noqa: E402
import archive_keyring  # noqa: E402

VERSION = "0.6.17"
# The stand-in Alpine repository key (tests/fixtures/apk-keys/README.md).
APK_FIXTURE_KEYS = ROOT / "tests/fixtures/apk-keys"
VARIABLE = re.compile(r"\$\{([A-Z_]+)\}")
# Every payload file a config's `contents:` reads from ${BINDIR} or ${LIBDIR}.
BINARIES = ("ah", "ah-fs-snapshots-daemon", "llm-api-proxy", "oq", "ah-mcp-connector",
            "agentharborfs-fuse", "agentharborfs-daemon", "appium", "codex", "codex-acp", "claude-code-acp")
TOOLS = ("nfpm", "bsdtar", "dpkg-deb", "rpm")
# The CLI the Electron app carries in resources/cli/ that the agent-harbor
# payload also carries in bin/ (electron-builder.yml's extraResources).
ELECTRON_CLI = ("ah", "ah-fs-snapshots-daemon", "llm-api-proxy", "oq", "ah-mcp-connector")


def require_tools(*tools: str) -> None:
    for tool in tools or TOOLS:
        if not shutil.which(tool):
            raise AssertionError(f"{tool} is not on PATH: run inside the dev shell")


def stage(work: Path, ah_script: str | None = None) -> dict[str, str]:
    """Stand-in payload directories plus the repository's own packaging files.

    The keys are the variables scripts/build-lightweight-packages.sh expands.
    `ah_script`, when given, becomes the payload `bin/ah` (an executable
    script), for tests that run the maintainer scripts' activation.
    """
    bindir, libdir, app = work / "bin", work / "lib", work / "electron-app"
    for directory in (bindir, libdir / "appium", libdir / "claude-code-acp", work / "ah-lib", app / "resources/cli"):
        directory.mkdir(parents=True)
    for directory, names in ((bindir, BINARIES),
                             (libdir, ("libagentharborfs_interpose_shim.so",)),
                             (libdir / "appium", ("package.json",)),
                             (libdir / "claude-code-acp", ("package.json",)),
                             (work / "ah-lib", ("README.md",)),
                             (app, ("agent-harbor-gui",)),
                             (app / "resources/cli", ELECTRON_CLI + ("ah-background",))):
        for name in names:
            (directory / name).write_text(f"stand-in {name}\n")
    # The real trees (claude-code-acp's and Appium's node_modules, the
    # Electron app) hold symbolic links and names with spaces, which the
    # listings print differently from regular files: one of each, so that the
    # readers are shown to agree on them across the four formats.
    (libdir / "claude-code-acp" / "a file with spaces.txt").write_text("stand-in\n")
    (libdir / "claude-code-acp" / "cli-link").symlink_to("package.json")
    if ah_script is not None:
        (bindir / "ah").write_text(ah_script)
        (app / "resources/cli/ah").write_text(ah_script)
    for binary in BINARIES:
        (bindir / binary).chmod(0o755)
    for binary in ELECTRON_CLI + ("ah-background",):
        (app / "resources/cli" / binary).chmod(0o755)
    # The nFPM package carries the app with its CLI copies replaced by links
    # into the payload's bin/, staged by the script the release build runs.
    stage_electron(app, work / "electron")
    # The keyring packages' files, from the repository's trusted keys.
    archive_keyring.build(ROOT / "packaging/keys", work / "keyring")
    archive_keyring.build_pacman(ROOT / "packaging/keys", work / "keyring")
    # The Alpine key files alone, as build-lightweight-packages.sh stages them.
    (work / "apk-keys").mkdir()
    for name, content in apk_keys.load_keys(APK_FIXTURE_KEYS):
        (work / "apk-keys" / name).write_bytes(content)
    return {
        "VERSION": VERSION,
        "ARCH": "amd64",
        "BINDIR": str(bindir),
        "LIBDIR": str(libdir),
        "SCRIPTS_DIR": str(ROOT / "packaging/nfpm/scripts"),
        "LAUNCHER_DIR": str(ROOT / "packaging/nfpm/launchers"),
        "SYSTEMD_DIR": str(ROOT / "packaging/systemd"),
        "POLKIT_DIR": str(ROOT / "packaging/linux/polkit"),
        "OPENRC_DIR": str(ROOT / "packaging/openrc"),
        "AHLIB_DIR": str(work / "ah-lib"),
        "ELECTRON_DIR": str(work / "electron"),
        "DESKTOP_DIR": str(ROOT / "packaging/nfpm/desktop"),
        "KEYRING_DIR": str(work / "keyring"),
        "APK_KEYS_DIR": str(work / "apk-keys"),
    }


def agent_harbor_payloads() -> tuple[str, ...]:
    """The agent-harbor package's own bin/ payloads: its config's `${BINDIR}/<name>` sources."""
    text = (ROOT / "packaging/nfpm/agent-harbor.yaml").read_text()
    return tuple(re.findall(r"^  - src: \$\{BINDIR\}/(\S+)$", text, re.M))


def stage_electron(app: Path, destination: Path) -> None:
    """Stage `app` at `destination` as scripts/build-lightweight-packages.sh does for nFPM."""
    result = subprocess.run(["bash", str(ROOT / "scripts/stage-nfpm-electron-tree.sh"), str(app), str(destination),
                             *agent_harbor_payloads()], capture_output=True, text=True)
    if result.returncode:
        raise AssertionError(f"stage-nfpm-electron-tree.sh failed: {result.stderr}")


def expand(text: str, variables: dict[str, str]) -> str:
    """Expand `${NAME}` as build-lightweight-packages.sh does, refusing unknown names."""
    unknown = sorted(set(VARIABLE.findall(text)) - set(variables))
    if unknown:
        raise AssertionError(f"nfpm config uses variables this test does not stage: {unknown}")
    return VARIABLE.sub(lambda match: variables[match.group(1)], text)


def config_text(name: str, variables: dict[str, str]) -> str:
    """The repository's packaging/nfpm/<name>.yaml, expanded."""
    return expand((ROOT / f"packaging/nfpm/{name}.yaml").read_text(), variables)


def build(config_text: str, packager: str, output: Path) -> Path:
    output.mkdir(parents=True)
    config = output / "nfpm.yaml"
    config.write_text(config_text)
    result = subprocess.run(["nfpm", "package", "--config", str(config), "--packager", packager,
                             "--target", f"{output}/"], capture_output=True, text=True)
    if result.returncode:
        raise AssertionError(f"nfpm {packager} failed: {result.stderr}")
    (package,) = [path for path in output.iterdir() if path != config]
    return package


DEPENDS_BLOCK = re.compile(r"^(?P<indent> *)depends:\n(?P<items>(?:(?P=indent)  (?:- |#).*\n)+)", re.M)


KEYRING = "agent-harbor-archive-keyring"
# The keyring package of each format: agent-harbor depends on its format's.
KEYRINGS = (KEYRING, "agent-harbor-keyring", "agent-harbor-keys")


def keep_only_own_depends(text: str, keep_keyring: bool = False) -> str:
    """The config with every dependency on a distribution package removed.

    Kept: the dependencies on Agent Harbor's own packages and the apk's
    negated dependencies (`!name`, apk's conflicts). A `depends:` list left
    empty is removed with its key, so an override falls back to the default
    list. For the container tests, whose images have no network: what they
    check is the relations between Agent Harbor's packages and the
    maintainer scripts, not the distribution's dependency resolution.

    The dependency on the format's keyring package (KEYRINGS) is dropped too
    unless `keep_keyring`: a test that installs only the packages it is about
    need not build the keyring package. tests/nfpm_package_relations_test.py
    keeps it, and installs the keyring package with the others.
    """
    def own(line: str) -> bool:
        name = line.split("- ", 1)[1].strip().strip("'\"")
        base = re.split(r"[\s(<>=]", name, maxsplit=1)[0]
        return name.startswith(("!", "agent-harbor")) and (keep_keyring or base not in KEYRINGS)

    def keep(match: re.Match[str]) -> str:
        items = [line for line in match.group("items").splitlines(keepends=True)
                 if not line.lstrip().startswith("#") and own(line)]
        return f"{match.group('indent')}depends:\n{''.join(items)}" if items else ""
    return DEPENDS_BLOCK.sub(keep, text)


class Container:
    """A throwaway container from a local image, without network unless asked, removed by its ID."""

    def __init__(self, image: str, mounts: dict[Path, str], options: tuple[str, ...] = (), network: bool = False):
        """`options` are extra `docker create` options (a test that needs a
        different seccomp profile, for example). `network` gives the container
        docker's default network, for a test that reads a distribution's real
        archive."""
        if not shutil.which("docker"):
            raise AssertionError("docker is not on PATH")
        volumes = [argument for source, target in mounts.items() for argument in ("-v", f"{source}:{target}:ro")]
        created = subprocess.run(["docker", "create", "--network", "bridge" if network else "none", *options, *volumes, image, "sleep", "3600"],
                                 capture_output=True, text=True)
        if created.returncode:
            raise AssertionError(f"docker create {image} failed: {created.stderr}")
        self.id = created.stdout.strip()
        subprocess.run(["docker", "start", self.id], capture_output=True, text=True, check=True)

    def sh(self, script: str, check: bool = True, timeout: int = 300) -> subprocess.CompletedProcess[str]:
        result = subprocess.run(["docker", "exec", self.id, "sh", "-c", script], capture_output=True, text=True,
                                timeout=timeout)
        if check and result.returncode:
            raise AssertionError(f"exit {result.returncode}: {script}\n{result.stdout}{result.stderr}")
        return result

    def __enter__(self) -> "Container":
        return self

    def __exit__(self, *_exc: object) -> None:
        subprocess.run(["docker", "rm", "-f", self.id], capture_output=True, check=False)
