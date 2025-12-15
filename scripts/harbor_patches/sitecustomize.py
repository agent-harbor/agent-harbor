# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Local Harbor patches for running benchmarks.

This module is auto-imported by Python when present on PYTHONPATH (via the
standard `sitecustomize` hook).

Patch: DockerEnvironment.upload_dir
- Harbor's Docker backend uses `docker compose cp <dir> main:/dest`.
- If `/dest` already exists in the container, Docker copies the directory *into*
  the destination (e.g. `/dest/<basename>`), which breaks verifiers expecting
  files directly under `/dest`.
- Fix by copying the directory contents using the `/.` suffix so files land
  directly in `/dest` regardless of whether it already exists.
"""

from __future__ import annotations

from pathlib import Path


def _patch_docker_upload_dir() -> None:
    try:
        from harbor.environments.docker.docker import DockerEnvironment  # type: ignore[import-not-found]
    except Exception:
        return

    existing = getattr(DockerEnvironment.upload_dir, "_ah_patched", False)
    if existing:
        return

    async def upload_dir(self, source_dir: Path | str, target_dir: str):  # type: ignore[no-redef]
        source_path = Path(source_dir)
        source_arg = str(source_path)
        if source_path.is_dir():
            source_arg = f"{source_arg}/."

        await self._run_docker_compose_command(  # pyright: ignore[reportPrivateUsage]
            [
                "cp",
                source_arg,
                f"main:{target_dir}",
            ],
            check=True,
        )

    setattr(upload_dir, "_ah_patched", True)
    setattr(upload_dir, "_ah_original", DockerEnvironment.upload_dir)
    DockerEnvironment.upload_dir = upload_dir  # type: ignore[assignment]


_patch_docker_upload_dir()

