#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The README, the public sites and docs/ name only install routes that exist (IS-M8).

milestones/2026-11-19-Install-Script-and-Nix-Route.milestones.org, IS-M8,
Verification: "a search of README.md, llms.txt, llms-full.txt, every public
site under apps/ and docs/ for the stale names". Operator answer of
2026-11-20, item 7 (Q5).

Every name below was once printed as a way to get Agent Harbor and no longer
leads anywhere a reader can follow:

- ``github:agent-harbor/agent-harbor`` -- the product repository is internal,
  so its flake cannot be fetched by a public reader. NixOS hosts use the
  ``services.agent-harbor`` module of ``github:agent-harbor/nixpkgs``.
- ``get.agent-harbor.com/sh`` -- answers 404. The install script is served at
  ``https://install.agent-harbor.com``.
- Cachix -- no Agent Harbor cache lives there. CI pulls from Attic, and the
  installer has no Nix route since IS-M2.
- ``install-nix.sh`` -- deleted with the installer's Nix route (IS-M2).
- The Homebrew taps ``metacraft-labs/metacraft`` and ``blocksense-network/tap``
  carry no Agent Harbor formula. The tap is ``agent-harbor/tap``
  (``github.com/agent-harbor/homebrew-tap``).
- A Scoop bucket and a Winget package: neither is published. The Scoop bucket
  ``metacraft-labs/metacraft-desktop-packages`` holds no Agent Harbor
  manifest, winget-pkgs has no ``AgentHarbor`` entry, and release.yml publishes
  to neither.
- ``ghcr.io/blocksense-network/agent-harbor`` -- an image Agent Harbor never
  published under that name.
- ``ghcr.io/agent-harbor/agent-harbor`` -- the end-user Docker image is
  discontinued (specs/Packaging.md, "Discontinued: the Docker image"; approved
  by Zahary Karadjov, 2026-11-21). No release job builds or pushes it, and the
  tags already pushed get no updates. Linux users install the portable tarball
  or a native package. The pattern ends at the repository name, so the
  devcontainer base images (``ghcr.io/agent-harbor/agent-harbor-nixos-
  devcontainer-base`` and the like) are not taken for it.

A line that names one of them fails the test unless ALLOWED lists it, by file
and by an exact substring of the line, with the reason. An ALLOWED entry that
no longer matches a line fails too, so the list cannot outlive what it excuses.

No mocks: the scan reads the real tree. Case 1 runs the same scanner on a
fixture tree written to a temporary directory, to show that every stale name is
caught and that an allowance excuses only the line it names.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import re
import sys
import tempfile
import traceback


ROOT = Path(__file__).resolve().parents[1]

# What the check reads, relative to the repository root, besides the public
# sites (site_dirs). README.md is published (.github/workflows/sync-docs.yml
# also publishes llms.txt and llms-full.txt); docs/ is the repository's own
# documentation.
SCANNED = ("README.md", "llms.txt", "llms-full.txt", "docs")
# A directory of apps/ is a public site when it has a `public/` directory: the
# static files that Next.js serves from the site's root
# (https://nextjs.org/docs/app/api-reference/file-conventions/public-folder).
# Both sites keep copies of llms.txt and llms-full.txt there, and their pages
# are published too, so the whole site directory is read. A site added later
# is read without editing this file.
APPS_DIR = "apps"
SITE_MARKER = "public"
# Build output and installed dependencies are not pages.
SKIPPED_DIRS = {"node_modules", ".next", "out", ".turbo"}
TEXT_SUFFIXES = {".md", ".mdx", ".txt", ".tsx", ".ts", ".jsx", ".js", ".mjs", ".html", ".json",
                 ".yml", ".yaml", ".toml", ".org"}


@dataclass(frozen=True)
class Stale:
    """A route that no longer exists, and what a page should name instead."""

    name: str
    pattern: re.Pattern[str]
    instead: str


