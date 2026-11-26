#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Every workflow runs metacraft-github-actions at a reviewed commit.

`metacraft-labs/metacraft-github-actions` is our own action repository, and
its `dev` branch moves several times a day. A step that names `@dev` runs
whatever landed there last, unreviewed by this repository, so a change to
`setup-dev-env` can alter a release build between two runs of the same tag.
The operator asked for `setup-dev-env@dev` to be pinned to a reviewed commit
(bpp-answers-2026-11-25.md, Part 6, 2026-11-25: "Pin setup-dev-env@dev to a
reviewed commit as hygiene"); `setup-reprobuild` was already pinned.

This contract checks every workflow file:

* each `uses: metacraft-labs/metacraft-github-actions/<action>@<ref>` names a
  full 40-hex commit SHA, never a branch or tag;
* each `setup-dev-env` use says, in a comment on the same line, which ref the
  commit was taken from (`# dev, <date>`), so the next bump knows where to
  look;
* all `setup-dev-env` uses name the same commit, so the Windows jobs of CI
  and of a release run the same action.

`mutation_suite` applies each regression to the real workflow text and
requires the contract to reject it.
"""

from __future__ import annotations

from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_DIR = ROOT / ".github" / "workflows"

REPOSITORY = "metacraft-labs/metacraft-github-actions/"
USES = re.compile(
    r"^\s*(?:-\s+)?uses:\s*metacraft-labs/metacraft-github-actions/"
    r"(?P<action>[A-Za-z0-9_./-]+)@(?P<ref>[^\s#]+)\s*(?:#\s*(?P<comment>.*))?$"
)
SHA = re.compile(r"[0-9a-f]{40}")
# `# dev, 2026-11-24 ...`: the branch the commit was read from, then a date.
SOURCE_COMMENT = re.compile(r"^(?P<branch>[A-Za-z0-9_./-]+),\s*\d{4}-\d{2}-\d{2}\b")


class ContractError(Exception):
    """A workflow violates the contract."""


def validate(workflows: dict[str, str]) -> int:
    """Check every use of the repository's actions; return how many there are."""
    seen = 0
    dev_env_shas: dict[str, list[str]] = {}
    for name, text in sorted(workflows.items()):
        for number, line in enumerate(text.splitlines(), start=1):
            if REPOSITORY not in line or "uses:" not in line:
                continue
            where = f"{name}:{number}"
            match = USES.match(line)
            if match is None:
                raise ContractError(f"{where}: cannot read the action reference: {line.strip()}")
            seen += 1
            action, ref = match["action"], match["ref"]
            if not SHA.fullmatch(ref):
                raise ContractError(
                    f"{where}: {action}@{ref} is not pinned to a commit; name a full commit SHA"
                )
            if action == "setup-dev-env":
                comment = (match["comment"] or "").strip()
                if not SOURCE_COMMENT.match(comment):
                    raise ContractError(
                        f"{where}: setup-dev-env@{ref} needs a comment naming the ref it was "
                        f"taken from and when (`# dev, YYYY-MM-DD ...`), got {comment!r}"
                    )
                dev_env_shas.setdefault(ref, []).append(where)
    if len(dev_env_shas) > 1:
        detail = "; ".join(f"{sha[:12]} at {', '.join(places)}" for sha, places in dev_env_shas.items())
        raise ContractError(f"setup-dev-env is pinned to different commits: {detail}")
    if not dev_env_shas:
        raise ContractError("no workflow uses setup-dev-env; the contract has nothing to check")
    return seen


def mutation_suite(workflows: dict[str, str]) -> int:
    """Each regression applied to the real text must be refused."""
    target = next(
        name for name, text in sorted(workflows.items()) if f"{REPOSITORY}setup-dev-env@" in text
    )
    text = workflows[target]
    pinned = re.search(r"setup-dev-env@([0-9a-f]{40})", text)
    assert pinned is not None
    sha = pinned[1]
    mutations = {
        "a branch ref": text.replace(f"setup-dev-env@{sha}", "setup-dev-env@dev", 1),
        "a short SHA": text.replace(f"setup-dev-env@{sha}", f"setup-dev-env@{sha[:12]}", 1),
        "no source comment": re.sub(
            rf"(setup-dev-env@{sha})\s*#[^\n]*", r"\1", text, count=1
        ),
        "a comment without a date": re.sub(
            rf"(setup-dev-env@{sha})\s*#[^\n]*", r"\1 # dev", text, count=1
        ),
        "two different commits": text.replace(
            f"setup-dev-env@{sha}", f"setup-dev-env@{'0' * 40}", 1
        ),
        "an unpinned sibling action": text.replace(
            f"{REPOSITORY}setup-reprobuild@", f"{REPOSITORY}setup-reprobuild@dev #", 1
        ),
    }
    refused = 0
    for label, mutated in mutations.items():
        if mutated == text:
            raise AssertionError(f"mutation {label!r} did not change {target}")
        trial = dict(workflows)
        trial[target] = mutated
        if label == "two different commits" and sum(
            t.count(f"{REPOSITORY}setup-dev-env@") for t in trial.values()
        ) < 2:
            # One use only: a different commit is not a regression.
            continue
        try:
            validate(trial)
        except ContractError:
            refused += 1
            continue
        raise AssertionError(f"the contract accepted {label} in {target}")
    return refused


def main() -> int:
    workflows = {
        path.name: path.read_text(encoding="utf-8")
        for path in sorted(WORKFLOW_DIR.glob("*.yml"))
    }
    try:
        seen = validate(workflows)
    except ContractError as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    refused = mutation_suite(workflows)
    print(f"ok: {seen} metacraft-github-actions uses pinned to commits; {refused} mutations refused")
    return 0


if __name__ == "__main__":
    sys.exit(main())
