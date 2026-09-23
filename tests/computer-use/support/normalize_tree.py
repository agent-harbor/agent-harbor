#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Normalize an accessibility tree for entry-point comparison (Computer-Use M3.c).

`e2e_macos_isolated_session_cli_and_mcp_contract_match` fetches the same tree
through `ah desktop tree --json` and through the MCP server's `desktop_get_tree`
tool and requires the two payloads to be identical. "Identical" has to mean
something precise, so the normalization here is deliberately narrow:

* keys are sorted, so a serializer's field order cannot make two equal trees
  compare unequal;
* `bounds` are dropped, because a window that has been activated between the two
  reads moves by a few points and that is not a contract difference;
* everything else -- role, name, states, value, text, actions, path, the child
  order -- is compared verbatim. Dropping any of those would let a real
  disagreement pass.

Volatile fields the Linux comparison strips (`sessionId`, `timestamp`,
`elapsed`) are not emitted by the macOS readers at all and are removed here only
if a future reader starts adding them.

`--perturb` renames the first named node, for the test's own anti-vacuity
control: the comparison must be able to fail.
`--count` prints the number of nodes instead of the tree.
"""

import json
import sys

VOLATILE = ("sessionId", "timestamp", "elapsed", "bounds")


def normalize(node):
    if isinstance(node, list):
        return [normalize(item) for item in node]
    if not isinstance(node, dict):
        return node
    return {
        key: normalize(value)
        for key, value in sorted(node.items())
        if key not in VOLATILE
    }


def count(node):
    if isinstance(node, list):
        return sum(count(item) for item in node)
    if not isinstance(node, dict):
        return 0
    return 1 + sum(count(child) for child in node.get("children", []))


def perturb(node):
    """Rename the first node that has a name. Returns True once it has."""
    if isinstance(node, list):
        return any(perturb(item) for item in node)
    if not isinstance(node, dict):
        return False
    if node.get("name"):
        node["name"] = node["name"] + "-perturbed"
        return True
    for child in node.get("children", []):
        if perturb(child):
            return True
    return False


def main(argv):
    args = [a for a in argv[1:] if not a.startswith("--")]
    flags = {a for a in argv[1:] if a.startswith("--")}
    if len(args) != 1:
        print(f"usage: {argv[0]} [--count|--perturb] <tree.json>", file=sys.stderr)
        return 2
    with open(args[0]) as handle:
        tree = json.load(handle)

    if "--count" in flags:
        print(count(tree))
        return 0

    if "--perturb" in flags and not perturb(tree):
        print("nothing to perturb: the tree has no named node", file=sys.stderr)
        return 1

    json.dump(normalize(tree), sys.stdout, indent=2, sort_keys=True)
    print()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
