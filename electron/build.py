#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Build Agent Harbor's Electron from source on a persistent build executor.

specs/Agent-Harbor-Electron.md § Build and Release, and AHE-AREQ4: the build
is a cached artifact, made here once and consumed by hash. Run by
.github/workflows/electron-build.yml, or by hand on the executor with the same
commands. Needs Python 3.11 or newer (tomllib).

    build.py plan        [--platform P] [--expect-version V]
    build.py check-disk  [--root DIR] [--min-free-gb N] [--dry-run]
    build.py sync        --root DIR [--dry-run]
    build.py verify-source --root DIR
    build.py patch       --root DIR [--patches DIR]
    build.py build       --root DIR --platform P
    build.py package     --root DIR --platform P
    build.py record      --root DIR --platform P
    build.py publish     --root DIR --platform P
    build.py all         --root DIR --platform P [--expect-version V]

Executor layout under --root (default $AHE_ELECTRON_ROOT): `src/` is the
gclient root (`src/.gclient`, `src/src/electron`, `src/src/out/Release-<P>`),
`git-cache/` the gclient cache, `depot_tools/`, `sdk/` the downloaded macOS
SDKs, `dist/<build id>/<P>/` the packaged files, `measurements/` one JSON file
per phase run. The checkout and the build output persist between builds, so a
patch-only change rebuilds incrementally.
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform as host_platform
import re
import resource
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import urllib.request
import zipfile


HERE = Path(__file__).resolve().parent
DEFAULT_CONFIG = HERE / "build.toml"
DEFAULT_PATCHES = HERE / "patches"
SOURCE_URL = "https://github.com/electron/electron"
DEPOT_TOOLS_URL = "https://chromium.googlesource.com/chromium/tools/depot_tools.git"
PATCH_NAME = re.compile(r"^\d{4}-[A-Za-z0-9._-]+\.patch$")
SERIES_DOCS = {"README.md"}
GIT_IDENTITY = ["-c", "user.name=Agent Harbor Electron build", "-c", "user.email=electron-build@agent-harbor.invalid",
                "-c", "commit.gpgsign=false"]


class BuildError(Exception):
    """The build cannot go on; the message says why."""


def log(message: str) -> None:
    print(f"electron-build: {message}", flush=True)


# --------------------------------------------------------------------------
# Configuration.


def load_config(path: Path) -> dict:
    cfg = tomllib.loads(path.read_text())
    electron = cfg["electron"]
    if electron["tag"] != f"v{electron['version']}":
        raise BuildError(f"{path}: tag {electron['tag']} is not v{electron['version']}")
    if not re.fullmatch(r"[0-9a-f]{40}", electron["commit"]):
        raise BuildError(f"{path}: commit must be the tag's full 40-hex commit")
    if not isinstance(electron["ah_build"], int) or electron["ah_build"] < 1:
        raise BuildError(f"{path}: ah_build must be an integer >= 1")
    return cfg


def build_id(cfg: dict) -> str:
    return f"{cfg['electron']['version']}-ah.{cfg['electron']['ah_build']}"


def platform_config(cfg: dict, name: str) -> dict:
    try:
        return cfg["platform"][name]
    except KeyError:
        raise BuildError(f"build.toml has no [platform.{name}]") from None


def patch_series(patch_dir: Path) -> list[Path]:
    """Every file of the series, in order; anything that is not a patch is refused."""
    series = []
    for path in sorted(patch_dir.iterdir()):
        if path.name in SERIES_DOCS:
            continue
        if not path.is_file() or not PATCH_NAME.match(path.name):
            raise BuildError(
                f"{path.name}: not a series patch (NNNN-<name>.patch) in {patch_dir}; "
                "the build applies every patch or fails, so it does not skip one"
            )
        series.append(path)
    return series


def patch_set_hash(series: list[Path]) -> str:
    digest = hashlib.sha256()
    for path in series:
        digest.update(path.name.encode() + b"\0" + path.read_bytes() + b"\0")
    return digest.hexdigest()


