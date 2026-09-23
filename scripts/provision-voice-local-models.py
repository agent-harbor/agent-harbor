#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Download and validate local voice models used by Agent Harbor.

The cache lives under resources/voice-models by default. That directory is
gitignored so large model files are shared locally without entering commits.
The checked-in script is the source of truth for pinned URLs and checksums.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import shutil
import sys
import tarfile
import tempfile
import urllib.parse
import urllib.request
import zipfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Iterable


@dataclass(frozen=True)
class VoiceAsset:
    asset_id: str
    url: str
    sha256: str
    relative_path: str | None = None
    archive: bool = False
    extract_dir: str | None = None
    aliases: tuple[tuple[str, str], ...] = field(default_factory=tuple)
    executable_paths: tuple[str, ...] = field(default_factory=tuple)
    platforms: tuple[str, ...] = field(default_factory=tuple)
    source: str = ""
    repro_prefix_var: str | None = None
    """The ``REPRO_PREFIX_<PACKAGE>`` variable naming this asset's realized
    prefix, for assets that are also declared as Reprobuild packages.

    An asset with one of these is NOT downloaded inside an activated dev
    environment: it is copied out of the prefix the resolver already
    realized. That matters because this script runs as a BUILD STEP of
    `just build-electron-windows-x64`, and a download inside a build
    succeeds on any machine with a network -- so it stays invisible until
    the build runs on one without, and then fails at packaging time rather
    than at dependency-resolution time.

    The fallback is deliberate and is not dead code: the script is also run
    by developers outside the dev environment and by profiles whose assets
    are not packaged, and there the download is still the right behaviour.
    """

    def supports_current_platform(self) -> bool:
        if not self.platforms:
            return True
        return current_platform_tag() in self.platforms

    def realized_prefix(self) -> Path | None:
        """The realized prefix for this asset, when the dev env provides it."""
        if not self.repro_prefix_var:
            return None
        value = os.environ.get(self.repro_prefix_var, "")
        if not value:
            return None
        prefix = Path(value)
        return prefix if prefix.is_dir() else None

    @property
    def upstream_filename(self) -> str:
        """The asset's own filename upstream.

        For a `raw` Reprobuild package this is also the name the payload
        carries inside the prefix, because the package declares the same
        filename as its `executablePath`. Deriving it here keeps the two
        from drifting apart.
        """
        return Path(urllib.parse.urlparse(self.url).path).name