STALE = (
    Stale("the product repository's flake",
          re.compile(r"github:agent-harbor/agent-harbor(?![\w-])"),
          "the services.agent-harbor module of github:agent-harbor/nixpkgs (NixOS), or "
          "https://install.agent-harbor.com"),
    Stale("get.agent-harbor.com/sh", re.compile(r"get\.agent-harbor\.com/sh\b"),
          "https://install.agent-harbor.com"),
    Stale("Cachix", re.compile(r"cachix", re.IGNORECASE),
          "nothing: the installer has no Nix route, and CI pulls from Attic"),
    Stale("install-nix.sh", re.compile(r"install-nix\.sh"),
          "nothing: the installer's Nix route is retired"),
    Stale("a Homebrew tap other than agent-harbor/tap",
          re.compile(r"metacraft-labs/metacraft/agent-harbor|blocksense-network/tap\b"),
          "agent-harbor/tap/agent-harbor"),
    Stale("a Scoop bucket", re.compile(r"metacraft-desktop-packages|scoop\s+install\s+\S*agent-harbor",
                                       re.IGNORECASE),
          "nothing: no Scoop bucket carries Agent Harbor"),
    Stale("a Winget package", re.compile(r"winget\s+install\b.*AgentHarbor", re.IGNORECASE),
          "nothing: Agent Harbor is not in winget-pkgs"),
    Stale("the blocksense-network image", re.compile(r"ghcr\.io/blocksense-network/agent-harbor"),
          "the portable tarball or a native package (https://install.agent-harbor.com)"),
    Stale("the discontinued Docker image", re.compile(r"ghcr\.io/agent-harbor/agent-harbor(?![\w-])"),
          "the portable tarball or a native package (https://install.agent-harbor.com)"),
    # install.agent-harbor.com/windows serves the POSIX install script, so
    # `irm ... | iex` fails (issues/2026-11-20-install-agent-harbor-com-windows-
    # serves-the-posix-install-script-so-the-documented-powershell-install-fails.org).
    # The line may come back once the PowerShell installer of IS-M11
    # (milestones/2026-11-19-Install-Script-and-Nix-Route.milestones.org) ships
    # and is served at that URL; remove this entry then.
    Stale("the unpublished PowerShell installer",
          re.compile(r"\birm\b.*install\.agent-harbor\.com/windows", re.IGNORECASE),
          "nothing yet: say that a Windows installer is coming (IS-M11)"),
)


@dataclass(frozen=True)
class Allowed:
    """One line that may name a stale route, and why."""

    path: str
    substring: str
    reason: str


# Keep this list short: each entry is a line a reader can still follow.
ALLOWED = (
    Allowed("docs/research/Using-Playwright-with-Nix.md", "cachix.enable = false;",
            "devenv's own `cachix` option in a third-party configuration example; it names no "
            "Agent Harbor cache"),
    # docs/ is not published (sync-docs.yml copies only docs/assets). These
    # pages are for members of the organisation, who can read the internal
    # repository; the page says so. The Nix-built macOS app is a route of its
    # own (Packaging.md, "Nix-Built macOS App"), not the retired installer
    # route.
    Allowed("docs/Installing-And-Upgrading.md",
            "nix build github:agent-harbor/agent-harbor/<rev>#agent-harbor-macos-app",
            "the Nix-built macOS app, for organisation members"),
    Allowed("docs/Installing-And-Upgrading.md",
            'nix profile install "github:agent-harbor/agent-harbor/$rev#ah"',
            "the CLI from the same revision as the Nix-built macOS app, for organisation members"),
    Allowed("docs/Installing-And-Upgrading.md",
            'nix build "github:agent-harbor/agent-harbor/$rev#agent-harbor-macos-app"',
            "the Nix-built macOS app, for organisation members"),
    Allowed("docs/vm-setup-guide.md", "nix build github:agent-harbor/agent-harbor#ah-followerd",
            "a fleet-testing VM built by organisation members, not a user install"),
    # IS-M11 (milestones/2026-11-19-Install-Script-and-Nix-Route.milestones.org)
    # added these contributor guides for the PowerShell installer it is
    # building. They tell release engineers how to host and sign it, and say
    # that no release is installable through it yet; they offer no user a
    # route. docs/ is not published.
    Allowed("docs/contributors/how-to-add-windows-signing-secrets.md",
            "script** (`irm https://install.agent-harbor.com/windows | iex`): the script",
            "the IS-M11 signing guide, for release engineers"),
    Allowed("docs/contributors/how-to-set-up-install-script-hosting.md",
            "(`irm https://install.agent-harbor.com/windows | iex`).",
            "the IS-M11 hosting guide, for release engineers"),
)