def check_build_number(cfg: dict, patch_set: str) -> None:
    """`n` counts patch-set changes: a recorded build id keeps its series."""
    current = build_id(cfg)
    for record in cfg.get("archive", []):
        if record.get("id") != current:
            continue
        if record.get("patch_set") != patch_set:
            raise BuildError(
                f"build {current} ({record.get('platform')}) was recorded from patch set {record.get('patch_set')}, "
                f"and the series is now {patch_set}: bump ah_build in build.toml"
            )


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


# --------------------------------------------------------------------------
# Running commands, with measurements.


class Phase:
    """Wall time, the largest child's peak RSS and the lowest free disk of one phase."""

    def __init__(self, root: Path, name: str, label: str):
        self.root, self.name, self.label = root, name, label
        self.min_free = shutil.disk_usage(root).free if root.exists() else 0
        self.start_free = self.min_free
        self._stop = threading.Event()

    def _sample(self) -> None:
        while not self._stop.wait(30):
            self.min_free = min(self.min_free, shutil.disk_usage(self.root).free)

    def __enter__(self) -> "Phase":
        self.started = time.time()
        self._thread = threading.Thread(target=self._sample, daemon=True)
        self._thread.start()
        log(f"{self.name}: start, {self.start_free / 1e9:.1f} GB free")
        return self

    def __exit__(self, kind, value, tb) -> None:
        self._stop.set()
        self._thread.join()
        end_free = shutil.disk_usage(self.root).free
        self.min_free = min(self.min_free, end_free)
        rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
        rss_bytes = rss if sys.platform == "darwin" else rss * 1024
        result = {
            "phase": self.name, "build": self.label, "host": host_platform.node(),
            "started": datetime.datetime.fromtimestamp(self.started, datetime.UTC).isoformat(),
            "seconds": round(time.time() - self.started, 1), "ok": kind is None,
            "free_bytes_start": self.start_free, "free_bytes_end": end_free, "free_bytes_min": self.min_free,
            "peak_disk_bytes": self.start_free - self.min_free, "largest_child_max_rss_bytes": rss_bytes,
        }
        out = self.root / "measurements"
        out.mkdir(parents=True, exist_ok=True)
        stamp = datetime.datetime.now(datetime.UTC).strftime("%Y%m%dT%H%M%SZ")
        (out / f"{stamp}-{self.name}.json").write_text(json.dumps(result, indent=2) + "\n")
        log(f"{self.name}: {'done' if kind is None else 'FAILED'} in {result['seconds']} s, "
            f"peak disk {result['peak_disk_bytes'] / 1e9:.1f} GB, largest process {rss_bytes / 1e9:.1f} GB")


def run(cmd: list[str], *, cwd: Path | None = None, env: dict | None = None, dry_run: bool = False) -> None:
    log("$ " + " ".join(cmd) + (f"  (in {cwd})" if cwd else ""))
    if dry_run:
        return
    result = subprocess.run(cmd, cwd=cwd, env={**os.environ, **(env or {})})
    if result.returncode != 0:
        raise BuildError(f"{cmd[0]} exited with status {result.returncode}")


