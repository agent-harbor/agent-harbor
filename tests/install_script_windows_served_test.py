#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# cspell:words appium

"""/windows serves the PowerShell install script (IS-M11).

specs/Packaging.md, "Windows Install Script" and Testing;
milestones/2026-11-19-Install-Script-and-Nix-Route.milestones.org, IS-M11;
issues/2026-11-20-install-agent-harbor-com-windows-serves-the-posix-install-script-so-the-documented-powershell-install-fails.org.

Two modes:

- No argument (CI lint, ``just test-install-script-windows-served``): runs
  the real bundler, scripts/bundle-install-script.sh, into temporary
  directories and checks what a Cloudflare Pages deployment of them serves:
  ``_redirects`` rewrites ``/windows`` and ``/windows/`` to ``/install.ps1``
  with status 200 (a rewrite, not a redirect, so ``irm`` gets the script in
  one response) and keeps ``/`` on the POSIX bundle; ``install.ps1`` is
  ASCII, starts with the PowerShell header comment and not ``#!``, carries the
  production download base and publisher, and parses with pwsh. With
  ``--without-windows`` (the release's gate until a signed Windows release
  exists) there is no ``install.ps1`` and no ``/windows`` rule.
- ``--base-url URL [--dist DIR]``: the same contract against a live
  deployment: ``GET /windows``, ``/windows/`` and ``/install.ps1`` answer 200
  with ``text/plain; charset=utf-8`` and no redirect, with the PowerShell
  script (byte-identical to ``DIR/install.ps1`` when given); ``/`` and
  ``/install.sh`` are still the POSIX bundle.

No mocks: the real bundler and the real pwsh parser in the first mode, real
HTTP in the second. Cloudflare's own handling of ``_redirects`` is not
emulated: the first mode checks the files against the documented format
(https://developers.cloudflare.com/pages/configuration/redirects/), and the
second mode checks the result.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BUNDLER = ROOT / "scripts" / "bundle-install-script.sh"
PS_HEADER = "# Agent Harbor install script for Windows"
PRODUCTION_LINES = (
    "    $AhDownloadsBase = 'https://downloads.agent-harbor.com'",
    "    $AhPublisherOrganization = 'Schelling Point Labs Inc'",
)

failures: list[str] = []


def check(cond: bool, what: str) -> None:
    print(("ok: " if cond else "FAIL: ") + what)
    if not cond:
        failures.append(what)


def check_ps1_body(body: bytes, where: str) -> None:
    check(all(b in (9, 10, 13) or 0x20 <= b <= 0x7E for b in body), f"{where} is ASCII")
    text = body.decode("ascii", "replace")
    check(not text.startswith("#!"), f"{where} is not a shebang script")
    check(text.startswith(PS_HEADER), f"{where} starts with the PowerShell header comment")
    for line in PRODUCTION_LINES:
        check(text.splitlines().count(line) == 1, f"{where} carries the production constant {line.strip()!r}")


def pwsh_parses(path: Path) -> bool:
    cmd = (
        "$e = $null; [void] [System.Management.Automation.Language.Parser]::ParseFile("
        "$env:AH_PS1, [ref] $null, [ref] $e); exit $e.Count"
    )
    r = subprocess.run(
        ["pwsh", "-NoProfile", "-NonInteractive", "-Command", cmd],
        env={**os.environ, "AH_PS1": str(path)},
        capture_output=True,
        text=True,
        check=False,
    )
    return r.returncode == 0


def bundle(out: Path, *extra: str) -> None:
    subprocess.run(["bash", str(BUNDLER), *extra, str(out)], check=True, capture_output=True, text=True)


def redirect_rules(path: Path) -> list[tuple[str, str, str]]:
    rules = []
    for line in path.read_text().splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            parts = line.split()
            rules.append(tuple(parts) if len(parts) == 3 else (line, "", ""))
    return rules


def offline() -> None:
    if shutil.which("pwsh") is None:
        check(False, "pwsh is on PATH (enter the dev shell)")
        return
    with tempfile.TemporaryDirectory() as tmp:
        live = Path(tmp) / "live"
        bundle(live)
        rules = redirect_rules(live / "_redirects")
        check(("/", "/install.sh", "200") in rules, "/ is rewritten to the POSIX bundle")
        check(("/windows", "/install.ps1", "200") in rules, "/windows is a 200 rewrite to /install.ps1")
        check(("/windows/", "/install.ps1", "200") in rules, "/windows/ is a 200 rewrite to /install.ps1")
        check(
            all(r[2] == "200" for r in rules if r[0].startswith("/windows")),
            "no /windows rule is a redirect",
        )
        ps1 = live / "install.ps1"
        check(ps1.is_file(), "the bundle writes install.ps1")
        if ps1.is_file():
            check_ps1_body(ps1.read_bytes(), "the bundled install.ps1")
            check(pwsh_parses(ps1), "the bundled install.ps1 parses with pwsh")
        check(
            (live / "install.sh").read_text().startswith("#!/bin/sh"),
            "install.sh is still the POSIX bundle",
        )

        gated = Path(tmp) / "gated"
        bundle(gated, "--without-windows")
        check(not (gated / "install.ps1").exists(), "--without-windows writes no install.ps1")
        check(
            not any(r[0].startswith("/windows") for r in redirect_rules(gated / "_redirects")),
            "--without-windows writes no /windows rule",
        )

        # The bundler refuses a script that is not ASCII.
        fake = Path(tmp) / "fake"
        shutil.copytree(ROOT / "install", fake / "install")
        shutil.copytree(ROOT / "scripts", fake / "scripts", ignore=shutil.ignore_patterns("windows-devenv", "appium-windows"))
        # The bundler pins the trusted keys before it reads install.ps1, so the
        # tree needs them for the ASCII check to be reached.
        shutil.copytree(ROOT / "packaging" / "keys", fake / "packaging" / "keys")
        p = fake / "install" / "install.ps1"
        p.write_text(p.read_text() + "# é\n")
        r = subprocess.run(
            ["bash", str(fake / "scripts" / "bundle-install-script.sh"), str(fake / "out")],
            capture_output=True,
            text=True,
            check=False,
        )
        check(r.returncode != 0 and "not ASCII" in r.stderr, "the bundler refuses a non-ASCII install.ps1")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):  # noqa: ANN002, ANN003
        return None


def fetch(url: str) -> tuple[int, str, bytes]:
    opener = urllib.request.build_opener(NoRedirect)
    req = urllib.request.Request(url, headers={"User-Agent": "agent-harbor-install-contract-test"})
    try:
        with opener.open(req, timeout=30) as r:
            return r.status, r.headers.get("Content-Type", ""), r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.headers.get("Content-Type", ""), e.read()


def live(base: str, dist: Path | None) -> None:
    base = base.rstrip("/")
    expected = (dist / "install.ps1").read_bytes() if dist else None
    for path in ("/windows", "/windows/", "/install.ps1"):
        status, ctype, body = fetch(base + path)
        check(status == 200, f"GET {path} answers 200, not a redirect (got {status})")
        check(ctype.lower().replace(" ", "") == "text/plain;charset=utf-8", f"GET {path} is text/plain; charset=utf-8 (got {ctype!r})")
        check_ps1_body(body, f"GET {path}")
        if expected is not None:
            check(body == expected, f"GET {path} is byte-identical to {dist}/install.ps1")
    for path in ("/", "/install.sh"):
        status, _, body = fetch(base + path)
        check(status == 200 and body.startswith(b"#!/bin/sh"), f"GET {path} is still the POSIX bundle")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--base-url", help="a deployment to check, e.g. https://install.agent-harbor.com")
    ap.add_argument("--dist", type=Path, help="the deployed directory, to compare install.ps1 byte for byte")
    args = ap.parse_args()
    if args.base_url:
        live(args.base_url, args.dist)
    else:
        offline()
    print(f"{'FAILED' if failures else 'ok'}: {len(failures)} of the checks failed" if failures else "ok: all checks passed")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