ASSETS: tuple[VoiceAsset, ...] = (
    VoiceAsset(
        asset_id="whisper-tiny",
        url="https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-tiny.bin",
        sha256="be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21",
        relative_path="whisper/ggml-tiny.bin",
        source="https://huggingface.co/ggerganov/whisper.cpp",
    ),
    VoiceAsset(
        asset_id="whisper-base",
        url="https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin",
        sha256="60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
        relative_path="whisper/ggml-base.bin",
        source="https://huggingface.co/ggerganov/whisper.cpp",
        repro_prefix_var="REPRO_PREFIX_WHISPER_GGML_BASE",
    ),
    VoiceAsset(
        asset_id="piper-lessac-medium-onnx",
        url=(
            "https://huggingface.co/rhasspy/piper-voices/resolve/main/"
            "en/en_US/lessac/medium/en_US-lessac-medium.onnx"
        ),
        sha256="5efe09e69902187827af646e1a6e9d269dee769f9877d17b16b1b46eeaaf019f",
        relative_path="piper/voices/en_US-lessac-medium.onnx",
        source="https://huggingface.co/rhasspy/piper-voices",
        repro_prefix_var="REPRO_PREFIX_PIPER_VOICE_LESSAC_MEDIUM",
    ),
    VoiceAsset(
        asset_id="piper-lessac-medium-config",
        url=(
            "https://huggingface.co/rhasspy/piper-voices/resolve/main/"
            "en/en_US/lessac/medium/en_US-lessac-medium.onnx.json"
        ),
        sha256="efe19c417bed055f2d69908248c6ba650fa135bc868b0e6abb3da181dab690a0",
        relative_path="piper/voices/en_US-lessac-medium.onnx.json",
        source="https://huggingface.co/rhasspy/piper-voices",
        repro_prefix_var="REPRO_PREFIX_PIPER_VOICE_LESSAC_MEDIUM_CONFIG",
    ),
    VoiceAsset(
        asset_id="sherpa-streaming-zipformer-en-20m",
        url=(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/"
            "sherpa-onnx-streaming-zipformer-en-20M-2023-02-17.tar.bz2"
        ),
        sha256="9c559283e8498d3fe95913c79ca1cb454bb26281ac2b102b41306c7d752765d9",
        archive=True,
        extract_dir="sherpa/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17",
        aliases=(
            ("encoder-epoch-99-avg-1.onnx", "encoder.onnx"),
            ("decoder-epoch-99-avg-1.onnx", "decoder.onnx"),
            ("joiner-epoch-99-avg-1.onnx", "joiner.onnx"),
        ),
        source="https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models",
    ),
    VoiceAsset(
        asset_id="sherpa-nvidia-nemotron-streaming-en-0.6b-80ms-int8",
        url=(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/"
            "sherpa-onnx-nemotron-speech-streaming-en-0.6b-80ms-int8-2026-04-25.tar.bz2"
        ),
        sha256="caaf92069dbd1ca054f8e17cab179813bc28b4585f5c392540357ece4722333d",
        archive=True,
        extract_dir=(
            "sherpa/nvidia/"
            "sherpa-onnx-nemotron-speech-streaming-en-0.6b-80ms-int8-2026-04-25"
        ),
        source="https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models",
    ),
    VoiceAsset(
        asset_id="sherpa-nvidia-parakeet-tdt-0.6b-v2-int8",
        url=(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/"
            "sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8.tar.bz2"
        ),
        sha256="157c157bc51155e03e37d2466522a3a737dd9c72bb25f36eb18912964161e1ad",
        archive=True,
        extract_dir="sherpa/nvidia/sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8",
        source="https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models",
    ),
    VoiceAsset(
        asset_id="sherpa-nvidia-parakeet-unified-streaming-240ms-int8",
        url=(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/"
            "sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-streaming-240ms.tar.bz2"
        ),
        sha256="dead05a9149f6f02d373f3eb4553c74af4f189ff74889b5e210b35ca102655da",
        archive=True,
        extract_dir=(
            "sherpa/nvidia/"
            "sherpa-onnx-nemo-parakeet-unified-en-0.6b-int8-streaming-240ms"
        ),
        source="https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models",
    ),
    VoiceAsset(
        asset_id="sherpa-kokoro-int8-multi-lang-v1.1",
        url=(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/"
            "kokoro-int8-multi-lang-v1_1.tar.bz2"
        ),
        sha256="a1e94694776049035c4f2c6529f003aaece993c76aae9a78995831c3c4dcafc6",
        archive=True,
        extract_dir="sherpa/tts/kokoro-int8-multi-lang-v1_1",
        source="https://github.com/k2-fsa/sherpa-onnx/releases/tag/tts-models",
    ),
    VoiceAsset(
        asset_id="sherpa-kitten-nano-en-v0.8-int8",
        url=(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/"
            "kitten-nano-en-v0_8-int8.tar.bz2"
        ),
        sha256="6fa5be852612ce761094ba74ee6123b4fc4acfefa79bf64dc63acae4a83af2fd",
        archive=True,
        extract_dir="sherpa/tts/kitten-nano-en-v0_8-int8",
        source="https://github.com/k2-fsa/sherpa-onnx/releases/tag/tts-models",
    ),
    VoiceAsset(
        asset_id="piper-runtime-linux-x86_64",
        url="https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_linux_x86_64.tar.gz",
        sha256="a50cb45f355b7af1f6d758c1b360717877ba0a398cc8cbe6d2a7a3a26e225992",
        archive=True,
        extract_dir="piper/runtime/linux-x86_64",
        executable_paths=("piper/piper",),
        platforms=("linux-x86_64",),
        source="https://github.com/rhasspy/piper/releases/tag/2023.11.14-2",
    ),
    VoiceAsset(
        asset_id="piper-runtime-windows-x86_64",
        url="https://github.com/rhasspy/piper/releases/download/2023.11.14-2/piper_windows_amd64.zip",
        sha256="f3c58906402b24f3a96d92145f58acba6d86c9b5db896d207f78dc80811efcea",
        archive=True,
        # The zip ships a single top-level `piper/` directory; after the
        # single-directory strip in extract_archive the runtime lands directly
        # under windows-x86_64/, so piper.exe and its onnxruntime/espeak-ng
        # DLLs sit at the root of the extract directory.
        extract_dir="piper/runtime/windows-x86_64",
        executable_paths=("piper.exe",),
        platforms=("windows-x86_64",),
        repro_prefix_var="REPRO_PREFIX_PIPER",
        source="https://github.com/rhasspy/piper/releases/tag/2023.11.14-2",
    ),
)

