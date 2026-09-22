#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Dependency-manifest hygiene checks for deployable JavaScript workspaces."""

from __future__ import annotations

import json
import os
import re
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
LOG_DIR = ROOT / "target" / "test-logs"
LOG_PATH = LOG_DIR / f"dependency-manifest-contract-{os.getpid()}.log"


def main() -> None:
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    manifest_path = ROOT / "webui" / "admin" / "package.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

    violations: list[str] = []
    for section in ("dependencies", "devDependencies"):
        for package, requirement in manifest.get(section, {}).items():
            if requirement == "*" and not package.startswith("@agent-harbor/"):
                violations.append(f"{section}.{package} uses a registry wildcard")

    rest_manifest = json.loads(
        (ROOT / "js-libs" / "rest-client" / "package.json").read_text(encoding="utf-8")
    )
    sse_manifest = json.loads(
        (ROOT / "js-libs" / "sse-client" / "package.json").read_text(encoding="utf-8")
    )
    expected_peer = f"^{rest_manifest['version']}"
    actual_peer = sse_manifest.get("peerDependencies", {}).get(
        "@agent-harbor/rest-client"
    )
    if actual_peer != expected_peer:
        violations.append(
            "@agent-harbor/sse-client peer range for @agent-harbor/rest-client "
            f"is {actual_peer!r}, expected {expected_peer!r}"
        )

    # Runtime deployment inputs must be reproducible. A floating `latest` tag
    # lets a registry replace executable code without any repository change or
    # review, including for services hidden behind optional Compose profiles.
    image_pattern = re.compile(r"^\s*image:\s*['\"]?([^\s'\"]+)", re.MULTILINE)
    for deployment in sorted((ROOT / "deploy").rglob("*.y*ml")):
        for image in image_pattern.findall(deployment.read_text(encoding="utf-8")):
            if image.endswith(":latest"):
                violations.append(
                    f"{deployment.relative_to(ROOT)} uses floating image {image}"
                )

    LOG_PATH.write_text("\n".join(violations) + "\n", encoding="utf-8")
    if violations:
        raise SystemExit(
            f"dependency manifest contract failed; see {LOG_PATH} "
            f"({LOG_PATH.stat().st_size} bytes)"
        )

    print("dependency manifest contract passed")


if __name__ == "__main__":
    main()
