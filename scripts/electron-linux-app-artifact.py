#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Hand the Electron Linux x64 app from one release job to another.

The release workflow builds the Electron Linux x64 app once, in "Build
Electron Linux (x64)", and the Linux packages job reuses it for the unified
`agent-harbor` packages (specs/Packaging.md § "WebUI embedding and
verification", Build contract; BPP-M2m). This module is both halves of that
hand-over:

* `derivations` evaluates, on a clean tree, the Nix derivations whose outputs
  the app's bundled CLI is: what `just stage-electron-linux-portable-cli-x64
  --print-derivations` and `scripts/stage-linux-cli-binaries.sh x64
  --print-derivation` print. The release outputs refuse a dirty tree at
  evaluation, so the producer records them on its clean checkout, before
  its build writes anything.
* `pack` writes `electron-app/release/<version>/linux-unpacked` as one tar
  archive (sorted names, numeric owners, modes and symlinks kept:
  `actions/upload-artifact` keeps neither) and a manifest naming the commit,
  the app version, the archive's SHA-256, two digests of the tree (with and
  without file modes), those derivations and the SHA-256 of each file in
  `resources/cli/`.
* `unpack` refuses an archive that does not match its manifest, a manifest of
  another commit or version, or derivations that differ from the consumer's
  own evaluation; then it unpacks the app and requires the unpacked tree to
  have the manifest's digest. With `--cli-dir` it also copies the app's
  `resources/cli/` files there, each checked against the manifest's SHA-256,
  for the Linux packages job to package as its own CLI payloads instead of
  building them again: those builds are not byte-reproducible, so a second
  build gave the unified packages other bytes than the app's (v0.6.18,
  issues/2026-12-07-ah-portable-release-is-not-byte-reproducible.org).
* `verify-package` / `verify-unified` read a built .deb, .rpm, .apk or Arch
  package and refuse one whose
  `usr/lib/agent-harbor/pkg/<version>/opt/agent-harbor/electron/` tree does
  not have the manifest's content digest (packaging/nfpm/agent-harbor.yaml
  maps `${ELECTRON_DIR}/` there). The package carries the app's CLI as
  links into its own `bin/` (scripts/stage-nfpm-electron-tree.sh, BPP-M2p
  size follow-up), so a link that leaves the app is read as the package file
  it resolves to: the tree is compared as the app sees it, and the package
  passes exactly when those files have the bytes the manifest recorded.

The tree digests are SHA-256 over one record per entry, in path order:
`tree_sha256` covers directories, regular files and symlinks with their type,
path, permission bits and content digest or link target; `content_sha256`
covers regular files and symlinks without the permission bits, because a
package format may normalise modes and adds its own directory entries.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import posixpath
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
from typing import IO, Iterable, Iterator

ROOT = Path(__file__).resolve().parents[1]
ARTIFACT = "electron-linux-x64-app"
ARCHIVE_NAME = f"{ARTIFACT}.tar"
MANIFEST_NAME = f"{ARTIFACT}.json"
TOP = "linux-unpacked"
SCHEMA = 1
# Where the unified package carries the app (packaging/nfpm/agent-harbor.yaml).
ELECTRON_IN_PACKAGE = re.compile(r"^usr/lib/agent-harbor/pkg/([^/]+)/opt/agent-harbor/electron/(.+)$")
# The unified package of each format scripts/build-lightweight-packages.sh
# writes: the package name `agent-harbor`, then the version, which always
# starts with a digit. The split packages (agent-harbor-fs, -cli, -ai-tools)
# and the `-nix` bundler packages do not match.
UNIFIED_PACKAGES = {
    "deb": re.compile(r"^agent-harbor_[0-9][^/]*_amd64\.deb$"),
    "rpm": re.compile(r"^agent-harbor-[0-9][^/]*\.x86_64\.rpm$"),
    "apk": re.compile(r"^agent-harbor_[0-9][^/]*\.apk$"),
    "archlinux": re.compile(r"^agent-harbor-[0-9][^/]*\.pkg\.tar\.zst$"),
}
# The two producers of the app's CLI derivations, run through the Justfile's
# shell (scripts/nix-env.sh) so that the platform source shim applies
# (scripts/nix-override-shim.sh).
DERIVATION_COMMANDS = (
    "bash scripts/stage-electron-linux-portable-cli.sh --print-derivations",
    "bash scripts/stage-linux-cli-binaries.sh x64 --print-derivation",
)
CHUNK = 1 << 20


class ArtifactError(Exception):
    """The artifact, its manifest or a package does not match what is expected."""


# --- tree digests --------------------------------------------------------


def _sha256_stream(stream: IO[bytes]) -> str:
    digest = hashlib.sha256()
    while chunk := stream.read(CHUNK):
        digest.update(chunk)
    return digest.hexdigest()


def file_sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return _sha256_stream(stream)


def tree_records(root: Path) -> dict[str, tuple[str, int, str]]:
    """Map each path under `root` to (type, permission bits, digest or target).

    Type is `d`, `f` or `l`. Anything else (a device, a FIFO, a socket) has no
    place in an application tree and is refused. Symlinks are not followed.
    """
    if not root.is_dir() or root.is_symlink():
        raise ArtifactError(f"not a directory: {root}")
    records: dict[str, tuple[str, int, str]] = {}
    for directory, directories, files in os.walk(root):
        directories.sort()
        for name in sorted(directories + files):
            path = Path(directory) / name
            relative = path.relative_to(root).as_posix()
            info = path.lstat()
            mode = stat.S_IMODE(info.st_mode)
            if stat.S_ISLNK(info.st_mode):
                records[relative] = ("l", 0, os.readlink(path))
            elif stat.S_ISDIR(info.st_mode):
                records[relative] = ("d", mode, "")
            elif stat.S_ISREG(info.st_mode):
                records[relative] = ("f", mode, file_sha256(path))
            else:
                raise ArtifactError(f"unsupported file type in the app tree: {relative}")
    # os.walk does not descend into symlinked directories, so none is listed twice.
    return records


def digests(records: dict[str, tuple[str, int, str]]) -> tuple[str, str]:
    """Return (tree_sha256, content_sha256) of a tree's records."""
    tree, content = hashlib.sha256(), hashlib.sha256()
    for path in sorted(records):
        kind, mode, value = records[path]
        tree.update(f"{kind}\0{path}\0{mode:o}\0{value}\n".encode())
        if kind != "d":
            content.update(f"{kind}\0{path}\0{value}\n".encode())
    return tree.hexdigest(), content.hexdigest()


# --- derivations ---------------------------------------------------------


def parse_derivations(text: str) -> dict[str, str]:
    """Parse the `<attribute>\\t<drv>` lines both stagers print."""
    derivations: dict[str, str] = {}
    for line in text.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        if len(parts) != 2 or not parts[1].startswith("/nix/store/") or not parts[1].endswith(".drv"):
            raise ArtifactError(f"not an <attribute>\\t<derivation> line: {line!r}")
        attribute, derivation = parts
        if attribute in derivations:
            raise ArtifactError(f"attribute listed twice: {attribute}")
        derivations[attribute] = derivation
    if not any(name.startswith("ah-portable") for name in derivations) or \
            not any(name.startswith("ah-background-portable") for name in derivations):
        raise ArtifactError(f"the derivations lack the CLI or the Background Process: {sorted(derivations)}")
    return derivations


def evaluate_derivations(root: Path = ROOT, environment: dict[str, str] | None = None) -> dict[str, str]:
    """Evaluate the app's CLI derivations in `root`, for the current channel."""
    output = []
    for command in DERIVATION_COMMANDS:
        result = subprocess.run([str(root / "scripts/nix-env.sh"), "-c", command], cwd=root, env=environment,
                                capture_output=True, text=True)
        if result.returncode:
            raise ArtifactError(f"`{command}` failed (exit {result.returncode}): {result.stderr[-3000:]}")
        output.append(result.stdout)
    return parse_derivations("".join(output))


# --- pack ----------------------------------------------------------------


def _tarinfo(name: str, record: tuple[str, int, str], size: int, mtime: float) -> tarfile.TarInfo:
    kind, mode, value = record
    info = tarfile.TarInfo(name)
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    info.mtime = int(mtime)
    info.mode = mode
    if kind == "d":
        info.type = tarfile.DIRTYPE
    elif kind == "l":
        info.type = tarfile.SYMTYPE
        info.linkname = value
        info.mode = 0o777
    else:
        info.type = tarfile.REGTYPE
        info.size = size
    return info


def pack(app: Path, derivations: dict[str, str], output_dir: Path, *, commit: str, version: str) -> dict:
    """Write the archive and its manifest into `output_dir`; return the manifest."""
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ArtifactError(f"not a full commit id: {commit!r}")
    if not version:
        raise ArtifactError("empty app version")
    records = tree_records(app)
    cli = app / "resources/cli"
    if not cli.is_dir():
        raise ArtifactError(f"the app has no resources/cli/: {app}")
    output_dir.mkdir(parents=True, exist_ok=True)
    archive = output_dir / ARCHIVE_NAME
    with tarfile.open(archive, "w", format=tarfile.PAX_FORMAT) as tar:
        root_info = app.lstat()
        tar.addfile(_tarinfo(TOP, ("d", stat.S_IMODE(root_info.st_mode), ""), 0, root_info.st_mtime))
        for relative in sorted(records):
            path = app / relative
            info = path.lstat()
            entry = _tarinfo(f"{TOP}/{relative}", records[relative], info.st_size, info.st_mtime)
            if entry.isreg():
                with path.open("rb") as stream:
                    tar.addfile(entry, stream)
            else:
                tar.addfile(entry)
    tree_sha256, content_sha256 = digests(records)
    manifest = {
        "schema": SCHEMA,
        "commit": commit,
        "version": version,
        "archive": ARCHIVE_NAME,
        "archive_sha256": file_sha256(archive),
        "tree_sha256": tree_sha256,
        "content_sha256": content_sha256,
        "derivations": dict(sorted(derivations.items())),
        "cli_sha256": {path.name: file_sha256(path) for path in sorted(cli.iterdir())
                       if path.is_file() and not path.is_symlink()},
    }
    (output_dir / MANIFEST_NAME).write_text(json.dumps(manifest, indent=2) + "\n")
    return manifest


# --- unpack --------------------------------------------------------------


def read_manifest(path: Path) -> dict:
    try:
        manifest = json.loads(path.read_text())
    except (OSError, ValueError) as error:
        raise ArtifactError(f"cannot read the manifest {path}: {error}") from error
    required = {"schema", "commit", "version", "archive", "archive_sha256", "tree_sha256", "content_sha256",
                "derivations"}
    if not isinstance(manifest, dict) or not required <= manifest.keys() or manifest["schema"] != SCHEMA:
        raise ArtifactError(f"not a schema {SCHEMA} {ARTIFACT} manifest: {path}")
    return manifest


def check_manifest(manifest: dict, archive: Path, *, commit: str, version: str,
                   derivations: dict[str, str] | None) -> None:
    """Refuse the archive unless it is the one this checkout should receive.

    `derivations` None skips the derivation check: only for a caller that
    has checked them itself.
    """
    actual = file_sha256(archive)
    if actual != manifest["archive_sha256"]:
        raise ArtifactError(f"the archive's SHA-256 is {actual}, the manifest says {manifest['archive_sha256']}")
    if manifest["commit"] != commit:
        raise ArtifactError(f"the app was built from commit {manifest['commit']}, this checkout is {commit}")
    if manifest["version"] != version:
        raise ArtifactError(f"the app is version {manifest['version']}, electron-app/package.json says {version}")
    if derivations is not None and manifest["derivations"] != derivations:
        differing = sorted(name for name in manifest["derivations"].keys() | derivations.keys()
                           if manifest["derivations"].get(name) != derivations.get(name))
        raise ArtifactError("the app's CLI derivations differ from this checkout's evaluation: "
                            + ", ".join(f"{name}: app {manifest['derivations'].get(name)}, "
                                        f"here {derivations.get(name)}" for name in differing))


def _checked_members(tar: tarfile.TarFile) -> Iterator[tarfile.TarInfo]:
    """Yield the archive's members, refusing any that pack never writes."""
    for member in tar:
        path = PurePosixPath(member.name)
        if path.is_absolute() or ".." in path.parts or path.parts[:1] != (TOP,):
            raise ArtifactError(f"unexpected path in the archive: {member.name!r}")
        if not (member.isreg() or member.isdir() or member.issym()):
            raise ArtifactError(f"unexpected entry type in the archive: {member.name!r}")
        if member.issym():
            target = PurePosixPath(member.linkname)
            depth = len(path.parts) - 2
            if target.is_absolute() or _escapes(target, depth):
                raise ArtifactError(f"a link leaves the app: {member.name!r} -> {member.linkname!r}")
        yield member


def _escapes(target: PurePosixPath, depth: int) -> bool:
    """Whether a relative link at `depth` directories below the app root leaves it."""
    level = depth
    for part in target.parts:
        if part == "..":
            level -= 1
            if level < 0:
                return True
        elif part != ".":
            level += 1
    return False


def _check_links_stay_inside(app: Path, records: dict[str, tuple[str, int, str]]) -> None:
    """Refuse a link that resolves outside `app` once every link is in place.

    `_checked_members` judges each link target lexically, which a chain of
    links can defeat (`a -> .` and `x -> a/a/../..` look harmless one at a
    time); resolving the extracted links catches that.
    """
    root = os.path.realpath(app)
    for relative, (kind, _, target) in records.items():
        if kind != "l":
            continue
        resolved = os.path.realpath(app / relative)
        if resolved != root and not resolved.startswith(root + os.sep):
            raise ArtifactError(f"a link leaves the app: {relative!r} -> {target!r}")


def unpack(artifact_dir: Path, destination: Path, *, commit: str, version: str,
           derivations: dict[str, str] | None) -> dict:
    """Check the artifact, then unpack its app at `destination`; return the manifest."""
    manifest = read_manifest(artifact_dir / MANIFEST_NAME)
    archive = artifact_dir / manifest["archive"]
    if manifest["archive"] != ARCHIVE_NAME or not archive.is_file():
        raise ArtifactError(f"the artifact has no {ARCHIVE_NAME}: {artifact_dir}")
    check_manifest(manifest, archive, commit=commit, version=version, derivations=derivations)
    destination.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=f".{ARTIFACT}-", dir=destination.parent))
    try:
        try:
            with tarfile.open(archive, "r:") as tar:
                # The "tar" filter also refuses a member written through an
                # extracted link to outside the staging directory
                # (https://docs.python.org/3/library/tarfile.html#tarfile.tar_filter).
                tar.extractall(staging, members=_checked_members(tar), filter="tar")
        except tarfile.TarError as error:
            raise ArtifactError(f"cannot unpack {archive}: {error}") from error
        unpacked = staging / TOP
        records = tree_records(unpacked)
        _check_links_stay_inside(unpacked, records)
        tree_sha256, _ = digests(records)
        if tree_sha256 != manifest["tree_sha256"]:
            raise ArtifactError(f"the unpacked tree's digest is {tree_sha256}, "
                                f"the manifest says {manifest['tree_sha256']}")
        if destination.is_symlink() or destination.is_file():
            destination.unlink()
        elif destination.exists():
            shutil.rmtree(destination)
        unpacked.rename(destination)
    finally:
        shutil.rmtree(staging, ignore_errors=True)
    return manifest


def extract_cli(app: Path, manifest: dict, cli_dir: Path) -> dict[str, str]:
    """Copy the app's `resources/cli/` files to `cli_dir`; return name -> SHA-256.

    The files must be exactly the ones the manifest's `cli_sha256` names, as
    regular files, and each copy must have the recorded digest. `cli_dir`
    must not exist yet; it is filled beside its final path and renamed into
    place, so a refusal leaves nothing there.
    """
    expected = manifest.get("cli_sha256")
    if not isinstance(expected, dict) or not expected:
        raise ArtifactError("the manifest records no CLI files (cli_sha256)")
    cli = app / "resources/cli"
    if not cli.is_dir() or cli.is_symlink():
        raise ArtifactError(f"the app has no resources/cli/: {app}")
    present = sorted(path.name for path in cli.iterdir() if path.is_file() and not path.is_symlink())
    if present != sorted(expected):
        raise ArtifactError(f"the app's resources/cli/ holds {present}, the manifest names {sorted(expected)}")
    if cli_dir.exists() or cli_dir.is_symlink():
        raise ArtifactError(f"the CLI directory exists: {cli_dir}")
    cli_dir.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=f".{cli_dir.name}-", dir=cli_dir.parent))
    try:
        for name in present:
            copy = staging / name
            shutil.copy2(cli / name, copy)
            digest = file_sha256(copy)
            if digest != expected[name]:
                raise ArtifactError(f"resources/cli/{name} has SHA-256 {digest}, the manifest says {expected[name]}")
        staging.rename(cli_dir)
    finally:
        shutil.rmtree(staging, ignore_errors=True)
    return {name: expected[name] for name in present}


# --- packages ------------------------------------------------------------


def _package_tar_stream(package: Path) -> tuple[subprocess.Popen | None, IO[bytes]]:
    """Open the payload of a package as an uncompressed or gzip'd tar stream."""
    name = package.name
    if name.endswith(".deb"):
        command = ["dpkg-deb", "--fsys-tarfile", str(package)]
    elif name.endswith(".rpm"):
        # libarchive reads the rpm payload and writes it out again as tar.
        command = ["bsdtar", "-cf", "-", "--format", "pax", f"@{package}"]
    elif name.endswith(".pkg.tar.zst"):
        command = ["zstd", "-dcq", str(package)]
    elif name.endswith(".apk"):
        # An .apk is gzip'd tar segments, concatenated; gzip reads every member.
        return None, gzip.open(package, "rb")
    else:
        raise ArtifactError(f"not a .deb, .rpm, .apk or .pkg.tar.zst package: {package}")
    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    assert process.stdout is not None
    return process, process.stdout


def package_records(package: Path) -> tuple[str, dict[str, tuple[str, int, str]]]:
    """Return the package's version directory and the records of its Electron tree."""
    process, stream = _package_tar_stream(package)
    versions: set[str] = set()
    records: dict[str, tuple[str, int, str]] = {}
    seen: dict[str, str] = {}
    # Links that leave the Electron tree, resolved once every file is seen:
    # relative path in the tree -> (package path, link target).
    leaving: dict[str, tuple[str, str]] = {}
    try:
        # ignore_zeros: an .apk's segments each end in their own end-of-archive blocks.
        with tarfile.open(fileobj=stream, mode="r|", ignore_zeros=True) as tar:
            for member in tar:
                name = member.name.lstrip("/")
                name = name[2:] if name.startswith("./") else name
                if member.isreg():
                    reader = tar.extractfile(member)
                    assert reader is not None
                    seen[name] = _sha256_stream(reader)
                match = ELECTRON_IN_PACKAGE.match(name.rstrip("/"))
                if not match:
                    continue
                versions.add(match.group(1))
                relative = match.group(2)
                if member.isdir():
                    continue
                if member.issym():
                    target = PurePosixPath(member.linkname)
                    if not target.is_absolute() and _escapes(target, len(PurePosixPath(relative).parts) - 1):
                        leaving[relative] = (name.rstrip("/"), member.linkname)
                    else:
                        records[relative] = ("l", 0, member.linkname)
                elif member.isreg():
                    records[relative] = ("f", 0, seen[name])
                elif member.islnk():
                    target = member.linkname.lstrip("/")
                    target = target[2:] if target.startswith("./") else target
                    if target not in seen:
                        raise ArtifactError(f"{package.name}: hard link to an unseen file: {name}")
                    records[relative] = ("f", 0, seen[target])
                else:
                    raise ArtifactError(f"{package.name}: unsupported entry in the Electron tree: {name}")
    except (tarfile.TarError, OSError, EOFError) as error:
        raise ArtifactError(f"cannot read {package}: {error}") from error
    finally:
        stream.close()
        if process is not None:
            assert process.stderr is not None
            stderr = process.stderr.read().decode(errors="replace")
            process.stderr.close()
            if process.wait() != 0:
                raise ArtifactError(f"cannot read {package}: {stderr.strip()[-2000:]}")
    for relative, (name, target) in sorted(leaving.items()):
        resolved = posixpath.normpath(posixpath.join(posixpath.dirname(name), target))
        if resolved.startswith("../") or resolved not in seen:
            raise ArtifactError(f"{package.name}: {relative} links to {target}, which is not a file the package "
                                f"carries ({resolved})")
        records[relative] = ("f", 0, seen[resolved])
    if len(versions) != 1:
        raise ArtifactError(f"{package.name}: expected one usr/lib/agent-harbor/pkg/<version>/opt/agent-harbor/"
                            f"electron/ tree, found {len(versions)} ({sorted(versions)})")
    if not records:
        raise ArtifactError(f"{package.name}: its Electron tree has no files")
    return versions.pop(), records


def verify_package(manifest: dict, package: Path) -> str:
    """Refuse a package whose Electron tree lacks the manifest's content digest."""
    _, records = package_records(package)
    _, content_sha256 = digests(records)
    if content_sha256 != manifest["content_sha256"]:
        raise ArtifactError(f"{package.name}: its Electron tree's content digest is {content_sha256}, "
                            f"the {ARTIFACT} manifest says {manifest['content_sha256']}")
    return content_sha256


def unified_packages(dist: Path) -> list[Path]:
    """The unified agent-harbor .deb, .rpm, .apk and Arch package in `dist`, one of each."""
    if not dist.is_dir():
        raise ArtifactError(f"no package directory: {dist}")
    found = []
    for kind, pattern in UNIFIED_PACKAGES.items():
        matches = sorted(path for path in dist.iterdir() if path.is_file() and pattern.match(path.name))
        if len(matches) != 1:
            raise ArtifactError(f"expected one unified agent-harbor {kind} package in {dist}, "
                                f"found {[path.name for path in matches]}")
        found += matches
    return found


# --- checkout facts and CLI ----------------------------------------------


def checkout_commit(root: Path) -> str:
    result = subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True, text=True)
    if result.returncode:
        raise ArtifactError(f"cannot read HEAD in {root}: {result.stderr.strip()}")
    return result.stdout.strip()


def app_version(root: Path) -> str:
    return json.loads((root / "electron-app/package.json").read_text())["version"]


def default_app_dir(root: Path) -> Path:
    return root / "electron-app/release" / app_version(root) / TOP


def main(argv: Iterable[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--root", type=Path, default=ROOT, help="the agent-harbor checkout (default: this one)")
    commands = parser.add_subparsers(dest="command", required=True)

    derivations = commands.add_parser("derivations", help="evaluate the app's CLI derivations (clean tree)")
    derivations.add_argument("--output", type=Path, required=True)

    pack_command = commands.add_parser("pack", help="archive the unpacked app and write its manifest")
    pack_command.add_argument("--derivations", type=Path, required=True, help="the `derivations` output")
    pack_command.add_argument("--output-dir", type=Path, required=True)
    pack_command.add_argument("--app", type=Path, help="default: electron-app/release/<version>/linux-unpacked")

    unpack_command = commands.add_parser("unpack", help="check the artifact, then unpack the app")
    unpack_command.add_argument("--artifact-dir", type=Path, required=True)
    unpack_command.add_argument("--destination", type=Path,
                                help="default: electron-app/release/<version>/linux-unpacked")
    unpack_command.add_argument("--cli-dir", type=Path,
                                help="also copy the app's checked resources/cli/ files here (must not exist)")

    verify_command = commands.add_parser("verify-package", help="check packages' Electron tree")
    verify_command.add_argument("--manifest", type=Path, required=True)
    verify_command.add_argument("packages", type=Path, nargs="+")

    unified_command = commands.add_parser("verify-unified", help="check the unified packages in a directory")
    unified_command.add_argument("--manifest", type=Path, required=True)
    unified_command.add_argument("--dist", type=Path, required=True)

    arguments = parser.parse_args(list(argv) if argv is not None else None)
    root = arguments.root.resolve()
    try:
        if arguments.command == "derivations":
            evaluated = evaluate_derivations(root)
            arguments.output.parent.mkdir(parents=True, exist_ok=True)
            arguments.output.write_text("".join(f"{name}\t{path}\n" for name, path in sorted(evaluated.items())))
            print("".join(f"{name}\t{path}\n" for name, path in sorted(evaluated.items())), end="")
        elif arguments.command == "pack":
            manifest = pack(arguments.app or default_app_dir(root), parse_derivations(arguments.derivations.read_text()),
                            arguments.output_dir, commit=checkout_commit(root), version=app_version(root))
            print(json.dumps(manifest, indent=2))
        elif arguments.command == "unpack":
            destination = arguments.destination or default_app_dir(root)
            manifest = unpack(arguments.artifact_dir, destination, commit=checkout_commit(root),
                              version=app_version(root), derivations=evaluate_derivations(root))
            print(f"{ARTIFACT}: commit {manifest['commit']}, version {manifest['version']}, "
                  f"{len(manifest['derivations'])} derivations match; unpacked at {destination} "
                  f"(tree {manifest['tree_sha256']})")
            if arguments.cli_dir:
                extracted = extract_cli(destination, manifest, arguments.cli_dir)
                for name, digest in extracted.items():
                    print(f"{arguments.cli_dir / name}: {digest}")
        else:
            manifest = read_manifest(arguments.manifest)
            packages = arguments.packages if arguments.command == "verify-package" else unified_packages(arguments.dist)
            for package in packages:
                verify_package(manifest, package)
                print(f"{package.name}: Electron tree matches {ARTIFACT} (content {manifest['content_sha256']})")
    except ArtifactError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