PROFILES: dict[str, tuple[str, ...]] = {
    "real-loop": (
        "whisper-tiny",
        "piper-lessac-medium-onnx",
        "piper-lessac-medium-config",
    ),
    "local-backends": (
        "whisper-tiny",
        "whisper-base",
        "piper-lessac-medium-onnx",
        "piper-lessac-medium-config",
        "sherpa-streaming-zipformer-en-20m",
    ),
    "nvidia-asr": (
        "sherpa-nvidia-nemotron-streaming-en-0.6b-80ms-int8",
        "sherpa-nvidia-parakeet-tdt-0.6b-v2-int8",
        "sherpa-nvidia-parakeet-unified-streaming-240ms-int8",
    ),
    "competing-tts": (
        "sherpa-kokoro-int8-multi-lang-v1.1",
        "sherpa-kitten-nano-en-v0.8-int8",
    ),
    "generic-linux-runtime": ("piper-runtime-linux-x86_64",),
    "generic-windows-runtime": ("piper-runtime-windows-x86_64",),
    # Assets bundled into the Windows desktop installer by electron-builder
    # (electron-app/electron-builder.yml win.extraResources). Offline STT uses
    # the Whisper base model; local TTS uses the Piper Windows runtime plus the
    # Lessac voice model. `just build-electron-windows-x64` provisions this
    # profile before electron-builder packages resources/voice-models/**.
    "windows-package": (
        "whisper-base",
        "piper-runtime-windows-x86_64",
        "piper-lessac-medium-onnx",
        "piper-lessac-medium-config",
    ),
}


def main() -> int:
    args = parse_args()
    repo_root = find_repo_root(Path.cwd())
    cache_root = args.root or repo_root / "resources" / "voice-models"
    selected_assets = select_assets(args)

    missing = []
    reports = []
    for asset in selected_assets:
        if not asset.supports_current_platform():
            raise SystemExit(
                f"asset {asset.asset_id} supports {asset.platforms}, not {current_platform_tag()}"
            )
        if args.check:
            report = check_asset(cache_root, asset)
        else:
            report = provision_asset(cache_root, asset)
        reports.append(report)
        if not report["ok"]:
            missing.append(asset.asset_id)

    manifest_path = cache_root / "provisioned-manifest.json"
    if not args.check:
        cache_root.mkdir(parents=True, exist_ok=True)
        manifest_path.write_text(json.dumps(reports, indent=2, sort_keys=True) + "\n")

    print(json.dumps({"cache_root": str(cache_root), "assets": reports}, indent=2, sort_keys=True))
    return 1 if missing else 0


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        help="cache root; defaults to resources/voice-models under the repository root",
    )
    parser.add_argument(
        "--profile",
        action="append",
        choices=sorted(PROFILES),
        help="asset profile to provision; may be passed more than once",
    )
    parser.add_argument(
        "--asset",
        action="append",
        choices=sorted(asset.asset_id for asset in ASSETS),
        help="specific asset to provision; may be passed more than once",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="validate the cache without downloading or modifying files",
    )
    return parser.parse_args()


def select_assets(args: argparse.Namespace) -> list[VoiceAsset]:
    requested = set()
    profiles = args.profile or ["local-backends"]
    for profile in profiles:
        requested.update(PROFILES[profile])
    if args.asset:
        requested.update(args.asset)

    by_id = {asset.asset_id: asset for asset in ASSETS}
    return [by_id[asset_id] for asset_id in sorted(requested)]


def materialize_from_prefix(cache_root: Path, asset: VoiceAsset, prefix: Path) -> bool:
    """Copy an asset out of its realized Reprobuild prefix. True when done.

    Copies rather than links: electron-builder packages
    `resources/voice-models/**` by walking it, and the tree it produces has
    to hold real files. The store keeps the canonical bytes; this is the
    build's own copy of them.

    Returns False when the prefix does not actually carry what this asset
    needs, so the caller falls back to the download instead of failing. A
    prefix that is present but wrong is a packaging bug, and the honest
    response is to proceed and let `check_asset` compare digests.
    """
    if asset.archive:
        destination = cache_root / required(asset.extract_dir, asset)
        if destination.exists():
            return True
        if not any(
            (prefix / executable).is_file() for executable in asset.executable_paths
        ):
            return False
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copytree(prefix, destination)
        apply_aliases(destination, asset.aliases)
        mark_executable(destination, asset.executable_paths)
        return True

    source = prefix / asset.upstream_filename
    if not source.is_file():
        return False
    destination = cache_root / required(asset.relative_path, asset)
    if destination.is_file() and sha256_file(destination) == asset.sha256:
        return True
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    return True


def provision_asset(cache_root: Path, asset: VoiceAsset) -> dict[str, object]:
    prefix = asset.realized_prefix()
    if prefix is not None:
        print(
            f"using {asset.asset_id} from {asset.repro_prefix_var}={prefix}",
            file=sys.stderr,
        )
        if materialize_from_prefix(cache_root, asset, prefix):
            return check_asset(cache_root, asset)
        print(
            f"  {asset.repro_prefix_var} does not carry {asset.asset_id};"
            " falling back to the download",
            file=sys.stderr,
        )

    if asset.archive:
        archive_path = cache_root / ".downloads" / Path(urllib.parse.urlparse(asset.url).path).name
        ensure_download(archive_path, asset)
        extract_dir = cache_root / required(asset.extract_dir, asset)
        if not extract_dir.exists():
            extract_archive(archive_path, extract_dir)
        apply_aliases(extract_dir, asset.aliases)
        mark_executable(extract_dir, asset.executable_paths)
        return check_asset(cache_root, asset)

    destination = cache_root / required(asset.relative_path, asset)
    ensure_download(destination, asset)
    return check_asset(cache_root, asset)


