#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Rewrite nextest filtersets for crates whose test files were bundled.

When `scripts/bundle_integration_tests.py` turns a crate's `tests/<stem>.rs`
files into modules of a few bundle binaries, a test that ran as
`<pkg>::<stem> <name>` runs as `<pkg>::<bundle> <stem>::<name>`
(specs/Integration-Test-Bundling.md). A filterset written against the old
binaries then selects something else: `binary(<stem>)` names a binary that
no longer exists, and an anchored `test(=<name>)` no longer matches the
longer name. This rewrites each predicate on its own, so that it selects
exactly the tests it selected before:

* `binary(<m>)` stays, minus any bundle binary `<m>` happens to match, and
  for each bundled file whose old binary name `<m>` matched, gains
  `binary_id(=<pkg>::<bundle>) & test(/^<stem>::/)`. It stays only while
  `<m>` still matches a binary of the workspace: nextest refuses a `binary()`
  matcher that matches no binary name, so one that only named bundled files
  is dropped (the workspace's binaries come from `cargo metadata`);
* `test(<m>)` stays for tests outside the bundles, and inside them becomes
  the same matcher applied after the `<stem>::` prefix:
  `(test(<m>) - B) | (test(<m'>) & B)` with B the bundle binaries that hold
  a test the filterset selected (all bundles if that does not prove). It is
  only rewritten in a filterset that can select a bundled test, and only
  when `<m>` could tell the difference (an exact name, an anchored regex,
  or a substring the prefix could complete);
* everything else (`package()`, `kind()`, operators, layout and comments)
  is left as written.

It also evaluates filtersets (the subset of nextest's language
`.config/nextest.toml` uses: https://nexte.st/docs/filtersets/reference/)
over a list of test ids, which is how a rewrite is proved: the old
filterset over the old ids must select exactly what the new one selects over
the new ids.

Usage (as a library; see the functions below):
    rewrite(expression, bundled) -> str
    evaluate(expression, test_id) -> bool
"""

from __future__ import annotations

import fnmatch
import re
from dataclasses import dataclass

# ---------------------------------------------------------------------------
# Test ids and bundled files
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class TestId:
    """One test as nextest sees it."""

    package: str
    binary_id: str  # `<pkg>`, `<pkg>::<test target>`, `<pkg>::bin/<bin>`
    binary_name: str  # the binary's name: the target name (the lib's for unit tests)
    kind: str  # lib, test, bin, proc-macro, bench, example
    name: str  # the test's path inside its binary


@dataclass(frozen=True)
class Bundled:
    """Bundled files: (package, file stem) -> bundle target name."""

    files: dict[tuple[str, str], str]

    @property
    def bundles(self) -> set[tuple[str, str]]:
        return {(package, bundle) for (package, _), bundle in self.files.items()}

    def bundle_regex(self) -> str:
        """A binary_id regex that matches exactly the bundle binaries."""
        return self.regex_of(self.bundles)

    @staticmethod
    def regex_of(bundles: set[tuple[str, str]]) -> str:
        """A binary_id regex that matches exactly the given (package, bundle) binaries."""
        alternatives = "|".join(sorted(regex_escape(f"{package}::{bundle}") for package, bundle in bundles))
        return f"^(?:{alternatives})$"


# ---------------------------------------------------------------------------
# Parsing
# ---------------------------------------------------------------------------


@dataclass
class Atom:
    """A predicate with its matcher, and where it sits in the text."""

    function: str
    matcher: str  # as written, e.g. "=foo", "/^x/", "foo", ""
    start: int
    end: int


@dataclass
class Node:
    operator: str  # "or", "and", "minus", "not", "atom"
    children: list
    atom: Atom | None = None


class ParseError(Exception):
    pass


def _tokens(text: str) -> list[tuple[str, object]]:
    tokens: list[tuple[str, object]] = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if c.isspace():
            i += 1
        elif c in "()":
            tokens.append((c, i))
            i += 1
        elif c in "|+":
            tokens.append(("or", i))
            i += 1
        elif c == "&":
            tokens.append(("and", i))
            i += 1
        elif c == "-":
            tokens.append(("minus", i))
            i += 1
        elif c == "!":
            tokens.append(("not", i))
            i += 1
        elif c.isalpha() or c == "_":
            j = i
            while j < n and (text[j].isalnum() or text[j] == "_"):
                j += 1
            word = text[i:j]
            k = j
            while k < n and text[k].isspace():
                k += 1
            if word in ("or", "and", "not", "minus"):  # never a predicate name
                tokens.append((word, i))
                i = j
                continue
            if k >= n or text[k] != "(":
                raise ParseError(f"unexpected word {word!r} at {i}")
            m = k + 1
            while m < n and text[m].isspace():
                m += 1
            if m < n and text[m] == "/":
                m += 1
                while m < n and text[m] != "/":
                    m += 2 if text[m] == "\\" else 1
                m += 1
            close = text.find(")", m)
            if close < 0:
                raise ParseError("unclosed predicate")
            matcher = text[k + 1:close].strip()
            tokens.append(("atom", Atom(word, matcher, i, close + 1)))
            i = close + 1
        else:
            raise ParseError(f"unexpected character {c!r} at {i}")
    return tokens


def parse(text: str) -> Node:
    """The filterset's syntax tree. Precedence (nextest's): `not` binds
    tightest, then `and` and `-` (left to right), then `or`."""
    tokens = _tokens(text)
    position = 0

    def peek():
        return tokens[position][0] if position < len(tokens) else None

    def take():
        nonlocal position
        position += 1
        return tokens[position - 1]

    def unary() -> Node:
        kind = peek()
        if kind == "not":
            take()
            return Node("not", [unary()])
        if kind == "(":
            take()
            inner = union()
            if peek() != ")":
                raise ParseError("unbalanced parentheses")
            take()
            return inner
        if kind == "atom":
            return Node("atom", [], take()[1])
        raise ParseError(f"unexpected {kind}")

    def intersection() -> Node:
        left = unary()
        while peek() in ("and", "minus"):
            operator = take()[0]
            left = Node(operator, [left, unary()])
        return left

    def union() -> Node:
        left = intersection()
        while peek() == "or":
            take()
            left = Node("or", [left, intersection()])
        return left

    tree = union()
    if position != len(tokens):
        raise ParseError("trailing tokens")
    return tree


def atoms(node: Node) -> list[Atom]:
    if node.operator == "atom":
        return [node.atom]
    return [a for child in node.children for a in atoms(child)]


# ---------------------------------------------------------------------------
# Evaluation
# ---------------------------------------------------------------------------

DEFAULT_MATCHER = {"test": "contains", "package": "glob", "binary": "glob", "binary_id": "glob", "kind": "equal"}


def regex_escape(text: str) -> str:
    """`text` as a literal in a regex both Rust's regex crate and Python
    read the same way: only the metacharacters are escaped (re.escape would
    also escape `-`, which older regex crates refuse outside a class)."""
    return re.sub(r"([\\.^$|?*+()\[\]{}])", r"\\\1", text)


def _rust_regex(pattern: str) -> re.Pattern[str]:
    # The regexes in use are in the common subset of Rust's and Python's
    # syntax; a pattern outside it raises here rather than evaluating wrong.
    return re.compile(pattern)


def matches(function: str, matcher: str, value: str) -> bool:
    """One matcher against one string, with nextest's default per predicate."""
    if matcher.startswith("="):
        return value == matcher[1:]
    if matcher.startswith("~"):
        return matcher[1:] in value
    if matcher.startswith("#"):
        return fnmatch.fnmatchcase(value, matcher[1:])
    if matcher.startswith("/") and matcher.endswith("/") and len(matcher) >= 2:
        return _rust_regex(matcher[1:-1]).search(value) is not None
    default = DEFAULT_MATCHER[function]
    if default == "contains":
        return matcher in value
    if default == "equal":
        return value == matcher
    return fnmatch.fnmatchcase(value, matcher)


def evaluate_tree(node: Node, test: TestId) -> bool:
    if node.operator == "or":
        return evaluate_tree(node.children[0], test) or evaluate_tree(node.children[1], test)
    if node.operator == "and":
        return evaluate_tree(node.children[0], test) and evaluate_tree(node.children[1], test)
    if node.operator == "minus":
        return evaluate_tree(node.children[0], test) and not evaluate_tree(node.children[1], test)
    if node.operator == "not":
        return not evaluate_tree(node.children[0], test)
    atom = node.atom
    function, matcher = atom.function, atom.matcher
    if function == "all":
        return True
    if function == "none":
        return False
    value = {
        "test": test.name,
        "package": test.package,
        "binary": test.binary_name,
        "binary_id": test.binary_id,
        "kind": test.kind,
    }.get(function)
    if value is None:
        raise ParseError(f"{function}() is not supported by this evaluator")
    return matches(function, matcher, value)


def evaluate(expression: str, test: TestId) -> bool:
    return evaluate_tree(parse(expression), test)


# ---------------------------------------------------------------------------
# Rewriting
# ---------------------------------------------------------------------------


def _shifted_test_matcher(matcher: str) -> str | None:
    """The regex matcher that selects `<stem>::<name>` exactly when `matcher`
    selects `<name>`; None when the matcher cannot be shifted mechanically."""
    stem = r"^\w+::"
    if matcher.startswith("="):
        return f"/{stem}{regex_escape(matcher[1:])}$/"
    if matcher.startswith("/") and matcher.endswith("/"):
        body = matcher[1:-1]
        if body.startswith("^"):
            rest = body[1:]
            # A `^` elsewhere outside a class, or a top-level `|`, would
            # make the shift inexact.
            if _outside_classes(rest, "^") or _top_level_alternation(rest):
                return None
            return f"/{stem}(?:{rest})/"
        if _outside_classes(body, "^"):
            return None
        return f"/{stem}.*(?:{body})/"
    if matcher.startswith("#"):
        return None
    contains = matcher[1:] if matcher.startswith("~") else matcher
    return f"/{stem}.*{regex_escape(contains)}/"


def _outside_classes(regex: str, char: str) -> bool:
    depth, i = 0, 0
    while i < len(regex):
        c = regex[i]
        if c == "\\":
            i += 2
            continue
        if c == "[":
            depth += 1
        elif c == "]" and depth:
            depth -= 1
        elif c == char and not depth:
            return True
        i += 1
    return False


def _top_level_alternation(regex: str) -> bool:
    parens, classes, i = 0, 0, 0
    while i < len(regex):
        c = regex[i]
        if c == "\\":
            i += 2
            continue
        if c == "[":
            classes += 1
        elif c == "]" and classes:
            classes -= 1
        elif not classes and c == "(":
            parens += 1
        elif not classes and c == ")":
            parens -= 1
        elif not classes and c == "|" and parens == 0:
            return True
        i += 1
    return False


class Unrewritable(Exception):
    pass


def rewrite(
    expression: str,
    bundled: Bundled,
    rewrite_tests: bool,
    binaries: set[str] | None = None,
    test_bundles: set[tuple[str, str]] | None = None,
) -> str:
    """`expression` with its binary() predicates (and, when `rewrite_tests`,
    its test() predicates) rewritten for the bundled files; unchanged text
    elsewhere. Raises Unrewritable for a matcher it cannot shift exactly.

    `binaries`: the binary names of the whole workspace after bundling (the
    bundles included). When given, a `binary()` predicate is kept only if
    its matcher still matches one of them; otherwise it is always kept.
    `test_bundles`: the bundles a shifted `test()` matcher is applied in
    (default: every bundle)."""
    tree = parse(expression)
    bundles_re = bundled.bundle_regex()
    in_bundle = f"binary_id(/{bundles_re}/)"
    in_test_bundles = in_bundle
    if test_bundles:
        in_test_bundles = f"binary_id(/{Bundled.regex_of(test_bundles)}/)"
    replacements: list[tuple[int, int, str]] = []
    for atom in atoms(tree):
        if atom.function == "binary":
            matched = sorted(
                (package, stem, bundle)
                for (package, stem), bundle in bundled.files.items()
                if matches("binary", atom.matcher, stem)
            )
            hits_bundle = any(matches("binary", atom.matcher, bundle) for _, bundle in bundled.bundles)
            if not matched and not hits_bundle:
                continue
            original = expression[atom.start:atom.end]
            bundle_names = {bundle for _, bundle in bundled.bundles}
            still_matches = binaries is None or any(
                matches("binary", atom.matcher, name) for name in binaries - bundle_names
            )
            terms = []
            if still_matches:
                terms.append(f"({original} - {in_bundle})" if hits_bundle else original)
            by_bundle: dict[tuple[str, str], list[str]] = {}
            for package, stem, bundle in matched:
                by_bundle.setdefault((package, bundle), []).append(stem)
            for (package, bundle), stems in sorted(by_bundle.items()):
                modules = stems[0] if len(stems) == 1 else "(?:" + "|".join(stems) + ")"
                terms.append(f"(binary_id(={package}::{bundle}) & test(/^{modules}::/))")
            replacement = "(" + " | ".join(terms) + ")" if len(terms) > 1 else terms[0] if terms else "none()"
            replacements.append((atom.start, atom.end, replacement))
        elif atom.function == "binary_id":
            m = atom.matcher.lstrip("=")
            if "::" in m and not atom.matcher.startswith("/"):
                package, _, stem = m.partition("::")
                if (package, stem) in bundled.files:
                    bundle = bundled.files[(package, stem)]
                    replacements.append(
                        (atom.start, atom.end, f"(binary_id(={package}::{bundle}) & test(/^{stem}::/))")
                    )
            elif atom.matcher.startswith("/") or any(c in atom.matcher for c in "*?["):
                raise Unrewritable(f"binary_id matcher {atom.matcher!r}")
        elif atom.function == "test" and rewrite_tests:
            shifted = _shifted_test_matcher(atom.matcher)
            if shifted is None:
                raise Unrewritable(f"test matcher {atom.matcher!r}")
            original = expression[atom.start:atom.end]
            replacements.append(
                (atom.start, atom.end, f"(({original} - {in_test_bundles}) | (test({shifted}) & {in_test_bundles}))")
            )
    for start, end, text in sorted(replacements, reverse=True):
        expression = expression[:start] + text + expression[end:]
    return expression


# ---------------------------------------------------------------------------
# Migrating a configuration file
# ---------------------------------------------------------------------------

BUNDLED_MODULE = re.compile(r'#\[path\s*=\s*"(\w+)\.rs"\]\s*mod\s+(\w+)\s*;')
# `filter = '...'`, `default-filter = "..."` and the multi-line '''...''' form.
FILTER_VALUE = re.compile(r"""^(\s*(?:default-)?filter\s*=\s*)('''(.*?)'''|'([^'\n]*)'|"([^"\n]*)")""", re.M | re.S)


def load_list(path: str) -> tuple[list[TestId], Bundled]:
    """The test ids of a `cargo nextest list --message-format json` run, and
    the bundled files of the bundles it lists (read from their roots)."""
    import json
    import pathlib

    listing = json.loads(pathlib.Path(path).read_text())
    ids: list[TestId] = []
    files: dict[tuple[str, str], str] = {}
    for binary_id, suite in listing["rust-suites"].items():
        package, name, kind = suite["package-name"], suite["binary-name"], suite["kind"]
        for test in suite["testcases"]:
            ids.append(TestId(package, binary_id, name, kind, test))
        if kind == "test":
            root = pathlib.Path(suite["cwd"]) / "tests" / f"{name}.rs"
            try:
                source = root.read_text()
            except OSError:
                continue
            for stem, module in BUNDLED_MODULE.findall(source):
                if stem == module:
                    files[(package, stem)] = name
    return ids, Bundled(files)


def workspace_binaries(metadata_json: str) -> set[str]:
    """The names nextest gives the test binaries of a workspace, from its
    `cargo metadata` (https://doc.rust-lang.org/cargo/commands/cargo-metadata.html):
    a library's unit tests are named after the library with `-` as `_`,
    every other target by its name."""
    import json

    names = set()
    for package in json.loads(metadata_json)["packages"]:
        for target in package["targets"]:
            kinds = set(target["kind"])
            if kinds & {"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"}:
                names.add(target["name"].replace("-", "_"))
            if kinds & {"bin", "test", "bench", "example"}:
                names.add(target["name"])
    return names


def unbundled(ids: list[TestId], bundled: Bundled) -> dict[TestId, TestId]:
    """Each bundled test's id as it was before bundling, keyed by its id now."""
    bundles = bundled.bundles
    old: dict[TestId, TestId] = {}
    for test in ids:
        if test.kind == "test" and (test.package, test.binary_name) in bundles and "::" in test.name:
            stem, name = test.name.split("::", 1)
            if bundled.files.get((test.package, stem)) == test.binary_name:
                old[test] = TestId(test.package, f"{test.package}::{stem}", stem, "test", name)
    return old


def same_selection(old: str, new: str, ids: list[TestId], before: dict[TestId, TestId]) -> list[str]:
    """The tests the two filtersets disagree on (old over the old ids, new
    over the current ones), as readable lines; empty when they agree."""
    old_tree, new_tree = parse(old), parse(new)
    differences = []
    for test in ids:
        was = evaluate_tree(old_tree, before.get(test, test))
        now = evaluate_tree(new_tree, test)
        if was != now:
            differences.append(f"{'lost' if was else 'gained'}: {test.binary_id} {test.name}")
    return differences


def selected_bundles(expression: str, ids: list[TestId], before: dict[TestId, TestId]) -> set[tuple[str, str]]:
    """The bundles holding a test that `expression` selected before bundling."""
    tree = parse(expression)
    return {
        (test.package, test.binary_name)
        for test, old in before.items()
        if evaluate_tree(tree, old)
    }


def migrate(
    text: str, ids: list[TestId], bundled: Bundled, binaries: set[str] | None = None
) -> tuple[str, list[str]]:
    """`text` (a nextest configuration) with each filterset that needs it
    rewritten, and a report line per filterset that changed or could not be
    rewritten exactly. `binaries`: see `rewrite`."""
    before = unbundled(ids, bundled)
    report: list[str] = []
    pieces: list[tuple[int, int, str]] = []
    for match in FILTER_VALUE.finditer(text):
        expression = next(g for g in match.group(3, 4, 5) if g is not None)
        start = match.start(3) if match.group(3) is not None else match.start(4) if match.group(4) is not None else match.start(5)
        line = text.count("\n", 0, match.start()) + 1
        chosen = None
        narrow = selected_bundles(expression, ids, before)
        # Smallest first: binary() only; then test() shifted in the bundles
        # the filterset selected from; then in every bundle.
        attempts = [(False, None), (True, narrow or None), (True, None)]
        for rewrite_tests, test_bundles in attempts:
            try:
                candidate = rewrite(expression, bundled, rewrite_tests, binaries, test_bundles)
            except Unrewritable as reason:
                report.append(f"line {line}: cannot rewrite exactly ({reason}); fix by hand")
                break
            if not same_selection(expression, candidate, ids, before):
                chosen = candidate
                break
        if chosen is None:
            if not any("cannot rewrite" in r and r.startswith(f"line {line}:") for r in report):
                report.append(f"line {line}: no rewrite selects the same tests; fix by hand")
            continue
        if chosen != expression:
            if "'" in chosen and match.group(4) is not None:
                raise Unrewritable(f"line {line}: a rewrite needs a quote the string cannot hold")
            pieces.append((start, start + len(expression), chosen))
            report.append(f"line {line}: rewritten")
    for start, end, new in sorted(pieces, reverse=True):
        text = text[:start] + new + text[end:]
    return text, report


def main(argv: list[str]) -> int:
    import argparse
    import pathlib

    parser = argparse.ArgumentParser(description="Rewrite a nextest configuration's filtersets for bundled tests.")
    parser.add_argument("config", type=pathlib.Path, help="the nextest configuration to rewrite in place")
    parser.add_argument("--list", required=True, help="`cargo nextest list --message-format json` of the bundled packages")
    parser.add_argument(
        "--metadata",
        help="`cargo metadata --no-deps --format-version 1` of the bundled workspace "
        "(default: run it in the workspace that holds the configuration)",
    )
    parser.add_argument("--check", action="store_true", help="report only; exit 1 if anything would change")
    args = parser.parse_args(argv)
    ids, bundled = load_list(args.list)
    if args.metadata:
        metadata = pathlib.Path(args.metadata).read_text()
    else:
        import subprocess

        root = args.config.resolve().parent.parent
        metadata = subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--manifest-path", str(root / "Cargo.toml")],
            check=True, capture_output=True, text=True,
        ).stdout
    text = args.config.read_text()
    new, report = migrate(text, ids, bundled, workspace_binaries(metadata))
    for line in report:
        print(f"{args.config}: {line}")
    if args.check:
        return 1 if new != text or any("by hand" in r for r in report) else 0
    args.config.write_text(new)
    return 1 if any("by hand" in r for r in report) else 0


if __name__ == "__main__":
    import sys

    sys.exit(main(sys.argv[1:]))
