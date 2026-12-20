#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Link a crate's integration tests into one test binary, or a few.

Cargo makes every `tests/*.rs` file its own test target, and every target
links its own copy of the crate and its whole dependency closure. For a crate
with N such files that is N links of the same closure and N binaries of
roughly the same size on disk. Declared as modules of one `[[test]]` target,
the files link once. nextest still runs every test in its own process, so
isolation does not change; a test's name gains its file stem as a module
prefix (`crypto_integration::encrypts` in the `integration` binary instead
of `encrypts` in the `crypto_integration` binary).
See specs/Integration-Test-Bundling.md.

Usage:
    bundle_integration_tests.py <crate-dir> [--bundles K] [--name <bundle>] [--check]

With the default `--bundles 1` it writes `tests/<bundle>.rs` (default
`integration`) declaring every other `tests/*.rs` as a `#[path]` module. With
`--bundles K` (K > 1) it writes `tests/<bundle>_01.rs` ... `<bundle>_K.rs`,
each declaring a contiguous alphabetical range of the files, the ranges cut
so that each bundle holds about the same number of lines: the front end of
one compilation unit is serial, so lines, not files, set how long a bundle
takes to rebuild. Either way it sets `autotests = false` in the crate's
`[package]` and declares the bundles as `[[test]]` targets. With `--check`
it only reports whether the crate can be bundled mechanically (exit 0) or
why not (exit 1).

Test targets the manifest already declares with `[[test]]` (a renamed
binary, one with `required-features`) stay targets of their own.

It refuses a crate whose tests depend on being their own binary, because
those need a hand-made change first:

* `autotests` already in the manifest, or a test file that already has a
  bundle's name;