def check_asset(cache_root: Path, asset: VoiceAsset) -> dict[str, object]:
    if asset.archive:
        path = cache_root / required(asset.extract_dir, asset)
        ok = path.is_dir() and all((path / alias).exists() for _, alias in asset.aliases)
        ok = ok and all((path / executable).is_file() for executable in asset.executable_paths)
        return {
            "id": asset.asset_id,
            "ok": ok,
            "path": str(path),
            "source": asset.source,
            "type": "archive",
        }

    path = cache_root / required(asset.relative_path, asset)
    if not path.is_file():
        return {
            "id": asset.asset_id,
            "ok": False,
            "path": str(path),
            "source": asset.source,
            "type": "file",
            "reason": "missing",
        }
    actual = sha256_file(path)
    ok = actual == asset.sha256
    report = {
        "id": asset.asset_id,
        "ok": ok,
        "path": str(path),
        "source": asset.source,
        "type": "file",
        "sha256": actual,
    }
    if not ok:
        report["expected_sha256"] = asset.sha256
    return report


def ensure_download(destination: Path, asset: VoiceAsset) -> None:
    if destination.is_file() and sha256_file(destination) == asset.sha256:
        return
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        prefix=f"{destination.name}.",
        suffix=".tmp",
        dir=destination.parent,
        delete=False,
    ) as temp:
        temp_path = Path(temp.name)
    try:
        print(f"downloading {asset.asset_id}: {asset.url}", file=sys.stderr)
        urllib.request.urlretrieve(asset.url, temp_path)
        actual = sha256_file(temp_path)
        if actual != asset.sha256:
            raise RuntimeError(
                f"{asset.asset_id} checksum mismatch: expected {asset.sha256}, got {actual}"
            )
        temp_path.replace(destination)
    finally:
        if temp_path.exists():
            temp_path.unlink()


def extract_archive(archive_path: Path, extract_dir: Path) -> None:
    extract_dir.parent.mkdir(parents=True, exist_ok=True)
    temp_dir = Path(tempfile.mkdtemp(prefix=f"{extract_dir.name}.", dir=extract_dir.parent))
    try:
        # Most assets are tar.* archives; the Windows Piper runtime ships as a
        # .zip. Pick the extractor by suffix so both platforms work.
        if archive_path.suffix.lower() == ".zip":
            with zipfile.ZipFile(archive_path) as archive:
                archive.extractall(temp_dir)
        else:
            with tarfile.open(archive_path) as archive:
                archive.extractall(temp_dir, filter="data")
        entries = list(temp_dir.iterdir())
        source = entries[0] if len(entries) == 1 and entries[0].is_dir() else temp_dir
        if extract_dir.exists():
            shutil.rmtree(extract_dir)
        shutil.move(str(source), extract_dir)
    finally:
        if temp_dir.exists():
            shutil.rmtree(temp_dir)


def apply_aliases(extract_dir: Path, aliases: Iterable[tuple[str, str]]) -> None:
    for source_name, alias_name in aliases:
        source = extract_dir / source_name
        alias = extract_dir / alias_name
        if alias.exists():
            continue
        try:
            alias.symlink_to(source.name)
        except OSError:
            shutil.copy2(source, alias)


def mark_executable(extract_dir: Path, executable_paths: Iterable[str]) -> None:
    for relative_path in executable_paths:
        path = extract_dir / relative_path
        if path.exists():
            path.chmod(path.stat().st_mode | 0o755)


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def required(value: str | None, asset: VoiceAsset) -> str:
    if value is None:
        raise RuntimeError(f"asset {asset.asset_id} has no destination path")
    return value


def find_repo_root(start: Path) -> Path:
    current = start.resolve()
    for candidate in (current, *current.parents):
        if (candidate / ".git").exists() and (candidate / "Cargo.toml").exists():
            return candidate
    return current


def current_platform_tag() -> str:
    system = platform.system().lower()
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "x64": "x86_64", "aarch64": "aarch64"}.get(machine, machine)
    if system == "linux":
        return f"linux-{arch}"
    if system == "darwin":
        return f"darwin-{arch}"
    if system == "windows":
        return f"windows-{arch}"
    return f"{system}-{arch}"


if __name__ == "__main__":
    raise SystemExit(main())