def capture(cmd: list[str], cwd: Path | None = None) -> str:
    return subprocess.run(cmd, cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


def depot_env(root: Path) -> dict:
    return {
        "PATH": f"{root / 'depot_tools'}{os.pathsep}{os.environ.get('PATH', '')}",
        "GIT_CACHE_PATH": str(root / "git-cache"),
        "DEPOT_TOOLS_METRICS": "0",
        "DEPOT_TOOLS_UPDATE": "0",
        "GCLIENT_SUPPRESS_GIT_VERSION_WARNING": "1",
    }


def jobs() -> str:
    return os.environ.get("AHE_ELECTRON_JOBS") or str(os.cpu_count() or 8)


# --------------------------------------------------------------------------
# Phases.


def check_disk(root: Path, floor_gb: int, dry_run: bool = False) -> None:
    root.mkdir(parents=True, exist_ok=True)
    free = shutil.disk_usage(root).free
    floor = floor_gb * 10**9
    log(f"check-disk: {free / 1e9:.1f} GB free under {root}, floor {floor_gb} GB")
    if dry_run:
        print(f"floor {floor_gb} GB, free {free / 1e9:.1f} GB")
        return
    if free < floor:
        raise BuildError(f"{root} has {free / 1e9:.1f} GB free, below the {floor_gb} GB floor; free space first")


def gclient_file(cfg: dict) -> str:
    commit = cfg["electron"]["commit"]
    url = f"{SOURCE_URL}@{commit}"
    return (
        "solutions = [{\n"
        '  "name": "src/electron",\n'
        f'  "url": "{url}",\n'
        '  "deps_file": "DEPS",\n'
        '  "managed": False,\n'
        '  "custom_deps": {},\n'
        '  "custom_vars": {},\n'
        "}]\n"
    )


def sync(cfg: dict, root: Path, dry_run: bool) -> None:
    env = depot_env(root)
    gclient_root = root / "src"
    if not (root / "depot_tools").exists():
        run(["git", "clone", "--depth", "1", DEPOT_TOOLS_URL, str(root / "depot_tools")], dry_run=dry_run)
    if not dry_run:
        gclient_root.mkdir(parents=True, exist_ok=True)
        (gclient_root / ".gclient").write_text(gclient_file(cfg))
    else:
        print(gclient_file(cfg), end="")
    run(["gclient", "sync", "--no-history", "-D", "--force", "--jobs", jobs()], cwd=gclient_root, env=env,
        dry_run=dry_run)
    if dry_run:
        return
    verify_source(cfg, root)
    repo = gclient_root / "src" / "electron"
    # Electron's BUILD.gn derives its version from the tag and reads
    # .git/packed-refs; a --no-history checkout has neither (Linux proof build,
    # 2026-12-07).
    run(["git", "-C", str(repo), "tag", "-f", cfg["electron"]["tag"], cfg["electron"]["commit"]])
    run(["git", "-C", str(repo), "pack-refs", "--all"])
    (repo / ".git" / "packed-refs").touch()
    deps = (repo / "DEPS").read_text()
    chromium = re.search(r"'chromium_version':\s*'([^']+)'", deps)
    if chromium is None or chromium.group(1) != cfg["electron"]["chromium"]:
        raise BuildError(f"DEPS pins Chromium {chromium.group(1) if chromium else '?'}, "
                         f"build.toml says {cfg['electron']['chromium']}")


def verify_source(cfg: dict, root: Path) -> None:
    repo = root / "src" / "src" / "electron"
    commit = cfg["electron"]["commit"]
    actual = capture(["git", "-C", str(repo), "rev-parse", "HEAD"])
    # After `patch`, HEAD is the series applied on the commit.
    head = commit if actual != commit and _is_series_on(repo, commit) else actual
    if head != commit:
        raise BuildError(f"src/electron is at {actual}, not at {commit}, the commit of {cfg['electron']['tag']} "
                         "build.toml names")
    log(f"verify-source: src/electron is {cfg['electron']['tag']} ({commit})")


def _is_series_on(repo: Path, commit: str) -> bool:
    """HEAD is the commit plus exactly the commits the last `patch` run made."""
    marker = repo / ".git" / "ahe-series-base"
    if not marker.is_file() or marker.read_text().strip() != commit:
        return False
    count = capture(["git", "-C", str(repo), "rev-list", "--count", f"{commit}..HEAD"])
    expected = (repo / ".git" / "ahe-series-count").read_text().strip()
    ancestor = subprocess.run(["git", "-C", str(repo), "merge-base", "--is-ancestor", commit, "HEAD"]).returncode
    return ancestor == 0 and count == expected


def apply_patches(cfg: dict, root: Path, patch_dir: Path) -> str:
    repo = root / "src" / "src" / "electron"
    commit = cfg["electron"]["commit"]
    series = patch_series(patch_dir)
    patch_set = patch_set_hash(series)
    check_build_number(cfg, patch_set)
    if (repo / ".git" / "rebase-apply").exists():
        run(["git", "-C", str(repo), "am", "--abort"])
    # Start from the upstream commit every time, so a re-run applies the
    # series once and a removed patch is really gone.
    run(["git", "-C", str(repo), "checkout", "-q", "--force", "--detach", commit])
    run(["git", "-C", str(repo), "clean", "-q", "-fd"])
    for marker in ("ahe-series-base", "ahe-series-count"):
        (repo / ".git" / marker).unlink(missing_ok=True)
    verify_source(cfg, root)
    for patch in series:
        log(f"patch: applying {patch.name}")
        result = subprocess.run(["git", *GIT_IDENTITY, "-C", str(repo), "am", "--keep-cr", str(patch)],
                                capture_output=True, text=True)
        if result.returncode != 0:
            subprocess.run(["git", "-C", str(repo), "am", "--abort"], capture_output=True)
            sys.stderr.write(result.stdout + result.stderr)
            raise BuildError(f"{patch.name} does not apply on {cfg['electron']['tag']}; rebase it by hand "
                             "(build.toml's rebase policy), the build does not skip a patch")
    count = capture(["git", "-C", str(repo), "rev-list", "--count", f"{commit}..HEAD"])
    if count != str(len(series)):
        raise BuildError(f"{len(series)} patches in the series, {count} commits applied")
    (repo / ".git" / "ahe-series-base").write_text(commit + "\n")
    (repo / ".git" / "ahe-series-count").write_text(f"{len(series)}\n")
    log(f"patch: {len(series)} patches applied, patch set {patch_set}")
    return patch_set


def out_dir(root: Path, platform_name: str) -> Path:
    return root / "src" / "src" / f"out/Release-{platform_name}"


def ensure_sdk(root: Path, sdk: dict) -> Path:
    """The macOS SDK Chromium names, downloaded and hash-checked as Electron's build-tools do."""
    target = root / "sdk" / f"MacOSX{sdk['version']}.sdk"
    if target.is_dir():
        return target
    target.parent.mkdir(parents=True, exist_ok=True)
    archive = target.parent / f"MacOSX-{sdk['version']}.sdk.zip"
    if not archive.exists() or sha256_file(archive) != sdk["sha256"]:
        log(f"sdk: downloading {sdk['url']}")
        with urllib.request.urlopen(sdk["url"]) as response, archive.open("wb") as handle:
            shutil.copyfileobj(response, handle)
    digest = sha256_file(archive)
    if digest != sdk["sha256"]:
        archive.unlink()
        raise BuildError(f"the SDK archive's SHA-256 is {digest}, build.toml pins {sdk['sha256']}")
    with tempfile.TemporaryDirectory(dir=target.parent) as tmp:
        run(["/usr/bin/unzip", "-q", str(archive), "-d", tmp])
        found = [p for p in Path(tmp).iterdir() if p.name.endswith(".sdk")]
        if len(found) != 1:
            raise BuildError(f"the SDK archive holds {[p.name for p in found]}, expected one .sdk")
        found[0].rename(target)
    return target


def gn_args(cfg: dict, root: Path, platform_name: str) -> str:
    plat = platform_config(cfg, platform_name)
    args = list(plat["gn_args"])
    if "sdk" in plat:
        sdk = ensure_sdk(root, plat["sdk"])
        out = out_dir(root, platform_name)
        link = out / "xcode_links" / "electron" / sdk.name
        link.parent.mkdir(parents=True, exist_ok=True)
        if link.is_symlink() and Path(os.readlink(link)) != sdk:
            link.unlink()
        if not link.exists():
            link.symlink_to(sdk)
        args.append(f'mac_sdk_path = "//out/{out.name}/xcode_links/electron/{sdk.name}"')
    return "\n".join(args)


def build(cfg: dict, root: Path, platform_name: str) -> None:
    plat = platform_config(cfg, platform_name)
    src = root / "src" / "src"
    out = out_dir(root, platform_name)
    env = depot_env(root)
    out.mkdir(parents=True, exist_ok=True)
    run(["gn", "gen", str(out.relative_to(src)), f"--args={gn_args(cfg, root, platform_name)}"], cwd=src, env=env)
    run(["ninja", "-C", str(out.relative_to(src)), "-j", jobs(), *plat["targets"]], cwd=src, env=env)
    run([sys.executable, "electron/script/zip_manifests/check-zip-manifest.py", str(out / "dist.zip"),
         plat["dist_manifest"]], cwd=src, env=env)


def package(cfg: dict, root: Path, platform_name: str, patch_dir: Path) -> Path:
    plat = platform_config(cfg, platform_name)
    version = cfg["electron"]["version"]
    src = root / "src" / "src"
    out = out_dir(root, platform_name)
    with zipfile.ZipFile(out / "dist.zip") as dist:
        built_version = dist.read("version").decode().strip()
    if built_version != version:
        raise BuildError(f"dist.zip is Electron {built_version}, build.toml names {version}")
    run([sys.executable, str(src / "electron" / "script" / "zip-symbols.py"), "-b", str(out)], cwd=src,
        env={"DELETE_DSYMS_AFTER_ZIP": "1"})
    dest = root / "dist" / build_id(cfg) / platform_name
    dest.mkdir(parents=True, exist_ok=True)
    patch_set = patch_set_hash(patch_series(patch_dir))
    check_build_number(cfg, patch_set)
    files = []
    for produced, suffix in plat["files"].items():
        source = out / produced
        ext = produced.partition(".")[2]
        target = dest / f"electron-v{version}-{platform_name}{suffix}.{ext}"
        shutil.copy2(source, target)
        digest = sha256_file(target)
        files.append({"name": target.name, "sha256": digest, "size": target.stat().st_size,
                      "key": f"{cfg['store']['prefix']}/{build_id(cfg)}/{target.name}"})
    (dest / "SHA256SUMS").write_text("".join(f"{f['sha256']}  {f['name']}\n" for f in files))
    source_commit = cfg["electron"]["commit"]
    lines = [
        "[[archive]]",
        f'id = "{build_id(cfg)}"',
        f'platform = "{platform_name}"',
        f'patch_set = "{patch_set}"',
        f'source_commit = "{source_commit}"',
        f'built = "{datetime.datetime.now(datetime.UTC).strftime("%Y-%m-%d")}"',
        "files = [",
        *(f'  {{ name = "{f["name"]}", sha256 = "{f["sha256"]}", size = {f["size"]}, key = "{f["key"]}" }},'
          for f in files),
        "]",
    ]
    (dest / "record.toml").write_text("\n".join(lines) + "\n")
    log(f"package: {dest}")
    for f in files:
        log(f"  {f['sha256']}  {f['name']} ({f['size']} bytes)")
    return dest


def record(cfg: dict, config_path: Path, root: Path, platform_name: str) -> None:
    dest = root / "dist" / build_id(cfg) / platform_name
    fresh_text = (dest / "record.toml").read_text()
    fresh = tomllib.loads(fresh_text)["archive"][0]
    for f in fresh["files"]:
        if sha256_file(dest / f["name"]) != f["sha256"]:
            raise BuildError(f"{f['name']} no longer has the SHA-256 its record names; package again")
    for existing in cfg.get("archive", []):
        if existing.get("id") == fresh["id"] and existing.get("platform") == platform_name:
            if existing != fresh:
                raise BuildError(f"build.toml already records {fresh['id']} {platform_name} with other files or "
                                 "hashes; a published build id is immutable, bump ah_build")
            log(f"record: {fresh['id']} {platform_name} is already recorded")
            return
    with config_path.open("a") as handle:
        handle.write("\n" + fresh_text)
    log(f"record: appended {fresh['id']} {platform_name} to {config_path}")


def publish(cfg: dict, root: Path, platform_name: str) -> None:
    """Upload the archives, then SHA256SUMS.<platform>, under <prefix>/<build id>/."""
    store = cfg["store"]
    key_id = os.environ.get("ELECTRON_S3_ACCESS_KEY_ID")
    secret = os.environ.get("ELECTRON_S3_SECRET_ACCESS_KEY")
    if not key_id or not secret:
        raise BuildError(f"ELECTRON_S3_ACCESS_KEY_ID / ELECTRON_S3_SECRET_ACCESS_KEY are not set, so nothing is "
                         f"published to s3://{store['bucket']}/{store['prefix']}/{build_id(cfg)}/")
    rclone = os.environ.get("RCLONE", "rclone")
    env = {
        "RCLONE_CONFIG_AHE_TYPE": "s3", "RCLONE_CONFIG_AHE_PROVIDER": "Other",
        "RCLONE_CONFIG_AHE_ENDPOINT": store["endpoint"], "RCLONE_CONFIG_AHE_REGION": store["region"],
        "RCLONE_CONFIG_AHE_FORCE_PATH_STYLE": "true",
        "RCLONE_CONFIG_AHE_ACCESS_KEY_ID": key_id, "RCLONE_CONFIG_AHE_SECRET_ACCESS_KEY": secret,
    }
    dest = root / "dist" / build_id(cfg) / platform_name
    prefix = f"ahe:{store['bucket']}/{store['prefix']}/{build_id(cfg)}"
    sums = f"SHA256SUMS.{platform_name}"
    remote = subprocess.run([rclone, "cat", f"{prefix}/{sums}"], capture_output=True, text=True,
                            env={**os.environ, **env})
    local = (dest / "SHA256SUMS").read_text()
    if remote.returncode == 0:
        if remote.stdout == local:
            log(f"publish: {prefix}/{sums} is already there with the same hashes")
            return
        raise BuildError(f"{prefix}/{sums} exists with other hashes; a published build id is immutable")
    for line in local.splitlines():
        name = line.split("  ", 1)[1]
        run([rclone, "copyto", "--s3-no-check-bucket", str(dest / name), f"{prefix}/{name}"], env=env)
    run([rclone, "copyto", "--s3-no-check-bucket", str(dest / "SHA256SUMS"), f"{prefix}/{sums}"], env=env)
    log(f"publish: {prefix}/ holds {platform_name}'s files and {sums}")


def plan(cfg: dict, platform_name: str, patch_dir: Path) -> None:
    series = patch_series(patch_dir)
    patch_set = patch_set_hash(series)
    check_build_number(cfg, patch_set)
    electron = cfg["electron"]
    print(f"build {build_id(cfg)}: electron tag {electron['tag']} at {SOURCE_URL}@{electron['commit']}")
    print(f"chromium {electron['chromium']}, platform {platform_name}")
    print(f"patch set {patch_set} ({len(series)} patches)")
    for path in series:
        print(f"  {path.name}")
    print("gn args:\n  " + "\n  ".join(platform_config(cfg, platform_name)["gn_args"]))
    print(f"store: s3://{cfg['store']['bucket']}/{cfg['store']['prefix']}/{build_id(cfg)}/")


# --------------------------------------------------------------------------


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=["plan", "check-disk", "sync", "verify-source", "patch", "build",
                                            "package", "record", "publish", "all"])
    parser.add_argument("--config", type=Path, default=DEFAULT_CONFIG)
    parser.add_argument("--root", type=Path, default=os.environ.get("AHE_ELECTRON_ROOT"))
    parser.add_argument("--platform", default="darwin-arm64")
    parser.add_argument("--patches", type=Path, default=DEFAULT_PATCHES)
    parser.add_argument("--expect-version")
    parser.add_argument("--min-free-gb", type=int)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    try:
        cfg = load_config(args.config)
        version = cfg["electron"]["version"]
        expect_version = args.expect_version
        if expect_version is not None and expect_version != version:
            raise BuildError(f"asked to build Electron {expect_version}, but build.toml names {version}; "
                             "change build.toml in the revision being built")
        if args.command == "plan":
            plan(cfg, args.platform, args.patches)
            return 0
        if args.root is None:
            raise BuildError("--root (or AHE_ELECTRON_ROOT) is required")
        root = args.root.resolve()
        floor = args.min_free_gb if args.min_free_gb is not None else cfg["executor"]["min_free_gb"]
        label = f"{build_id(cfg)} {args.platform}"
        if args.command == "check-disk":
            check_disk(root, floor, args.dry_run)
        elif args.command == "sync":
            sync(cfg, root, args.dry_run)
        elif args.command == "verify-source":
            verify_source(cfg, root)
        elif args.command == "patch":
            apply_patches(cfg, root, args.patches)
        elif args.command == "build":
            with Phase(root, "build", label):
                build(cfg, root, args.platform)
        elif args.command == "package":
            package(cfg, root, args.platform, args.patches)
        elif args.command == "record":
            record(cfg, args.config, root, args.platform)
        elif args.command == "publish":
            publish(cfg, root, args.platform)
        elif args.command == "all":
            plan(cfg, args.platform, args.patches)
            check_disk(root, floor)
            with Phase(root, "sync", label):
                sync(cfg, root, dry_run=False)
            apply_patches(cfg, root, args.patches)
            with Phase(root, "build", label):
                build(cfg, root, args.platform)
            with Phase(root, "package", label):
                package(cfg, root, args.platform, args.patches)
    except BuildError as error:
        print(f"electron-build: error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