@dataclass(frozen=True)
class Hit:
    path: str
    line_no: int
    line: str
    stale: Stale


def site_dirs(root: Path) -> list[str]:
    """Each public site directory under apps/ (one with a `public/` directory),
    relative to root."""
    apps = root / APPS_DIR
    if not apps.is_dir():
        return []
    return [path.relative_to(root).as_posix() for path in sorted(apps.iterdir())
            if (path / SITE_MARKER).is_dir()]


def pages(root: Path) -> list[Path]:
    """Every text file under SCANNED and the public sites, skipping build output."""
    found: list[Path] = []
    for rel in (*SCANNED, *site_dirs(root)):
        top = root / rel
        if top.is_file():
            found.append(top)
            continue
        if not top.is_dir():
            continue
        for path in sorted(top.rglob("*")):
            if any(part in SKIPPED_DIRS for part in path.relative_to(root).parts):
                continue
            if path.is_file() and path.suffix in TEXT_SUFFIXES:
                found.append(path)
    return found


def scan(root: Path, allowed: tuple[Allowed, ...]) -> tuple[list[Hit], list[Allowed]]:
    """Return the lines that name a stale route without an allowance, and the
    allowances that matched no line."""
    hits: list[Hit] = []
    used: set[Allowed] = set()
    for path in pages(root):
        rel = path.relative_to(root).as_posix()
        try:
            text = path.read_text(encoding="utf-8")
        except UnicodeDecodeError:
            continue
        for line_no, line in enumerate(text.splitlines(), start=1):
            for stale in STALE:
                if not stale.pattern.search(line):
                    continue
                excuse = next((a for a in allowed if a.path == rel and a.substring in line), None)
                if excuse is None:
                    hits.append(Hit(rel, line_no, line.strip(), stale))
                else:
                    used.add(excuse)
    return hits, [a for a in allowed if a not in used]


def describe(hits: list[Hit]) -> str:
    return "\n".join(f"  {h.path}:{h.line_no}: names {h.stale.name}; use {h.stale.instead}\n"
                     f"      {h.line}" for h in hits)


# --- cases --------------------------------------------------------------------

def case_scanner_catches_every_stale_name() -> None:
    """Falsification: a fixture page naming each stale route fails, one hit per
    name, and an allowance excuses exactly its own line."""
    samples = {
        "the product repository's flake": "nix profile install github:agent-harbor/agent-harbor",
        "get.agent-harbor.com/sh": "curl -fsSL https://get.agent-harbor.com/sh | sh",
        "Cachix": "- Verify Cachix token is valid",
        "install-nix.sh": "sh install/install-nix.sh",
        "a Homebrew tap other than agent-harbor/tap": "brew install metacraft-labs/metacraft/agent-harbor",
        "a Scoop bucket": "scoop install metacraft/agent-harbor",
        "a Winget package": "winget install AgentHarbor.AgentHarbor",
        "the blocksense-network image": "docker pull ghcr.io/blocksense-network/agent-harbor:latest",
        "the discontinued Docker image": "docker pull ghcr.io/agent-harbor/agent-harbor:latest",
        "the unpublished PowerShell installer": "irm https://install.agent-harbor.com/windows | iex",
    }
    assert set(samples) == {s.name for s in STALE}, "every stale name needs a fixture line"
    # Routes that exist, which must not be flagged.
    current = [
        "curl -fsSL https://install.agent-harbor.com | sh",
        "brew install agent-harbor/tap/agent-harbor",
        'inputs.nixpkgs.url = "github:agent-harbor/nixpkgs/nixos-26.05-agent-harbor";',
        "git clone https://github.com/agent-harbor/agent-harbor-public.git",
        # The devcontainer base images and the executor image are kept.
        "FROM ghcr.io/agent-harbor/agent-harbor-nixos-devcontainer-base:latest",
        "docker pull ghcr.io/agent-harbor/executor:latest",
        "Visit https://get.agent-harbor.com for the website.",
    ]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "docs").mkdir()
        (root / "apps/docs.agent-harbor.com/app/x").mkdir(parents=True)
        (root / "apps/docs.agent-harbor.com/node_modules/pkg").mkdir(parents=True)
        (root / "apps/docs.agent-harbor.com/public").mkdir()
        (root / "apps/site.example/public").mkdir(parents=True)
        # An app without public/ is not a site, so its files are not pages.
        (root / "apps/native").mkdir()
        (root / "README.md").write_text("\n".join(current) + "\n", encoding="utf-8")
        (root / "docs/page.md").write_text("\n".join(samples.values()) + "\n", encoding="utf-8")
        (root / "apps/docs.agent-harbor.com/app/x/page.mdx").write_text(
            "curl https://get.agent-harbor.com/sh\n", encoding="utf-8")
        (root / "apps/site.example/public/llms.txt").write_text(
            "irm https://install.agent-harbor.com/windows | iex\n", encoding="utf-8")
        (root / "apps/native/notes.md").write_text("cachix\n", encoding="utf-8")
        # Installed dependencies are not pages.
        (root / "apps/docs.agent-harbor.com/node_modules/pkg/README.md").write_text(
            "cachix\n", encoding="utf-8")

        hits, unused = scan(root, ())
        assert not unused
        found = sorted((h.path, h.stale.name) for h in hits)
        expected = sorted([("docs/page.md", n) for n in samples]
                          + [("apps/docs.agent-harbor.com/app/x/page.mdx", "get.agent-harbor.com/sh"),
                             ("apps/site.example/public/llms.txt", "the unpublished PowerShell installer")])
        assert found == expected, f"scanner found {found}, expected {expected}"

        allow = (Allowed("docs/page.md", "Verify Cachix token", "fixture"),
                 Allowed("docs/page.md", "this line does not exist", "fixture"),
                 Allowed("README.md", "Verify Cachix token", "fixture: wrong file"))
        hits, unused = scan(root, allow)
        assert ("docs/page.md", "Cachix") not in {(h.path, h.stale.name) for h in hits}, \
            "an allowance did not excuse its line"
        assert len(hits) == len(expected) - 1, "an allowance excused more than its line"
        assert [a.substring for a in unused] == ["this line does not exist", "Verify Cachix token"], \
            f"unused allowances not reported: {unused}"


