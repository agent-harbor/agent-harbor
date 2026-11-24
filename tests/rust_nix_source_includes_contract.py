#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Every file a Rust crate embeds at compile time is in the Nix Rust source.

The Nix Rust packages (`nix/packages.nix`) build from a filtered source:
the workspace members plus the explicit `rootFiles` list. A crate that
`include_str!`s or `include_bytes!`s a file outside its own directory, or
points rust-embed's `#[folder]` at one, compiles in a checkout and fails
only in the Nix build, which is how `ah-cloud-bootstrap` broke the macOS app
when it began embedding `packaging/cloud-launchers/common/`
(resolved issue, in git history: issues/2026-11-20-nix-rust-source-omits-packaging-cloud-launchers-common-
so-the-macos-app-does-not-build.org).

This scans the non-test Rust source of every workspace member (and the
root `src/`) for those embeds and checks that each resolved path is inside
a member or a `rootFiles` entry. Test code is skipped: the Nix packages set
`doCheck = false`, so an embed under `#[cfg(test)]` or in a `#[test]`
function is never compiled there. The few paths the source builder overlays
from outside the fileset (the WebUI bundle) are listed in OVERLAID.

It reads the files as text and evaluates no Nix, so it runs anywhere in
milliseconds. The self-tests below drive the same scanner over small
sources, so a scanner regression cannot pass by finding nothing.
"""

from __future__ import annotations

from pathlib import Path
import re
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ROOT / "nix" / "packages.nix"

# Overlaid into the Rust source by `rustWorkspaceSource` from a store path
# rather than selected by the fileset (`webuiClientDir` in nix/packages.nix).
OVERLAID = ("webui/app/dist/client",)

EMBED = re.compile(
    r'include_(?:str|bytes)!\(\s*"(?P<include>[^"]+)"'
    r'|#\[folder\s*=\s*"(?P<folder>[^"]+)"\]'
)
RAW_STRING_START = re.compile(r'b?r(#*)"')
CHAR_LITERAL = re.compile(r"'(?:\\.[^']*|[^'\\])'")
# Attributes that make the next item test-only.
TEST_ATTRIBUTE = re.compile(
    r"#\[\s*(?:cfg\(\s*(?:all\(\s*)?test\b|test\s*\]|[\w:]+::test\b)"
)


class ContractError(AssertionError):
    pass


def require(ok: bool, detail: str) -> None:
    if not ok:
        raise ContractError(detail)


def code_mask(source: str) -> list[bool]:
    """True at each offset that is Rust code, False inside comments, string
    literals and char literals, so braces and attributes are found only in
    code. Raw strings (r"..", r#".."#) and nested block comments are handled."""
    mask = [True] * len(source)
    pos = 0
    n = len(source)

    def blank(start: int, stop: int) -> None:
        for i in range(start, min(stop, n)):
            mask[i] = False

    while pos < n:
        ch = source[pos]
        if source.startswith("//", pos):
            end = source.find("\n", pos)
            end = n if end < 0 else end
            blank(pos, end)
            pos = end
        elif source.startswith("/*", pos):
            depth, i = 1, pos + 2
            while i < n and depth:
                if source.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif source.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
            blank(pos, i)
            pos = i
        elif ch in "br" and (raw := RAW_STRING_START.match(source, pos)) and (
            pos == 0 or not (source[pos - 1].isalnum() or source[pos - 1] == "_")
        ):
            closing = '"' + raw.group(1)
            end = source.find(closing, raw.end())
            end = n if end < 0 else end + len(closing)
            blank(raw.end(), end - len(closing))
            pos = end
        elif ch == '"':
            i = pos + 1
            while i < n and source[i] != '"':
                i += 2 if source[i] == "\\" else 1
            blank(pos + 1, i)
            pos = i + 1
        elif ch == "'" and (char := CHAR_LITERAL.match(source, pos)):
            blank(pos, char.end())
            pos = char.end()
        else:
            pos += 1
    return mask


def test_regions(source: str, mask: list[bool]) -> list[tuple[int, int]]:
    """Spans of items annotated as test-only: from the attribute to the end of
    the item's `{...}` block (or its `;`)."""
    regions = []
    for match in TEST_ATTRIBUTE.finditer(source):
        if not mask[match.start()]:
            continue
        i = match.end()
        while i < len(source) and not (mask[i] and source[i] in "{;"):
            i += 1
        if i >= len(source) or source[i] == ";":
            regions.append((match.start(), i))
            continue
        depth = 0
        while i < len(source):
            if mask[i] and source[i] == "{":
                depth += 1
            elif mask[i] and source[i] == "}":
                depth -= 1
                if depth == 0:
                    break
            i += 1
        regions.append((match.start(), i))
    return regions


def build_embeds(source: str) -> list[tuple[str, str]]:
    """(kind, path) of each embed outside test code."""
    mask = code_mask(source)
    regions = test_regions(source, mask)
    found = []
    for match in EMBED.finditer(source):
        at = match.start()
        if not mask[at] or any(start <= at <= stop for start, stop in regions):
            continue
        kind = "include" if match.group("include") else "folder"
        found.append((kind, match.group(kind)))
    return found


def nix_root_files(text: str) -> list[str]:
    """The paths in packages.nix's `rootFiles = [ ... ];`, comments dropped."""
    start = text.index("rootFiles = [")
    block = text[start + len("rootFiles = [") : text.index("];", start)]
    paths = []
    for line in block.splitlines():
        entry = line.split("#", 1)[0].strip()
        if entry:
            require(entry.startswith("../"), f"unexpected rootFiles entry {entry!r}")
            paths.append(entry.removeprefix("../").rstrip("/"))
    return paths


def covered(relative: str, allowed: list[str]) -> bool:
    return any(relative == a or relative.startswith(a + "/") for a in allowed)


def check_tree() -> list[str]:
    members = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["members"]
    roots = nix_root_files(PACKAGES.read_text())
    allowed = list(members) + roots + list(OVERLAID)
    problems = []
    for base in [*members, "src"]:
        for path in sorted((ROOT / base).rglob("*.rs")):
            relative_parts = path.relative_to(ROOT / base).parts
            # Integration tests, benches and examples are not part of a build.
            if relative_parts[0] in ("tests", "benches", "examples", "target"):
                continue
            source = path.read_text(errors="replace")
            # Lexing is the slow part; most files embed nothing.
            if not EMBED.search(source):
                continue
            for kind, embedded in build_embeds(source):
                # include_str! resolves against the file; #[folder] against the crate.
                anchor = path.parent if kind == "include" else ROOT / base
                target = (anchor / embedded).resolve()
                if ROOT not in target.parents:
                    problems.append(f"{path.relative_to(ROOT)}: {embedded} leaves the repository")
                    continue
                relative = target.relative_to(ROOT).as_posix()
                if not covered(relative, allowed):
                    problems.append(
                        f"{path.relative_to(ROOT)}: embeds {relative}, which is not in "
                        "the Nix Rust source (add it to rootFiles in nix/packages.nix)"
                    )
    return problems


def self_test() -> None:
    sample = r'''
const A: &str = include_str!("../../../packaging/a.sh");
// include_str!("../commented.sh")
const S: &str = "include_str!(\"../in-a-string.sh\") {";
const R: &str = r#"} include_str!("../in-raw.sh") {"#;
const C: char = '{';
fn uses<'a>(x: &'a str) -> &'a str { x }
#[cfg(test)]
mod tests {
    const T: &str = include_str!("../../../docs/test-only.svg");
    fn inner() { let _ = "}"; }
}
#[cfg(all(test, target_os = "linux"))]
mod linux_tests { const U: &[u8] = include_bytes!("../linux-only.bin"); }
#[tokio::test]
async fn t() { let _ = include_str!("../tokio-test.txt"); }
#[derive(RustEmbed)]
#[folder = "../../ah-lib/"]
struct Assets;
const B: &[u8] = include_bytes!("../after-tests.bin");
'''
    found = build_embeds(sample)
    require(
        found
        == [
            ("include", "../../../packaging/a.sh"),
            ("folder", "../../ah-lib/"),
            ("include", "../after-tests.bin"),
        ],
        f"scanner found {found}",
    )
    roots = nix_root_files('rootFiles = [\n  ../Cargo.toml # c\n  # ../gone\n  ../packaging/x\n];')
    require(roots == ["Cargo.toml", "packaging/x"], f"rootFiles parse: {roots}")
    require(covered("packaging/x/y.sh", roots), "a file under an entry is covered")
    require(not covered("packaging/xy.sh", roots), "a sibling prefix is not covered")


def main() -> int:
    try:
        self_test()
        problems = check_tree()
    except ContractError as error:
        print(f"rust-nix-source-includes: self-test failed: {error}", file=sys.stderr)
        return 1
    for problem in problems:
        print(f"rust-nix-source-includes: {problem}", file=sys.stderr)
    if problems:
        return 1
    print("rust-nix-source-includes: every compile-time embed is in the Nix Rust source")
    return 0


if __name__ == "__main__":
    sys.exit(main())
