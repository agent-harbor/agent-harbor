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
import shlex
import subprocess
import sys
from dataclasses import dataclass


# Target options a caller may give that already decide what is built.
TARGET_OPTIONS = {
    "--lib", "--bins", "--bin", "--tests", "--test", "--examples", "--example",
    "--benches", "--bench", "--all-targets", "--doc",
}
# nextest/cargo options that take a separate value, so the value is not a
# positional name filter. An unlisted one only makes this skip the bound.
VALUE_OPTIONS = {
    "-E", "--filterset", "--filter-expr", "-P", "--profile", "-j", "--test-threads",
    "-F", "--features", "--target", "--partition", "--retries", "--run-ignored",
    "--message-format", "--message-format-version", "-p", "--package", "--exclude",
    "--cargo-profile", "--manifest-path", "--config", "--target-dir", "--status-level",
    "--final-status-level", "--failure-output", "--success-output", "--color",
    "--archive-file", "--workspace-remap", "--tool-config-file", "--max-fail",
    "--threads", "--build-jobs", "--cargo-message-format", "--hide-progress-bar",
}


@dataclass(frozen=True)
class Targets:
    """What `cargo metadata` lists for the package."""

    lib: str | None
    tests: frozenset[str]
    bins: frozenset[str]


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
    if name == "binary":
        if value in targets.tests:
            return frozenset({f"--test={value}"})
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
        lib, tests, bins = None, set(), set()
        for target in entry.get("targets", []):
            kinds = set(target.get("kind", []))
            if kinds & {"lib", "rlib", "proc-macro", "cdylib", "dylib", "staticlib"}:
                lib = target["name"].replace("-", "_")
            if "test" in kinds:
                tests.add(target["name"])
            if "bin" in kinds:
                bins.add(target["name"])
        return Targets(lib, frozenset(tests), frozenset(bins))
    raise Unbounded(f"cargo metadata lists no package {package}")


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


# A package with at least this many test targets is too big to build whole
# for a filtered run (ah-cli: 475, ah-rest-server: 387, in 2026-11).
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
    if environ.get("AH_ALLOW_FULL_PACKAGE_BUILD") == "1":
        return PASS, [], ""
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
    try:
        filters_of(rest)
    except Unbounded as reason:
        text = str(reason)
        if text.startswith("the caller chose targets") or text == "no filterset" and not _has_name_filter(rest):
            return PASS, [], ""
    targets_of = targets_of or package_targets
    heavy = []
    for package in packages:
        try:
            targets = targets_of(package)
        except (Unbounded, subprocess.SubprocessError, OSError, ValueError):
            continue
        if len(targets.tests) >= HEAVY_TEST_TARGETS:
            heavy.append((package, targets))
    if not heavy:
        return PASS, [], ""
    if len(packages) == 1:
        package, targets = heavy[0]
        try:
            options = target_options(package, rest, targets)
        except Unbounded as reason:
            return REFUSED, [], _refusal(package, len(targets.tests), str(reason))
        new = head + options + arguments
        return NARROWED, new, f"building only {' '.join(options)} of {package} (from the filter)"
    names = ", ".join(f"{p} ({len(t.tests)} test targets)" for p, t in heavy)
    return REFUSED, [], _refusal(names, None, "several packages: give --test/--lib for the ones you need")


def _has_name_filter(arguments: list[str]) -> bool:
    try:
        filters_of(arguments)
    except Unbounded as reason:
        return str(reason).startswith(("name filter", "arguments after"))
    return False


def _refusal(package: str, tests: int | None, reason: str) -> str:
    size = f" ({tests} test targets)" if tests is not None else ""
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