def case_no_page_names_a_stale_route() -> None:
    hits, _ = scan(ROOT, ALLOWED)
    assert not hits, f"{len(hits)} line(s) name a route that does not exist:\n{describe(hits)}"


def case_every_allowance_still_matches() -> None:
    _, unused = scan(ROOT, ALLOWED)
    assert not unused, "ALLOWED entries that match no line (remove them):\n" + "\n".join(
        f"  {a.path}: {a.substring!r}" for a in unused)


def case_the_scan_reads_the_named_trees() -> None:
    """Vacuity guard: the scanned trees exist and hold the pages that carried the
    stale names, so the scan cannot pass by reading nothing; and every public/
    directory under apps/ is read."""
    names = {p.relative_to(ROOT).as_posix() for p in pages(ROOT)}
    for page in ("README.md", "apps/docs.agent-harbor.com/app/getting-started/installation/page.mdx",
                 "docs/Release-Checklist.md",
                 "apps/agent-harbor.com/public/llms.txt", "apps/agent-harbor.com/public/llms-full.txt",
                 "apps/docs.agent-harbor.com/public/llms.txt",
                 "apps/docs.agent-harbor.com/public/llms-full.txt"):
        assert page in names, f"{page} is not scanned"
    for public in sorted((ROOT / APPS_DIR).glob(f"*/{SITE_MARKER}")):
        rel = public.relative_to(ROOT).as_posix()
        assert any(name.startswith(rel + "/") for name in names), f"{rel} is not scanned"


def case_ci_runs_this_check() -> None:
    justfile = (ROOT / "Justfile").read_text(encoding="utf-8")
    assert re.search(r"^test-public-pages-stale-routes:", justfile, re.MULTILINE), \
        "Justfile has no test-public-pages-stale-routes recipe"
    ci = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    lint = re.search(r"^  lint:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n)", ci, re.MULTILINE | re.DOTALL)
    assert lint, "ci.yml has no lint job"
    assert "run: just test-public-pages-stale-routes" in lint.group(1), \
        "ci.yml's lint job does not run just test-public-pages-stale-routes"


CASES = (
    case_scanner_catches_every_stale_name,
    case_the_scan_reads_the_named_trees,
    case_no_page_names_a_stale_route,
    case_every_allowance_still_matches,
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
