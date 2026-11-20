#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Arch repository publishes the files pacman fetches, and the probe reads them.

milestones/2026-11-19-Install-Script-and-Nix-Route.milestones.org, IS-M3;
issues/2026-11-19-the-arch-repository-serves-no-agent-harbor-db-so-pacman-cannot-sync-it-and-the-channel-probe-does-not-notice.org.

pacman syncs a repository by fetching `<Server>/<repo>.db` (and `.files`,
and their `.sig` when the database is signed;
https://man.archlinux.org/man/pacman.conf.5). repo-add writes the database as
`<repo>.db.tar.gz` and makes `<repo>.db` a symlink to it
(https://man.archlinux.org/man/repo-add.8). The upload (`rclone sync`,
scripts/upload-repo-cloudflare.sh) skips symlinks, so arch.agent-harbor.com
served only the `.tar.gz` files and pacman could not sync. The cases:

  - scripts/build-arch-repo.sh's output holds `agent-harbor.db` and
    `agent-harbor.files` as regular files with the same bytes as their
    `.tar.gz`, unsigned and signed (then also the `.sig` files), and no
    symlink at all;
  - the channel probe (scripts/lib/public-channels.sh, probe_arch) reads
    `x86_64/agent-harbor.db`: the database just built, served as that URL,
    is OK at its version, and a repository that serves only
    `agent-harbor.db.tar.gz` is UNREADABLE.

No mocks of the code under test: the real build script runs the real
`repo-add` (pacman, from the dev shell) on real packages, which are minimal
but genuine `.pkg.tar.zst` archives (a `.PKGINFO` and one file) made here.
The signed case signs with a throwaway key in a temporary GNUPGHOME, whose
gpg-agent is stopped afterwards (only that home's agent). The probe's fetcher
is served from files through its own CHANNEL_FIXTURES_DIR hook, as in
tests/check-public-channels-test, because the test must not depend on the live
repository; the bytes served are the ones the build produced.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import traceback

ROOT = Path(__file__).resolve().parents[1]
BUILD = ROOT / "scripts/build-arch-repo.sh"
CHANNELS_LIB = ROOT / "scripts/lib/public-channels.sh"
REPO = "agent-harbor"
VERSION = "0.6.17"

FAILURES: list[str] = []
CHECKS = 0


def check(condition: bool, what: str) -> None:
    global CHECKS
    CHECKS += 1
    if not condition:
        FAILURES.append(what)


def make_package(directory: Path, name: str) -> Path:
    """A minimal genuine Arch package: .PKGINFO and one payload file."""
    stage = directory / f"stage-{name}"
    (stage / "usr/share/doc" / name).mkdir(parents=True)
    (stage / "usr/share/doc" / name / "README").write_text(f"{name}\n")
    (stage / ".PKGINFO").write_text(
        "\n".join([
            f"pkgname = {name}",
            f"pkgbase = {name}",
            f"pkgver = {VERSION}-1",
            f"pkgdesc = {name} (test package)",
            "url = https://agent-harbor.com",
            "builddate = 1700000000",
            "packager = Agent Harbor tests",
            "size = 4",
            "arch = x86_64",
            "license = AGPL-3.0-only",
        ]) + "\n")
    out = directory / f"{name}-{VERSION}-1-x86_64.pkg.tar.zst"
    subprocess.run(["tar", "--zstd", "-cf", str(out), "-C", str(stage), ".PKGINFO", "usr"],
                   check=True)
    return out


def build(input_dir: Path, output_dir: Path, extra: list[str], env: dict[str, str]) -> subprocess.CompletedProcess:
    return subprocess.run(["bash", str(BUILD), "-i", str(input_dir), "-o", str(output_dir), *extra],
                          env=env, capture_output=True, text=True)


def check_published(arch_dir: Path, names: list[str], label: str) -> None:
    for entry in sorted(arch_dir.iterdir()):
        check(not entry.is_symlink(), f"[{label}] {entry.name} is a symlink; the upload skips symlinks")
    for name in names:
        published = arch_dir / name
        source = arch_dir / name.replace(".db", ".db.tar.gz").replace(".files", ".files.tar.gz")
        check(published.exists(), f"[{label}] {name} is missing")
        check(source.exists(), f"[{label}] {source.name} is missing")
        if published.exists() and source.exists():
            check(published.is_file() and not published.is_symlink(), f"[{label}] {name} is not a regular file")
            check(published.read_bytes() == source.read_bytes(), f"[{label}] {name} differs from {source.name}")


def probe(fixtures: Path, scratch: Path) -> str:
    """Run probe_arch against CHANNEL_FIXTURES_DIR; return its record."""
    script = 'source "$1"; probe_arch "$2" "$3"'
    result = subprocess.run(["bash", "-c", script, "_", str(CHANNELS_LIB), str(scratch), VERSION],
                            env={**os.environ, "CHANNEL_FIXTURES_DIR": str(fixtures)},
                            capture_output=True, text=True)
    return result.stdout.strip()


def fixture_key(url: str) -> str:
    return url.split("://", 1)[1].replace("/", "__")


def case_unsigned(work: Path) -> Path:
    packages = work / "packages"
    packages.mkdir()
    make_package(packages, "agent-harbor-cli")
    make_package(packages, "agent-harbor")
    out = work / "repo-unsigned"
    result = build(packages, out, ["--unsigned"], dict(os.environ))
    check(result.returncode == 0, f"[unsigned] build-arch-repo.sh failed: {result.stdout}{result.stderr}")
    if result.returncode == 0:
        check_published(out / "x86_64", [f"{REPO}.db", f"{REPO}.files"], "unsigned")
    return out


def case_signed(work: Path) -> None:
    if shutil.which("gpg") is None:
        check(False, "[signed] gpg is not on PATH; run inside the dev shell")
        return
    home = work / "gnupg"
    home.mkdir(mode=0o700)
    env = {**os.environ, "GNUPGHOME": str(home)}
    try:
        gen = subprocess.run(["gpg", "--batch", "--passphrase", "", "--quick-gen-key",
                              "Agent Harbor test <test@invalid>", "default", "default", "never"],
                             env=env, capture_output=True, text=True)
        check(gen.returncode == 0, f"[signed] could not make a test key: {gen.stderr}")
        if gen.returncode != 0:
            return
        packages = work / "packages-signed"
        packages.mkdir()
        make_package(packages, "agent-harbor-cli")
        out = work / "repo-signed"
        result = build(packages, out, ["--gpg-key-id", "test@invalid"], env)
        check(result.returncode == 0, f"[signed] build-arch-repo.sh failed: {result.stdout}{result.stderr}")
        if result.returncode == 0:
            check_published(out / "x86_64", [f"{REPO}.db", f"{REPO}.files", f"{REPO}.db.sig", f"{REPO}.files.sig"],
                            "signed")
    finally:
        subprocess.run(["gpgconf", "--kill", "gpg-agent"], env=env, capture_output=True)


def case_probe(work: Path, repo: Path) -> None:
    lib_url = subprocess.run(["bash", "-c", 'source "$1"; printf "%s" "$PC_ARCH_URL"', "_", str(CHANNELS_LIB)],
                             capture_output=True, text=True).stdout
    check(lib_url.startswith("https://"), f"[probe] PC_ARCH_URL is '{lib_url}'")
    db = repo / "x86_64" / f"{REPO}.db"
    tgz = repo / "x86_64" / f"{REPO}.db.tar.gz"
    if not (db.exists() and tgz.exists()):
        check(False, "[probe] the built repository has no database to serve")
        return

    # Served as the build made it: the .db is what pacman and the probe read.
    served = work / "served"
    served.mkdir()
    shutil.copyfile(db, served / f"{fixture_key(lib_url + '/x86_64/agent-harbor.db')}.body")
    shutil.copyfile(tgz, served / f"{fixture_key(lib_url + '/x86_64/agent-harbor.db.tar.gz')}.body")
    scratch = work / "scratch"
    scratch.mkdir()
    record = probe(served, scratch).split("\t")
    check(len(record) == 5, f"[probe] record: {record}")
    if len(record) == 5:
        check(record[0] == "arch", f"[probe] channel: {record}")
        check(record[1] == VERSION, f"[probe] version: {record}")
        check(record[2] == f"{lib_url}/x86_64/agent-harbor.db", f"[probe] the URL read is {record[2]}")
        check(record[3] == "OK", f"[probe] status: {record}")

    # Only the .tar.gz served (the live state of 2026-11-19): pacman cannot
    # sync, and the probe must say so.
    only_tgz = work / "only-tgz"
    only_tgz.mkdir()
    shutil.copyfile(tgz, only_tgz / f"{fixture_key(lib_url + '/x86_64/agent-harbor.db.tar.gz')}.body")
    (only_tgz / f"{fixture_key(lib_url + '/x86_64/agent-harbor.db')}.head").write_text("HTTP/2 404 \n")
    record = probe(only_tgz, scratch).split("\t")
    check(len(record) == 5 and record[3] == "UNREADABLE", f"[probe only .tar.gz] want UNREADABLE: {record}")
    check(len(record) == 5 and "HTTP 404" in record[4], f"[probe only .tar.gz] detail: {record}")


def main() -> int:
    for tool in ("repo-add", "bsdtar", "tar", "zstd"):
        if shutil.which(tool) is None:
            print(f"FAIL {tool} is not on PATH; run inside the dev shell (nix develop)", file=sys.stderr)
            return 1
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        try:
            repo = case_unsigned(work)
            case_signed(work)
            case_probe(work, repo)
        except Exception:  # noqa: BLE001 - report any crash as a failure
            FAILURES.append(traceback.format_exc())
    if FAILURES:
        for failure in FAILURES:
            print(f"FAIL {failure}", file=sys.stderr)
        print(f"arch_repo_files_test: {len(FAILURES)} of {CHECKS} checks failed", file=sys.stderr)
        return 1
    print(f"ok: {CHECKS} checks: the Arch repository publishes agent-harbor.db and .files as regular files, "
          "and probe_arch reads x86_64/agent-harbor.db")
    return 0


if __name__ == "__main__":
    sys.exit(main())
