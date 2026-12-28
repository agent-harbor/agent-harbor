#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The Cargo target options a focused nextest run needs, derived from its filter.

`cargo nextest run -p <pkg> -E <filter>` builds EVERY test target of the
package (`cargo test --no-run --package <pkg>`) and applies the filter only
when it runs them. For `ah-cli` that is about 470 integration-test binaries,
54 GiB, relinked whenever the library changes, whatever the filter selects
(issues/2026-11-27-the-focused-test-recipe-builds-every-test-binary-of-the-package-whatever-the-filter-selects.org).

Cargo narrows a build with target options (`--test <name>`, `--lib`,
`--bin <name>`). When a filter confines every test it can select to binaries
it names exactly, this prints those options; `just test-rust-package-focused`
splices them in front of the caller's arguments. When it cannot prove such a
bound it prints nothing, and the build is the package's whole test set, as
before.

What bounds a filter (nextest filterset DSL,
https://nexte.st/docs/filtersets/reference/):

* `binary_id(=<pkg>::<test>)`, `binary_id(=<pkg>)` (the library's unit
  tests), `binary_id(=<pkg>::bin/<name>)`, and `binary(=<name>)` for a test
  target or binary of the package, each naming a target `cargo metadata`
  lists for the package (the `=` may be left out when the name has no glob
  metacharacter: nextest's default glob then matches exactly that name);
* `A | B` (also `+`, `or`) when both sides are bounded, `A & B` (also
  `and`) when either is, `A - B` when `A` is, and `none()`.

Anything else (`test(...)`, `package(...)`, `kind(...)`, `not`, a matcher
that is not an exact `=` name, a name the package has no target for) is
unbounded. The bound is skipped as well when the caller passed a target
option of their own, or a name filter outside `-E` (positional, or after
`--`), whose combination with the filter this does not reason about.

Usage: focused_test_targets.py <pkg> [nextest arguments...]
Prints the options shell-quoted, each preceded by one space (the Justfile's
`quote-args` format), or nothing; a one-line note goes to stderr.

Bundled test files (specs/Integration-Test-Bundling.md): a crate whose
`tests/*.rs` files are `#[path]` modules of one or a few bundle targets no
longer has a test target per file. A caller that still names a file's old
binary (`--test <stem>`, `binary(<stem>)`, `binary_id(<pkg>::<stem>)`) means
the tests of that module, so the guard below rewrites such a name to the
bundle that holds the file and confines the run to the module's tests with
`test(/^<stem>::/)`. Without that, cargo would stop at a target it does not
know, and a nextest filter would select nothing.

Usage: focused_test_targets.py guard <cargo arguments...>
The guard `dev-bin/cargo` runs before every `cargo nextest run|list|archive`
in the dev shell, so a plain `cargo nextest run -p ah-cli -E ...` is covered
as well as the recipes. For a run whose packages hold at least
HEAVY_TEST_TARGETS test targets (ah-cli, ah-rest-server, ...) and that
filters (`-E`, or name filters) without choosing targets:

* one package and a filter that bounds the build: exit 10 and print the
  cargo arguments with the target options inserted after the nextest
  subcommand (shell-quoted, for `eval set --`);
* otherwise: exit 20 and explain on stderr how to bound the build, or that
  `AH_ALLOW_FULL_PACKAGE_BUILD=1` builds the whole package deliberately.

Anything else (a light package, no filter, a whole-workspace run, target
options already given, the variable set) exits 0: run unchanged.
"""

from __future__ import annotations

import json
import os
import re
import shlex
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path


# Target options a caller may give that already decide what is built.
TARGET_OPTIONS = {
    "--lib", "--bins", "--bin", "--tests", "--test", "--examples", "--example",
    "--benches", "--bench", "--all-targets", "--doc",
}
# nextest/cargo options that take a separate value, so the value is not a
# positional name filter. An unlisted one makes this read its value as a
# name filter, which refuses the run on a heavy package. The list follows
# `cargo nextest run --help` of the cargo-nextest the dev shell pins
# (0.9.143): every option shown there as `--name <VALUE>`. An option whose
# value is optional (`--timings[=<FMTS>]`) takes it only after `=`, and a
# flag (`--hide-progress-bar`) takes none, so neither is listed.
VALUE_OPTIONS = {
    "-E", "--filterset", "--filter-expr", "-P", "--profile", "-j", "--test-threads",
    "-F", "--features", "--target", "--partition", "--retries", "--run-ignored",
    "--message-format", "--message-format-version", "-p", "--package", "--exclude",
    "--cargo-profile", "--manifest-path", "--config", "--target-dir", "--status-level",
    "--final-status-level", "--failure-output", "--success-output", "--color",
    "--archive-file", "--workspace-remap", "--tool-config-file", "--max-fail",
    "--threads", "--build-jobs", "--cargo-message-format",
    "--config-file", "--user-config-file", "--archive-format", "--binaries-metadata",
    "--build-dir-remap", "--target-dir-remap", "--cargo-metadata", "--extract-to",
    "--flaky-result", "--max-progress-running", "--no-tests", "--platform-filter",
    "-R", "--rerun", "--show-progress", "--stress-count", "--stress-duration",
    "--debugger", "--tracer",
}


@dataclass(frozen=True)
class Targets:
    """What `cargo metadata` lists for the package."""

    lib: str | None
    tests: frozenset[str]
    bins: frozenset[str]
    # (file stem, bundle target) for each tests/*.rs file that is a module
    # of a bundle target rather than a target of its own.
    bundled: tuple[tuple[str, str], ...] = ()

    @property
    def bundle_of(self) -> dict[str, str]:
        """The bundle target that holds each bundled file stem."""
        return dict(self.bundled)

    @property
    def test_files(self) -> int:
        """How many integration-test files the package has, bundled or not:
        the measure of how heavy building all its tests is."""
        bundles = set(self.bundle_of.values())
        return len(self.tests - bundles) + len(self.bundled)


# `#[path = "<stem>.rs"]` followed by `mod <stem>;` in a bundle root
# (scripts/bundle_integration_tests.py writes exactly this form).
BUNDLED_MODULE = re.compile(r'#\[path\s*=\s*"(\w+)\.rs"\]\s*mod\s+(\w+)\s*;')


class Unbounded(Exception):
    """The filter can select tests outside any set of binaries it names."""


def _tokens(expression: str) -> list[tuple[str, str]]:
    """Split a filterset into ("pred", "name(matcher)"), ("op", op) and parens.

    A predicate's matcher is read up to its closing parenthesis; a
    `/regex/` matcher up to its closing slash first, so a regex may hold
    parentheses and `|`. Anything unexpected raises Unbounded."""
    tokens: list[tuple[str, str]] = []
    i, n = 0, len(expression)
    while i < n:
        c = expression[i]
        if c.isspace():
            i += 1
        elif c in "()":
            tokens.append(("paren", c))
            i += 1
        elif c in "|+&-!":
            tokens.append(("op", {"|": "or", "+": "or", "&": "and", "-": "minus", "!": "not"}[c]))
            i += 1
        elif c.isalpha() or c == "_":
            j = i
            while j < n and (expression[j].isalnum() or expression[j] == "_"):
                j += 1
            word = expression[i:j]
            k = j
            while k < n and expression[k].isspace():
                k += 1
            if word in ("or", "and", "not") and not (k < n and expression[k] == "("):
                tokens.append(("op", "minus" if word == "minus" else word))
                i = j
                continue
            if k >= n or expression[k] != "(":
                raise Unbounded(f"unexpected word {word!r}")
            m = k + 1
            while m < n and expression[m].isspace():
                m += 1
            if m < n and expression[m] == "/":
                m += 1
                while m < n and expression[m] != "/":
                    m += 2 if expression[m] == "\\" else 1
                m += 1
            close = expression.find(")", m)
            if close < 0:
                raise Unbounded("unclosed predicate")
            tokens.append(("pred", expression[i:close + 1]))
            i = close + 1
        else:
            raise Unbounded(f"unexpected character {c!r}")
    return tokens


def _predicate(text: str, package: str, targets: Targets) -> frozenset[str]:
    """The target options one predicate confines its tests to."""
    name, _, rest = text.partition("(")
    matcher = rest[:-1].strip()
    if name == "none" and matcher == "":
        return frozenset()
    if matcher.startswith("="):
        value = matcher[1:]
    elif matcher and not any(c in matcher for c in "*?[]{}/~#\\"):
        # binary() and binary_id() match a glob by default; one with no
        # glob metacharacter matches exactly its own text.
        value = matcher
    else:
        raise Unbounded(f"{text} is not an exact name")
    bundle_of = targets.bundle_of
    if name == "binary_id":
        if value == package and targets.lib:
            return frozenset({"--lib"})
        prefix = f"{package}::"
        if value.startswith(prefix):
            binary = value[len(prefix):]
            if binary.startswith("bin/") and binary[4:] in targets.bins:
                return frozenset({f"--bin={binary[4:]}"})
            if binary in targets.tests:
                return frozenset({f"--test={binary}"})
            if binary in bundle_of:
                return frozenset({f"--test={bundle_of[binary]}"})
    if name == "binary":
        if value in targets.tests:
            return frozenset({f"--test={value}"})
        if value in bundle_of:
            return frozenset({f"--test={bundle_of[value]}"})
        if value in targets.bins:
            return frozenset({f"--bin={value}"})
        if targets.lib and value == targets.lib:
            return frozenset({"--lib"})
    raise Unbounded(f"{text} names no target of {package}")


def bound(expression: str, package: str, targets: Targets) -> frozenset[str]:
    """The target options every test `expression` can select lies in, or
    Unbounded. Precedence (nextest's): `not` > `and`/`minus` > `or`."""
    tokens = _tokens(expression)
    position = 0

    def peek() -> tuple[str, str] | None:
        return tokens[position] if position < len(tokens) else None

    def take() -> tuple[str, str]:
        nonlocal position
        if position >= len(tokens):
            raise Unbounded("the expression ends early")
        position += 1
        return tokens[position - 1]

    def atom() -> frozenset[str] | None:
        token = take() if peek() else None
        if token is None:
            raise Unbounded("empty expression")
        if token == ("op", "not"):
            atom()
            return None
        if token == ("paren", "("):
            inner = union()
            if take() != ("paren", ")"):
                raise Unbounded("unbalanced parentheses")
            return inner
        if token[0] == "pred":
            try:
                return _predicate(token[1], package, targets)
            except Unbounded:
                return None
        raise Unbounded(f"unexpected {token}")

    def intersection() -> frozenset[str] | None:
        left = atom()
        while peek() in (("op", "and"), ("op", "minus")):
            operator = take()[1]
            right = atom()
            if operator == "minus":
                continue  # A - B selects within A.
            if left is None:
                left = right
            elif right is not None:
                left = left & right
        return left

    def union() -> frozenset[str] | None:
        left = intersection()
        while peek() == ("op", "or"):
            take()
            right = intersection()
            left = None if left is None or right is None else left | right
        return left

    result = union()
    if position != len(tokens):
        raise Unbounded("trailing tokens")
    if result is None:
        raise Unbounded("a term names no exact binary")
    return result


def filters_of(arguments: list[str]) -> list[str]:
    """The `-E` filtersets in `arguments`, or Unbounded when the arguments
    already choose targets or carry name filters this does not reason about."""
    filters: list[str] = []
    i = 0
    while i < len(arguments):
        argument = arguments[i]
        if argument == "--":
            if arguments[i + 1:]:
                raise Unbounded("arguments after `--` filter tests by name")
            break
        option, has_value, value = argument.partition("=")
        if option in TARGET_OPTIONS:
            raise Unbounded(f"the caller chose targets ({option})")
        if option in ("-E", "--filterset", "--filter-expr"):
            if has_value:
                filters.append(value)
            elif i + 1 < len(arguments):
                filters.append(arguments[i + 1])
                i += 1
            i += 1
            continue
        if argument.startswith("-"):
            if option in VALUE_OPTIONS and not has_value:
                i += 1
            i += 1
            continue
        raise Unbounded(f"name filter {argument!r}")
    if not filters:
        raise Unbounded("no filterset")
    return filters


def package_targets(package: str) -> Targets:
    """The package's lib, test and bin targets, from `cargo metadata`."""
    output = subprocess.run(
        [os.environ.get("AH_REAL_CARGO") or "cargo", "metadata", "--no-deps", "--format-version", "1"],
        check=True, capture_output=True, text=True, timeout=120,
    ).stdout
    for entry in json.loads(output).get("packages", []):
        if entry.get("name") != package:
            continue
        lib, tests, bins, bundled = None, set(), set(), []
        for target in entry.get("targets", []):
            kinds = set(target.get("kind", []))
            if kinds & {"lib", "rlib", "proc-macro", "cdylib", "dylib", "staticlib"}:
                lib = target["name"].replace("-", "_")
            if "test" in kinds:
                tests.add(target["name"])
                bundled += [(stem, target["name"]) for stem in bundled_modules(target.get("src_path"))]
            if "bin" in kinds:
                bins.add(target["name"])
        return Targets(lib, frozenset(tests), frozenset(bins), tuple(sorted(bundled)))
    raise Unbounded(f"cargo metadata lists no package {package}")


def bundled_modules(src_path: str | None) -> list[str]:
    """The file stems a test target's root declares as `#[path]` modules of
    its own name (empty for an ordinary test file, or one that cannot be read)."""
    if not src_path:
        return []
    try:
        source = Path(src_path).read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return []
    return [stem for stem, module in BUNDLED_MODULE.findall(source) if stem == module]


def translate(package: str, arguments: list[str], targets: Targets) -> tuple[list[str], list[str]] | None:
    """`arguments` with each old per-file binary name of a bundled file
    rewritten to its bundle (see the module docstring), and the names
    rewritten; None when nothing names a bundled file.

    `--test <stem>` becomes `--test=<bundle>` and adds the module's tests to
    the filter; in a filterset, `binary(<stem>)` and
    `binary_id(<pkg>::<stem>)` (exact names only) become the bundle's binary
    (`binary_id(=<pkg>::<bundle>)`) intersected with `test(/^<stem>::/)`. Several `-E` values are united
    first, as nextest unites them, and then confined to what the target
    options select."""
    bundle_of = {stem: bundle for stem, bundle in targets.bundled if stem not in targets.tests}
    if not bundle_of:
        return None
    renamed: list[str] = []

    def module(stem: str) -> str:
        renamed.append(stem)
        # binary_id, not binary: two crates' bundles may share a name.
        return f"(binary_id(={package}::{bundle_of[stem]}) & test(/^{stem}::/))"

    def rewrite_filter(expression: str) -> str:
        def binary(match: re.Match[str]) -> str:
            return module(match.group(1)) if match.group(1) in bundle_of else match.group(0)

        def binary_id(match: re.Match[str]) -> str:
            pkg, stem = match.group(1), match.group(2)
            return module(stem) if pkg == package and stem in bundle_of else match.group(0)

        expression = re.sub(r"\bbinary\(\s*=?\s*(\w+)\s*\)", binary, expression)
        return re.sub(r"\bbinary_id\(\s*=?\s*([\w-]+)::(\w+)\s*\)", binary_id, expression)

    rest: list[str] = []
    filters: list[str] = []
    selected: list[str] = []  # one filter term per target option, when one names a bundled file
    options: list[str] = []
    i = 0
    while i < len(arguments):
        argument = arguments[i]
        option, has_value, value = argument.partition("=")
        if argument == "--":
            rest += arguments[i:]
            break
        takes_value = option in ("-E", "--filterset", "--filter-expr", "--test", "--bin") and not has_value
        if takes_value and i + 1 < len(arguments):
            value, has_value, i = arguments[i + 1], True, i + 1
        if option in ("-E", "--filterset", "--filter-expr") and has_value:
            filters.append(rewrite_filter(value))
        elif option == "--test" and has_value:
            if value in bundle_of:
                selected.append(module(value))
                bundle = f"--test={bundle_of[value]}"
                if bundle not in options:
                    options.append(bundle)
            else:
                selected.append(f"binary(={value})")
                options.append(f"--test={value}")
        elif option == "--bin" and has_value:
            selected.append(f"binary_id(={package}::bin/{value})")
            options.append(f"--bin={value}")
        elif option == "--lib":
            selected.append(f"binary_id(={package})")
            options.append(option)
        else:
            rest.append(argument)
        i += 1
    if not renamed:
        return None
    if any(a.partition("=")[0] in TARGET_OPTIONS - {"--test", "--bin", "--lib"} for a in rest):
        # --tests, --all-targets and the like already build the bundle; only
        # the filters need the new names.
        selected = []
    expression = " | ".join(f"({f})" for f in filters) if len(filters) > 1 else "".join(filters)
    if selected:
        confine = " | ".join(selected)
        expression = f"({confine}) & ({expression})" if expression else confine
    new = options + rest
    if expression:
        new += ["-E", expression]
    return new, sorted(set(renamed))


def target_options(package: str, arguments: list[str], targets: Targets | None = None) -> list[str]:
    """The options to add, sorted; Unbounded when there is no bound."""
    filters = filters_of(arguments)
    if targets is None:
        targets = package_targets(package)
    options: set[str] = set()
    for expression in filters:  # nextest unites several -E values
        options |= bound(expression, package, targets)
    if not options:
        raise Unbounded("the filter selects no binary")
    return sorted(options)


# A package with at least this many integration-test files is too big to
# build whole for a filtered run (ah-cli: 475, ah-rest-server: 387, in
# 2026-11). Files, not targets: a bundled crate has few targets but builds
# every file of each.
HEAVY_TEST_TARGETS = 100
NEXTEST_BUILDING = {"run", "r", "list", "l", "archive"}
PASS, NARROWED, REFUSED = 0, 10, 20


def _packages_and_rest(arguments: list[str]) -> tuple[list[str], list[str]]:
    """The `-p`/`--package` values, and the arguments without them."""
    packages, rest, i = [], [], 0
    while i < len(arguments):
        argument = arguments[i]
        option, has_value, value = argument.partition("=")
        if option in ("-p", "--package"):
            if has_value:
                packages.append(value)
            elif i + 1 < len(arguments):
                packages.append(arguments[i + 1])
                i += 1
        else:
            rest.append(argument)
        i += 1
    return packages, rest


def guard(cargo_arguments: list[str], targets_of=None, environ=None) -> tuple[int, list[str], str]:
    """Decide a `cargo nextest ...` invocation: (PASS, [], ""), (NARROWED,
    new cargo arguments, note) or (REFUSED, [], reason)."""
    environ = os.environ if environ is None else environ
    try:
        nextest = cargo_arguments.index("nextest")
    except ValueError:
        return PASS, [], ""
    if cargo_arguments[nextest + 1:nextest + 2] == [] or cargo_arguments[nextest + 1] not in NEXTEST_BUILDING:
        return PASS, [], ""
    head, arguments = cargo_arguments[:nextest + 2], cargo_arguments[nextest + 2:]
    if "--workspace" in arguments or "--all" in arguments:
        return PASS, [], ""
    packages, rest = _packages_and_rest(arguments)
    if not packages:
        return PASS, [], ""
    targets_of = targets_of or package_targets
    targets_by_package = {}
    for package in packages:
        try:
            targets_by_package[package] = targets_of(package)
        except (Unbounded, subprocess.SubprocessError, OSError, ValueError):
            continue

    # An old per-file binary name of a bundled file is rewritten whatever
    # else happens: left alone it builds nothing or selects nothing.
    renamed = ""
    if len(packages) == 1 and packages[0] in targets_by_package:
        translated = translate(packages[0], rest, targets_by_package[packages[0]])
        if translated:
            rest, names = translated
            arguments = ["-p", packages[0], *rest]
            renamed = (
                f"{', '.join(names)} of {packages[0]} are modules of a bundled test binary now "
                "(specs/Integration-Test-Bundling.md); running them as " + " ".join(shlex.quote(a) for a in rest)
            )

    def unchanged() -> tuple[int, list[str], str]:
        return (NARROWED, head + arguments, renamed) if renamed else (PASS, [], "")

    if environ.get("AH_ALLOW_FULL_PACKAGE_BUILD") == "1":
        return unchanged()
    try:
        filters_of(rest)
    except Unbounded as reason:
        text = str(reason)
        if text.startswith("the caller chose targets") or text == "no filterset" and not _has_name_filter(rest):
            return unchanged()
    heavy = [(p, t) for p, t in targets_by_package.items() if t.test_files >= HEAVY_TEST_TARGETS]
    if not heavy:
        return unchanged()
    if len(packages) == 1:
        package, targets = heavy[0]
        try:
            options = target_options(package, rest, targets)
        except Unbounded as reason:
            return REFUSED, [], _refusal(package, targets.test_files, str(reason))
        new = head + options + arguments
        note = f"building only {' '.join(options)} of {package} (from the filter)"
        return NARROWED, new, f"{renamed}; {note}" if renamed else note
    names = ", ".join(f"{p} ({t.test_files} test files)" for p, t in heavy)
    return REFUSED, [], _refusal(names, None, "several packages: give --test/--lib for the ones you need")


def _has_name_filter(arguments: list[str]) -> bool:
    try:
        filters_of(arguments)
    except Unbounded as reason:
        return str(reason).startswith(("name filter", "arguments after"))
    return False


def _refusal(package: str, tests: int | None, reason: str) -> str:
    size = f" ({tests} test files)" if tests is not None else ""
    return (
        f"cargo nextest: refusing to build every test target of {package}{size} for a filtered run "
        f"({reason}). nextest builds the whole package before it filters "
        "(issues/2026-11-27-the-focused-test-recipe-builds-every-test-binary-of-the-package-whatever-the-filter-selects.org). "
        "Bound the build: name the binaries exactly in the filter (binary(=<test>), binary_id(=<pkg>::<test>)), "
        "or pass --test <test> / --lib; or set AH_ALLOW_FULL_PACKAGE_BUILD=1 to build the whole package on purpose."
    )


def main(argv: list[str]) -> int:
    if argv[:1] == ["guard"]:
        try:
            decision, new, message = guard(argv[1:])
        except Exception as error:  # never block a build on a bug here
            print(f"focused: guard skipped ({error!r})", file=sys.stderr)
            return PASS
        if message:
            print(f"{'focused' if decision == NARROWED else 'error'}: {message}", file=sys.stderr)
        if decision == NARROWED:
            sys.stdout.write(" ".join(shlex.quote(a) for a in new))
        return decision
    if not argv:
        print("usage: focused_test_targets.py <pkg> [nextest arguments...]", file=sys.stderr)
        return 2
    package, arguments = argv[0], argv[1:]
    try:
        options = target_options(package, arguments)
    except Unbounded as reason:
        if any(a.split("=", 1)[0] in ("-E", "--filterset", "--filter-expr") for a in arguments):
            print(f"focused: building every test target of {package} ({reason})", file=sys.stderr)
        return 0
    except (subprocess.SubprocessError, OSError, ValueError) as error:
        print(f"focused: cannot read {package}'s targets ({error}); building every one", file=sys.stderr)
        return 0
    print(f"focused: building only {' '.join(options)} (from the filter)", file=sys.stderr)
    sys.stdout.write("".join(" " + shlex.quote(option) for option in options))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
