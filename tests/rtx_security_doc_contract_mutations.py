#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Prove tests/rtx_security_doc_contract.py by reverting the amendment.

Each mutation below reverts one hunk of the 2026-12-10 security amendment of
``specs/Remote-Test-Execution.md`` (RTX), or of the FES-M7 to FES-M10
acceptance criteria that depend on it, back to the text it replaced: the old
default comes back, or the new requirement disappears. The harness copies the
two documents into a scratch tree, applies one mutation, and requires the
contract to fail on exactly that tree, with a message that names the finding the
hunk answers (#132, #133, or the threat rows). The unmutated copy must pass
first, so a rejection is attributable to the mutation and not to the copy. A
hunk that answers both findings is reverted one half at a time, so that each
finding's half is shown to be pinned on its own.

``revert-all`` then applies every hunk at once, the cosmetic ones included (the
dates, the status note, the requirement notes, the decision-range references,
the table cells and rows the contract does not pin), and each split hunk whole
rather than by halves. The contract must fail on it, and every retired phrase
the contract looks for must be back in the reverted documents: the phrases are
the old default text, not text the contract invented. ``--write-reverted DIR``
leaves that reverted tree in DIR, so it can be compared with the revision the
amendment was written on.

Run by tests/rtx-security-doc-contract-test after the contract itself.
``python3 tests/rtx_security_doc_contract_mutations.py --only <name>`` runs one
mutation and prints the contract's message; ``--list`` names them all.
"""

from __future__ import annotations

import argparse
import shutil
import sys
import tempfile
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rtx_security_doc_contract as contract  # noqa: E402


SPEC = contract.SPEC
MILESTONES = contract.MILESTONES


class HarnessError(RuntimeError):
    """A mutation no longer applies: the amended text it reverts has changed."""


Edit = Callable[[str], str]


def replace(old: str, new: str) -> Edit:
    """Replace ``old``, which must occur exactly once, by ``new``."""

    def edit(text: str) -> str:
        count = text.count(old)
        if count != 1:
            raise HarnessError(f"expected exactly one occurrence, found {count}:\n{old!r}")
        return text.replace(old, new)

    return edit


def drop_section(heading: str) -> Edit:
    """Remove a Markdown section: its heading line up to the next heading of
    the same or a higher level (the blank line before that heading included)."""

    def edit(text: str) -> str:
        lines = text.splitlines(keepends=True)
        try:
            start, end = contract.section_bounds(lines, heading)
        except contract.ContractError as error:
            raise HarnessError(str(error)) from None
        return "".join(lines[:start] + lines[end:])

    return edit


def replace_lines(prefixes: tuple[str, ...], replacement: str) -> Edit:
    """Replace the run of consecutive lines starting with ``prefixes`` (the
    first must open exactly one line) by ``replacement``."""

    def edit(text: str) -> str:
        lines = text.splitlines(keepends=True)
        starts = [i for i, line in enumerate(lines) if line.startswith(prefixes[0])]
        if len(starts) != 1:
            raise HarnessError(f"expected exactly one line opening {prefixes[0]!r}, found {len(starts)}")
        start = starts[0]
        for offset, prefix in enumerate(prefixes):
            if start + offset >= len(lines) or not lines[start + offset].startswith(prefix):
                raise HarnessError(f"line {start + offset + 1} does not open with {prefix!r}")
        return "".join(lines[:start]) + replacement + "".join(lines[start + len(prefixes):])

    return edit


def drop_lines(first: str, last: str) -> Edit:
    """Remove the lines from the one opening with ``first`` through the one
    opening with ``last``; each must open exactly one line."""

    def edit(text: str) -> str:
        lines = text.splitlines(keepends=True)
        firsts = [i for i, line in enumerate(lines) if line.startswith(first)]
        lasts = [i for i, line in enumerate(lines) if line.startswith(last)]
        if len(firsts) != 1 or len(lasts) != 1 or lasts[0] < firsts[0]:
            raise HarnessError(f"expected one run from {first!r} to {last!r}")
        return "".join(lines[:firsts[0]] + lines[lasts[0] + 1:])

    return edit


def chain(*edits: Edit) -> Edit:
    """Apply ``edits`` in order: one hunk that spans several places."""

    def edit(text: str) -> str:
        for step in edits:
            text = step(text)
        return text

    return edit


def table_cell(amended: str, original: str, width: int) -> Edit:
    """Put a table cell's ``original`` text back in place of its ``amended``
    text, both padded to the column ``width`` that the table keeps, so the
    revert leaves the table aligned as it was."""
    if max(len(amended), len(original)) > width:
        raise HarnessError(f"a cell is wider than its column ({width}): {amended!r} / {original!r}")
    return replace(f" {amended.ljust(width)} |", f" {original.ljust(width)} |")


@dataclass(frozen=True)
class Mutation:
    name: str
    file: str
    edit: Edit
    # The token the contract's message must carry, so a rejection is
    # attributable to this hunk. `None` marks a hunk applied only by
    # `revert-all`: a cosmetic one the contract does not pin, or a split hunk
    # applied whole.
    expect: str | None
    # Whether `revert-all` applies it: false for the halves of a split hunk,
    # which run alone, since `revert-all` applies that hunk whole.
    in_revert_all: bool = True


# In document order, so that `revert-all` applies them top to bottom.
MUTATIONS: tuple[Mutation, ...] = (
    # ---------------------------------------------------------------- RTX --
    Mutation(
        "spec-date",
        SPEC,
        replace("last_updated: 2026-12-10\n", "last_updated: 2026-11-03\n"),
        None,
    ),
    Mutation(
        "spec-status-note",
        SPEC,
        replace(
            "> [Open decisions](#open-decisions). The security amendments of 2026-12-10\n"
            "> (☐ Proposed) require an isolating [backend profile](#backend-profile) and a\n"
            "> pinned [verification store](#verification-store) for reuse; see\n"
            "> [Threats](#threats).\n",
            "> [Open decisions](#open-decisions).\n",
        ),
        None,
    ),
    Mutation(
        "spec-areq2-note",
        SPEC,
        replace(
            "run on macOS and Windows from one request, and the results show per platform.\n"
            "Since 2026-12-10 (☐ Proposed) a platform is offered only where a backend's\n"
            "[profile](#backend-profile) there isolates, so this is observed on macOS and\n"
            "Windows only once one does (decision D8).\n",
            "run on macOS and Windows from one request, and the results show per platform.\n",
        ),
        None,
    ),
    Mutation(
        "spec-areq3-note",
        SPEC,
        replace(
            "results shown. Since 2026-12-10 (☐ Proposed) that holds on a platform both\n"
            "backends serve with an isolating [profile](#backend-profile); Reprobuild has\n"
            "none yet ([Lease profile](#lease-profile), decision D8).\n",
            "results shown.\n",
        ),
        None,
    ),
    Mutation(
        "spec-rest-test-platforms",
        SPEC,
        table_cell(
            "Platforms currently offered, each with the backends that serve it: their profile, "
            "runners, recording and reuse.",
            "Platforms currently offered, each with the backends and runners that can serve it and "
            "whether they can record.",
            117,
        ),
        None,
    ),
    Mutation(
        "revert-133-request-default",
        SPEC,
        replace(
            '"reuse": "certified", // "certified" | "never" (see Reuse: no pinned store, no reuse)\n',
            '"reuse": "certified", // "certified" | "never" (see Reuse)\n',
        ),
        "#133",
    ),
    Mutation(
        "spec-events-diagnostic",
        SPEC,
        table_cell(
            "a runner, backend or Agent Harbor message not tied to one test",
            "a runner or backend message not tied to one test",
            78,
        ),
        None,
    ),
    Mutation(
        "spec-capabilities-profile",
        SPEC,
        replace("// features, profile, runners, can_record", "// features, runners, can_record"),
        None,
    ),
    Mutation(
        "revert-133-certificates-op",
        SPEC,
        replace(
            "    /// Certificates this backend holds for these tests at this source; Agent Harbor"
            " verifies them (Reuse).\n"
            "    async fn certificates(&self, src: &ResolvedSource, platform: &Platform, tests:"
            " &[TestId]) -> Result<Vec<TestCertificate>>;\n",
            "",
        ),
        "#133",
    ),
    Mutation(
        "revert-133-run-reuses-nothing",
        SPEC,
        replace(
            "    /// It runs every test it is given: a backend never reuses by itself (Reuse).\n",
            "",
        ),
        "#133",
    ),
    Mutation(
        "revert-132-selection",
        SPEC,
        replace(
            "capabilities cover the platform with an isolating\n"
            "[backend profile](#backend-profile), the runners of the selected tests and the\n"
            "record mode. Neither that order nor a request's `backend` places a run where the\n"
            "profile does not isolate: a request whose `backend` cannot serve a platform with\n"
            "an isolating profile is refused for that platform with `409`, as a platform no\n"
            "backend can serve is (☐ Proposed 2026-12-10). Selection is recorded on the\n"
            "platform run and shown, so the user can see which backend ran what.\n",
            "capabilities cover the platform, the runners of the selected tests and the record\n"
            "mode. Selection is recorded on the platform run and shown, so the user can see\n"
            "which backend ran what.\n",
        ),
        "#132",
    ),
    Mutation(
        "revert-132-obligation-1",
        SPEC,
        replace(
            "1. Runs execute in a sandbox with no credentials of the user or the session,\n"
            "   from which the code under test reaches no key or credential of the worker\n"
            "   that runs it either: that code was written by an agent\n"
            "   ([Sandbox-Profiles.md](Sandbox-Profiles.md), [Backend profile](#backend-profile);\n"
            "   ☐ Proposed 2026-12-10 for the worker's keys).\n",
            "1. Runs execute in a sandbox with no credentials of the user or the session: the\n"
            "   code under test was written by an agent ([Sandbox-Profiles.md](Sandbox-Profiles.md)).\n",
        ),
        "#132",
    ),
    Mutation("revert-132-backend-profile", SPEC, drop_section("### Backend profile"), "#132"),
    # The Reprobuild backend's paragraph answers both findings: its #132 half
    # (the lease profile) and its #133 half (Agent Harbor's verification) are
    # reverted alone, and `revert-all` reverts the paragraph whole.
    Mutation(
        "revert-132-reprobuild-backend",
        SPEC,
        chain(
            replace(
                "worker, in a lease of an isolating trust profile ([Lease profile](#lease-profile)),\n"
                "and emits the [Events](#events) schema.",
                "worker and emits the [Events](#events) schema.",
            ),
            replace(
                "selection by id, per-test events, recording, and a goal that requires an\n"
                "isolating lease profile and reports the profile of the worker that ran it, in\n"
                "its events and in its certificates.\n",
                "selection by id, per-test events and recording.\n",
            ),
        ),
        "#132",
        in_revert_all=False,
    ),
    Mutation(
        "revert-133-reprobuild-backend",
        SPEC,
        replace(
            "let Agent Harbor answer a test as\n"
            "already passed on a platform without running it, once the certificate verifies\n"
            "against the [verification store](#verification-store) ([Reuse](#reuse)).",
            "let it answer a test as already passed\non a platform without running it ([Reuse](#reuse)).",
        ),
        "#133",
        in_revert_all=False,
    ),
    Mutation(
        "reprobuild-backend-paragraph",
        SPEC,
        replace(
            "worker, in a lease of an isolating trust profile ([Lease profile](#lease-profile)),\n"
            "and emits the [Events](#events) schema. Reprobuild's **per-platform test\n"
            "certificates**, bound to the tested tree, let Agent Harbor answer a test as\n"
            "already passed on a platform without running it, once the certificate verifies\n"
            "against the [verification store](#verification-store) ([Reuse](#reuse)). Needed\n"
            "beyond today in Reprobuild: the remote goal driver (`repro test --on`), test\n"
            "selection by id, per-test events, recording, and a goal that requires an\n"
            "isolating lease profile and reports the profile of the worker that ran it, in\n"
            "its events and in its certificates.\n",
            "worker and emits the [Events](#events) schema. Reprobuild's **per-platform test\n"
            "certificates**, bound to the tested tree, let it answer a test as already passed\n"
            "on a platform without running it ([Reuse](#reuse)). Needed beyond today in\n"
            "Reprobuild: the remote goal driver (`repro test --on`), test selection by id,\n"
            "per-test events and recording.\n",
        ),
        None,
    ),
    Mutation("revert-132-lease-profile", SPEC, drop_section("#### Lease profile"), "#132"),
    Mutation(
        "revert-133-reuse",
        SPEC,
        replace(
            "to its inputs as `reprobuild-specs/Test-Certificates.md` defines) is reported\n"
            "`passed` with `reused: true` and the certificate's reference, and is not run,\n"
            "but only once Agent Harbor has verified the certificate against the\n"
            "[verification store](#verification-store); with no such store, nothing is\n"
            "reused. A recorded request never reuses: a certificate has no trace.\n"
            '`reuse: "never"` always runs.\n',
            "to its inputs as `reprobuild-specs/Test-Certificates.md` defines; the backend\n"
            "verifies it before it reports reuse) is reported\n"
            "`passed` with `reused: true` and the certificate's reference, and is not run. A\n"
            'recorded request never reuses: a certificate has no trace. `reuse: "never"`\n'
            "always runs.\n",
        ),
        "#133",
    ),
    Mutation("revert-133-verification-store", SPEC, drop_section("### Verification store"), "#133"),
    Mutation("revert-threat-rows", SPEC, drop_section("## Threats"), "Threats"),
    Mutation(
        "spec-current-state-rows",
        SPEC,
        drop_lines(
            "| Isolating Reprobuild lease profile",
            "| Pinned verification store (`certificate-store`)",
        ),
        None,
    ),
    Mutation("spec-open-decisions-rows", SPEC, drop_lines("| D6 ", "| D9 "), None),
    # ------------------------------------------- FES-M0 and FES-M7 to FES-M10 --
    Mutation(
        "milestones-next-steps",
        MILESTONES,
        replace("settle RTX D1-D9 and the trace-URL", "settle RTX D1-D5 and the trace-URL"),
        None,
    ),
    Mutation(
        "milestones-fes-m0",
        MILESTONES,
        replace(
            "and settle its Open Decisions D1-D9 with the operator (D6 to D9 came with its "
            "2026-12-10 security amendments).",
            "and settle its Open Decisions D1-D5 with the operator.",
        ),
        None,
    ),
    Mutation(
        "revert-132-fes-m7-probe",
        MILESTONES,
        drop_lines(
            f"    - test_name: {contract.PROBE_TEST}",
            "      falsifying_mutation: Running the job outside its sandbox",
        ),
        "#132",
    ),
    Mutation(
        "revert-132-fes-m8-probe",
        MILESTONES,
        drop_lines("    - [ ] =os.macos= is offered only once", "    - [ ] =os.macos= is offered only once"),
        "#132",
    ),
    Mutation(
        "revert-132-fes-m9-probe",
        MILESTONES,
        drop_lines("    - [ ] =os.windows= is offered only once", "    - [ ] =os.windows= is offered only once"),
        "#132",
    ),
    Mutation(
        "revert-fes-m10-deliverables",
        MILESTONES,
        replace_lines(
            (
                "    - [ ] Leases of an isolating profile only (RTX § Lease profile",
                "    - [ ] =reuse: certified= answers from a Reprobuild test certificate",
                "    - [ ] With both backends configured, selection follows the configured order among",
            ),
            "    - [ ] =reuse: certified= answers from Reprobuild test certificates without running;"
            " recorded runs are never reused.\n"
            "    - [ ] With both backends configured, selection follows the configured order.\n",
        ),
        "#133",
    ),
    Mutation(
        "revert-fes-m10-reuse-verification",
        MILESTONES,
        replace_lines(
            (
                "      description: A test run through the Reprobuild backend streams per-test"
                " events; with a pinned verification store",
            ),
            "      description: A test run through the Reprobuild backend streams per-test events;"
            " a second identical run with reuse certified completes from certificates without"
            " executing.\n",
        ),
        "#133",
    ),
    Mutation(
        "revert-fes-m10-new-verifications",
        MILESTONES,
        drop_lines(
            "    - test_name: test_reprobuild_backend_reuses_nothing_without_a_pinned_store",
            "      falsifying_mutation: Accepting a trusted worker",
        ),
        "#133",
    ),
    Mutation(
        "milestones-modules",
        MILESTONES,
        replace_lines(
            ("    - reprobuild-specs =spec/Distributed-Execution.md= and",),
            "    - reprobuild-specs =spec/Distributed-Execution.md=; the RTR-M1 event format.\n",
        ),
        None,
    ),
)


def copy_tree(source: Path, target: Path) -> None:
    for relative in (SPEC, MILESTONES):
        (target / relative).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / relative, target / relative)


def apply(root: Path, mutations: tuple[Mutation, ...]) -> None:
    for mutation in mutations:
        path = root / mutation.file
        try:
            path.write_text(mutation.edit(path.read_text(encoding="utf-8")), encoding="utf-8")
        except HarnessError as error:
            raise HarnessError(f"mutation {mutation.name} no longer applies: {error}") from None


def contract_message(root: Path) -> str | None:
    """The contract's error message on ``root``, or ``None`` when it holds."""
    try:
        contract.check(root)
    except contract.ContractError as error:
        return str(error)
    return None


def run(source: Path, only: str | None, write_reverted: Path | None) -> int:
    failures: list[str] = []
    with tempfile.TemporaryDirectory(prefix="rtx-security-doc-mutations-") as scratch:
        scratch_root = Path(scratch)

        control = scratch_root / "control"
        copy_tree(source, control)
        message = contract_message(control)
        if message is not None:
            print(f"control: the unmutated copy must pass, but the contract says: {message}")
            return 1
        print("control: the unmutated copy passes")

        selected = [m for m in MUTATIONS if m.expect is not None and (only is None or m.name == only)]
        if only is not None and only != "revert-all" and not selected:
            print(f"no such mutation: {only}")
            return 1
        for mutation in selected:
            tree = scratch_root / mutation.name
            copy_tree(source, tree)
            apply(tree, (mutation,))
            message = contract_message(tree)
            if message is None:
                failures.append(f"{mutation.name}: the contract accepted the reverted hunk")
            elif mutation.expect not in message:
                failures.append(
                    f"{mutation.name}: rejected, but for another reason "
                    f"(expected {mutation.expect!r}): {message}"
                )
            else:
                print(f"{mutation.name}: rejected ({message.splitlines()[0]})")

        if only is None or only == "revert-all":
            tree = scratch_root / "revert-all"
            copy_tree(source, tree)
            apply(tree, tuple(m for m in MUTATIONS if m.in_revert_all))
            message = contract_message(tree)
            spec = (tree / SPEC).read_text(encoding="utf-8")
            fes_m10 = contract.org_extent(
                (tree / MILESTONES).read_text(encoding="utf-8"), contract.MILESTONE_HEADING
            )
            missing = [
                item.phrase
                for document, items in ((spec, contract.SPEC_RETIRED), (fes_m10, contract.MILESTONE_RETIRED))
                for item in items
                if not contract.contains(document, item.phrase)
            ]
            if message is None:
                failures.append("revert-all: the contract accepted the fully reverted documents")
            elif missing:
                failures.append(
                    "revert-all: these retired phrases are not in the reverted documents, so they "
                    f"are not the old text: {missing}"
                )
            else:
                print(
                    f"revert-all: rejected, and all {len(contract.SPEC_RETIRED) + len(contract.MILESTONE_RETIRED)}"
                    f" retired phrases are back in the reverted documents ({message.splitlines()[0]})"
                )
            if write_reverted is not None:
                copy_tree(tree, write_reverted)

    for failure in failures:
        print(f"FAIL {failure}")
    if failures:
        return 1
    count = len(selected) + (1 if only is None or only == "revert-all" else 0)
    print(f"all {count} reverting mutations rejected")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=contract.DEFAULT_ROOT)
    parser.add_argument("--only", help="run one mutation (or revert-all) and print its message")
    parser.add_argument("--list", action="store_true", help="name every mutation and exit")
    parser.add_argument("--write-reverted", type=Path, help="leave the revert-all tree here")
    args = parser.parse_args(argv)
    if args.list:
        for mutation in MUTATIONS:
            if mutation.expect is None:
                kind = "revert-all only"
            elif not mutation.in_revert_all:
                kind = f"expects {mutation.expect}, alone only (half of a split hunk)"
            else:
                kind = f"expects {mutation.expect}"
            print(f"{mutation.name}: {mutation.file}, {kind}")
        print("revert-all: every mutation above that is not alone only, at once")
        return 0
    try:
        return run(args.root, args.only, args.write_reverted)
    except HarnessError as error:
        print(f"error: {error}")
        return 1


if __name__ == "__main__":
    sys.exit(main())
