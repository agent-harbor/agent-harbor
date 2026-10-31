#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Refuse a commit whose WebUI dependency inputs moved without a repin.

`nix/webui-csr.nix` pins the offline yarn cache (a fixed-output derivation)
behind an evaluation-time assertion: `dependencyManifestFingerprint`, a
SHA-256 over the root `package.json`, `yarn.lock`, `.yarnrc.yml`, the
platform input's `package.json`, the cache's architecture list and every
workspace member's `package.json`, must equal
`expectedDependencyManifestFingerprint`. When it does not, every Nix build
that reaches the WebUI fails at evaluation -- `nix build .#ah` here, and every
consumer of the flake's packages.

Only CI's `lint` job evaluated it (`just test-nix-flake-output-contract`),
after the push. bd442f4bee added a devDependency to `electron-app/package.json`
on `agents` with neither a lockfile update nor a repin, and nothing on the
way to the push said so. This recomputes the same fingerprint in Python --
no Nix evaluation, a dozen file reads -- and compares it with the pin, so the
mismatch shows at `git commit` / `git push`, where the repin procedure (the
comments above `outputHash` in `nix/webui-csr.nix`) is the next step.

The JSON encoding mirrors Nix's `builtins.toJSON` for a list of strings:
compact separators, `"` and `\\` escaped, control characters escaped
(`\\b \\f \\n \\r \\t`, otherwise `\\u00xx`), everything else, non-ASCII
included, written as is.
"""

from __future__ import annotations

import hashlib
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
NIX = ROOT / "nix/webui-csr.nix"


def nix_string_literal(source: str, name: str) -> str:
    """The value of `name = "...";` in the Nix source, which must occur once."""
    matches = re.findall(rf'^\s*{name} = "([^"]*)";', source, re.MULTILINE)
    if len(matches) != 1:
        raise SystemExit(f"{NIX}: expected one `{name} = \"...\";`, found {len(matches)}")
    return matches[0]


def architectures_rc(source: str) -> str:
    """`dependencyArchitecturesRc`, an indented string: Nix strips the common
    indentation and keeps the trailing newline."""
    match = re.search(r"dependencyArchitecturesRc = ''\n(.*?)\n\s*'';", source, re.DOTALL)
    if match is None:
        raise SystemExit(f"{NIX}: no `dependencyArchitecturesRc = '' ... '';`")
    lines = match.group(1).split("\n")
    indent = min(len(line) - len(line.lstrip(" ")) for line in lines if line.strip())
    return "\n".join(line[indent:] for line in lines) + "\n"


def fingerprint(source: str, platform_package_json: str) -> str:
    """`dependencyManifestFingerprint`, computed as `nix/webui-csr.nix` does."""

    def read(relative: str) -> str:
        return (ROOT / relative).read_text(encoding="utf-8")

    root_package = json.loads(read("package.json"))
    members = [m for m in root_package["workspaces"]["packages"] if m != "platform"]
    parts = [
        f"package.json\n{read('package.json')}",
        f"yarn.lock\n{read('yarn.lock')}",
        f".yarnrc.yml\n{read('.yarnrc.yml')}",
        f"platform/package.json\n{platform_package_json}",
        f"deps-architectures.yml\n{architectures_rc(source)}",
    ] + [f"{m}/package.json\n{read(f'{m}/package.json')}" for m in members]
    encoded = json.dumps(parts, ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(encoded.encode("utf-8")).hexdigest()


def main() -> int:
    source = NIX.read_text(encoding="utf-8")
    expected = nix_string_literal(source, "expectedDependencyManifestFingerprint")
    # The Nix side reads `inputs.platform`, the flake.lock revision; the
    # `platform-pin-agreement` hook keeps the checked-out gitlink on the same
    # revision, so its package.json is the one Nix hashes.
    platform = ROOT / "platform/package.json"
    if not platform.is_file():
        print(
            "check-webui-deps-fingerprint: platform/ is not checked out, so the "
            "WebUI dependency fingerprint cannot be computed here; CI's "
            "`just test-nix-flake-output-contract` still checks it",
            file=sys.stderr,
        )
        return 0
    actual = fingerprint(source, platform.read_text(encoding="utf-8"))
    if actual == expected:
        return 0
    print(
        "The WebUI dependency inputs changed but nix/webui-csr.nix was not repinned:\n"
        f"  expected fingerprint {expected}\n"
        f"  computed fingerprint {actual}\n"
        "Every Nix build of the WebUI (and of `ah`) fails at evaluation until it is.\n"
        "Repin the way nix/webui-csr.nix documents: bring yarn.lock up to date\n"
        "(`yarn install`), set expectedDependencyManifestFingerprint to the computed\n"
        "value, set the cache's outputHash to lib.fakeHash, build\n"
        "`.#webui-csr-deps` and pin the hash it reports, and move\n"
        "EXPECTED_FINGERPRINT / EXPECTED_CACHE_HASH in\n"
        "tests/webui_csr_deps_contract.py in the same commit.",
        file=sys.stderr,
    )
    return 1


if __name__ == "__main__":
    sys.exit(main())