* `crate::` paths in a test file's code (they would name the bundle root);
* `#[macro_export]` in a test file or a helper module: it exports the macro
  at the bundle root, once for every file that includes the helper (a
  duplicate definition), and bare invocations inside the modules stop
  finding it there (https://doc.rust-lang.org/reference/macros-by-example.html#path-based-scope).
  Drop `#[macro_export]` and declare the helper `#[macro_use] mod <helper>;`,
  which works in both layouts (textual scope);
* a crate-level inner attribute other than lint and `cfg` attributes;
* `fn main` in a test file (a `harness = false` style test);
* a test that re-runs its own executable with `--exact <name>`: in the
  bundle the name gains the module prefix and the child would run nothing.

`autotests = false` means a new `tests/*.rs` file is compiled only once a
bundle declares it. The first bundle root therefore carries a test,
`every_test_file_is_bundled`, that fails while any file is undeclared.
"""

from __future__ import annotations

import argparse
import os
import pathlib
import re
import sys

# Inner attributes that are as valid on a module as on a crate root.
# `#[macro_export]` (also inside `cfg_attr`), which puts a macro at the crate root.
MACRO_EXPORT = re.compile(r"#\[\s*(cfg_attr\s*\(.*,\s*)?macro_export\b")

# Library entry points that re-run the calling test binary with
# `--exact <test name>` (found by the 36-crate bundled run, 2026-12-20:
# ah-session-supervision passes its bare test names to
# ah_proc_contain::contract::isolated). A test file using one must build the
# name from module_path!().
REEXEC_HELPERS = ("ah_proc_contain::contract",)

MODULE_SAFE_INNER_ATTRIBUTES = {"allow", "cfg", "cfg_attr", "deny", "doc", "expect", "forbid", "warn"}


def code_of(source: str) -> str:
    """The source without its line comments (doc comments included), so a
    path a comment mentions is not taken for code."""
    return "\n".join(line for line in source.splitlines() if not line.lstrip().startswith("//"))


def bundle_names(bundle: str, count: int) -> list[str]:
    """The bundle targets' names: `<bundle>`, or `<bundle>_01` ... for several."""
    if count == 1:
        return [bundle]
    width = max(2, len(str(count)))
    return [f"{bundle}_{index:0{width}d}" for index in range(1, count + 1)]


def explicit_test_paths(manifest: str) -> set[str]:
    """The `path`s of the `[[test]]` targets the manifest already declares.
    They stay targets of their own: a renamed binary or one with
    `required-features` was declared for a reason the bundle cannot carry."""
    return set(re.findall(r'^\[\[test\]\]\n(?:(?!\[).*\n)*?path\s*=\s*"([^"]+)"', manifest, re.M))


def test_files(crate: pathlib.Path, names: list[str]) -> list[pathlib.Path]:
    """The `tests/*.rs` files to bundle: bundle roots and the files of
    explicitly declared test targets excluded."""
    explicit = explicit_test_paths((crate / "Cargo.toml").read_text())
    return sorted(
        p for p in (crate / "tests").glob("*.rs") if p.stem not in names and f"tests/{p.name}" not in explicit
    )


def problems_of(crate: pathlib.Path, names: list[str]) -> list[str]:
    """Why the crate's tests cannot be bundled mechanically (empty: they can)."""
    manifest = (crate / "Cargo.toml").read_text()
    problems = []
    if re.search(r"^autotests\s*=", manifest, re.M):
        problems.append("Cargo.toml already sets autotests")
    for name in names:
        if (crate / "tests" / f"{name}.rs").exists():
            problems.append(f"tests/{name}.rs is already a test file of its own; pick another --name")
    for path in test_files(crate, names):
        source = path.read_text()
        if re.search(r"\bcrate::", code_of(source)):
            problems.append(f"{path.name}: uses crate:: paths")
        if MACRO_EXPORT.search(code_of(source)):
            problems.append(f"{path.name}: uses #[macro_export]")
        for attribute in re.findall(r"^#!\[(\w+)", source, re.M):
            if attribute not in MODULE_SAFE_INNER_ATTRIBUTES:
                problems.append(f"{path.name}: crate-level inner attribute #![{attribute}]")
        if re.search(r"^\s*(pub\s+)?fn\s+main\s*\(", source, re.M):
            problems.append(f"{path.name}: defines fn main")
        if "current_exe()" in source and "--exact" in source and "module_path!()" not in source:
            problems.append(f"{path.name}: re-runs its own executable with --exact")
        if "module_path!()" not in source:
            # Library helpers that re-run the test binary with --exact <name>
            # for the caller: in a bundle the caller's test is
            # `<stem>::<name>`, so a bare name re-runs nothing.
            for helper in REEXEC_HELPERS:
                if helper in source:
                    problems.append(f"{path.name}: re-runs itself through {helper} without module_path!()")
    # Helper modules that test files include, under tests/<dir>/ or by
    # `#[path]` from anywhere (another crate's test support): `crate::`
    # there named the test file's root, and would name the bundle root; a
    # `#[macro_export]` there was exported once per test binary, and would be
    # exported to the bundle root once per including file.
    tests = crate / "tests"
    for path in helper_files(tests, test_files(crate, names)):
        code = code_of(path.read_text())
        shown = os.path.relpath(path, tests)
        if re.search(r"\bcrate::", code):
            problems.append(f"{shown}: uses crate:: paths")
        if MACRO_EXPORT.search(code):
            problems.append(f"{shown}: uses #[macro_export]")
    return problems


PATH_ATTRIBUTE = re.compile(r'#\[\s*path\s*=\s*"([^"]+)"\s*\]')


def helper_files(tests: pathlib.Path, roots: list[pathlib.Path]) -> list[pathlib.Path]:
    """The helper modules the test files can include: every `.rs` file under
    a subdirectory of `tests`, and every file a `#[path]` attribute names,
    followed from the test files and from those helpers. A `#[path]` is
    resolved against the including file's directory, which is what rustc
    does for a crate root and for a file itself loaded by `#[path]`
    (https://doc.rust-lang.org/reference/items/modules.html#the-path-attribute).
    A path that names no file is left to the compiler."""
    found = {p.resolve() for p in tests.glob("*/**/*.rs")}
    pending = [p.resolve() for p in roots] + sorted(found)
    seen: set[pathlib.Path] = set()
    while pending:
        path = pending.pop()
        if path in seen:
            continue
        seen.add(path)
        for target in PATH_ATTRIBUTE.findall(code_of(path.read_text())):
            included = (path.parent / target).resolve()
            if included.is_file() and included not in found:
                found.add(included)
                pending.append(included)
    roots_set = {p.resolve() for p in roots}
    return sorted(found - roots_set)


def partition(files: list[pathlib.Path], count: int) -> list[list[pathlib.Path]]:
    """`files` (sorted) cut into `count` non-empty contiguous runs, the
    largest run as small in lines as any such cut allows: the smallest cap
    is found by bisection, a greedy fill under that cap gives the runs, and
    a run is closed early whenever the files left are only enough to give
    each run still to fill one file."""
    lines = [max(1, f.read_text().count("\n")) for f in files]

    def runs_needed(cap: int) -> int:
        runs, current = 1, 0
        for size in lines:
            if current + size > cap:
                runs, current = runs + 1, 0
            current += size
        return runs

    low, high = max(lines), sum(lines)
    while low < high:
        middle = (low + high) // 2
        if runs_needed(middle) <= count:
            high = middle
        else:
            low = middle + 1
    groups: list[list[pathlib.Path]] = [[]]
    current = 0
    for position, (file, size) in enumerate(zip(files, lines)):
        runs_left = count - len(groups)
        files_left = len(files) - position
        if groups[-1] and (current + size > low or files_left <= runs_left):
            groups.append([])
            current = 0
        groups[-1].append(file)
        current += size
    return groups


GUARD = """
/// A file under `tests/` that no bundle root declares is never compiled
/// (autotests are off), so its tests would silently stop running.
#[test]
fn every_test_file_is_bundled() {{
    const BUNDLES: &[&str] = &[{bundles}];
    // Files that are test targets of their own (`[[test]]` in Cargo.toml).
    const STANDALONE: &[&str] = &[{standalone}];
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut declared = Vec::new();
    for bundle in BUNDLES {{
        let root = std::fs::read_to_string(dir.join(format!("{{bundle}}.rs"))).expect("read a bundle root");
        declared.extend(
            root.lines()
                .filter_map(|line| line.trim().strip_prefix("mod ")?.strip_suffix(';'))
                .map(str::to_owned),
        );
    }}
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("list tests/") {{
        let path = entry.expect("read a tests/ entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {{
            continue;
        }}
        let stem = path.file_stem().and_then(|s| s.to_str()).expect("UTF-8 file name");
        if !BUNDLES.contains(&stem) && !STANDALONE.contains(&stem) && !declared.iter().any(|d| d == stem) {{
            missing.push(stem.to_owned());
        }}
    }}
    missing.sort();
    assert!(
        missing.is_empty(),
        "tests/*.rs files no bundle declares: {{missing:?}}; add each as `#[path = \\"<file>.rs\\"] mod <file>;` \\
         to the bundle root {hint}",
    );
}}
"""


def bundle_root(files: list[pathlib.Path], names: list[str], index: int, standalone: list[str]) -> str:
    """The source of `tests/<names[index]>.rs`."""
    modules = "".join(f'#[path = "{f.name}"]\nmod {f.stem};\n' for f in files)
    several = len(names) > 1
    if several:
        scope = (
            f"//! Bundle {index + 1} of {len(names)}: the files from `{files[0].name}` to\n"
            f"//! `{files[-1].name}`, in alphabetical order. The ranges are cut so that\n"
            "//! each bundle holds about the same number of lines, which is what sets\n"
            "//! how long one takes to rebuild.\n"
        )
    else:
        scope = ""
    header = (
        "// Copyright 2026 Schelling Point Labs Inc\n"
        "// SPDX-License-Identifier: AGPL-3.0-only\n\n"
        f"//! {'Some' if several else 'All'} of this crate's integration tests, linked into one test binary.\n"
        "//!\n"
        "//! Each `tests/<name>.rs` is a module here rather than its own test target,\n"
        "//! so the crate and its dependencies are linked once instead of once per\n"
        "//! file. nextest still runs every test in its own process. Autotests are\n"
        "//! off (`autotests = false`), so a new file under `tests/` is compiled only\n"
        "//! once a bundle declares it; `every_test_file_is_bundled` fails until one\n"
        "//! does. Written by `scripts/bundle_integration_tests.py`; see\n"
        "//! specs/Integration-Test-Bundling.md.\n"
        + ("//!\n" + scope if scope else "")
        + "\n"
    )
    guard = ""
    if index == 0:
        hint = (
            "whose alphabetical range holds it (Cargo.toml lists them)" if several else f"tests/{names[0]}.rs"
        )
        guard = GUARD.format(
            bundles=", ".join(f'"{n}"' for n in names), standalone=", ".join(f'"{n}"' for n in standalone), hint=hint,
        )
    return header + modules + guard


def bundled_manifest(manifest: str, names: list[str], groups: list[list[pathlib.Path]]) -> str:
    """The manifest with autotests off and the bundle targets declared."""
    manifest, count = re.subn(
        r"(^\[package\]\n(?:[^\[\n].*\n|\n)*?)(?=\n*\[)",
        lambda m: m.group(1).rstrip("\n") + "\nautotests = false\n",
        manifest,
        count=1,
        flags=re.M,
    )
    if count != 1:
        raise SystemExit("could not find the [package] table")
    if len(names) == 1:
        intro = (
            f"# Every tests/*.rs file is a module of the one `{names[0]}` test binary\n"
            f"# (tests/{names[0]}.rs, written by scripts/bundle_integration_tests.py), so the\n"
            "# crate and its dependencies are linked once rather than once per file.\n"
        )
    else:
        intro = (
            f"# Every tests/*.rs file is a module of one of {len(names)} test binaries, each\n"
            "# declaring an alphabetical range of the files (written by\n"
            "# scripts/bundle_integration_tests.py; specs/Integration-Test-Bundling.md\n"
            "# records why this many). The crate and its dependencies are linked once\n"
            "# per bundle rather than once per file. A new file goes into the bundle\n"
            "# whose range holds its name.\n"
        )
    targets = "".join(
        (f"# {group[0].name} .. {group[-1].name}\n" if len(names) > 1 else "")
        + f'[[test]]\nname = "{name}"\npath = "tests/{name}.rs"\n'
        for name, group in zip(names, groups)
    )
    return manifest.rstrip("\n") + "\n\n" + intro + targets


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("crate", type=pathlib.Path)
    parser.add_argument("--name", default="integration")
    parser.add_argument("--bundles", type=int, default=1)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args(argv)
    crate = args.crate
    names = bundle_names(args.name, args.bundles)
    files = test_files(crate, names)
    if len(files) < 2 or len(files) < args.bundles:
        print(f"{crate}: {len(files)} test file(s); nothing to bundle into {args.bundles}", file=sys.stderr)
        return 1
    problems = problems_of(crate, names)
    if problems:
        print(f"{crate}: cannot bundle:\n  " + "\n  ".join(problems), file=sys.stderr)
        return 1
    if args.check:
        print(f"{crate}: {len(files)} test files can be bundled")
        return 0
    groups = partition(files, args.bundles) if args.bundles > 1 else [files]
    standalone = sorted(pathlib.Path(p).stem for p in explicit_test_paths((crate / "Cargo.toml").read_text()))
    for index, (name, group) in enumerate(zip(names, groups)):
        (crate / "tests" / f"{name}.rs").write_text(bundle_root(group, names, index, standalone))
    manifest = crate / "Cargo.toml"
    manifest.write_text(bundled_manifest(manifest.read_text(), names, groups))
    print(f"{crate}: bundled {len(files)} test files into {', '.join(f'tests/{n}.rs' for n in names)}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
