# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:disable
"""Tests for build_master_table.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_build_master_table.py

No mocks of the code under test: the path-resolution and move-detection tests
build real throw-away git repositories in a temp directory, because the
behaviour depends on `git ls-files`, `.git` files for submodules and the real
filesystem. The last test class checks the committed master-table.json
against the checkouts on this machine and skips itself where they are absent.
"""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_master_table as b  # noqa: E402


def git(root: Path, *args: str) -> None:
    subprocess.run(
        ["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
         "-c", "commit.gpgsign=false", *args],
        check=True, capture_output=True)


def make_repo(root: Path, files: dict[str, str]) -> None:
    root.mkdir(parents=True, exist_ok=True)
    git(root, "init", "-q")
    for rel, text in files.items():
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "init")


class PathResolution(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        base = Path(self.tmp.name)
        make_repo(base / "specs", {"A.md": "a" * 400, "spec/Moved.md": "m" * 80, "sub/Deep.md": "d"})
        make_repo(base / "other", {"B.md": "b" * 40})
        self.saved = dict(b.REPO_ROOTS)
        b.REPO_ROOTS.clear()
        b.REPO_ROOTS.update({"specs": base / "specs", "other": base / "other"})
        self.addCleanup(lambda: (b.REPO_ROOTS.clear(), b.REPO_ROOTS.update(self.saved)))
        b._index_cache.clear()
        b._toplevel_cache.clear()
        b._head_cache.clear()
        self.base = base

    def test_split_repo_field(self) -> None:
        self.assertEqual(b.split_repo_field("a + b (extra note)"), ["a", "b"])
        self.assertEqual(b.split_repo_field("solo"), ["solo"])

    def test_prefixed_and_unprefixed_paths(self) -> None:
        p, repo = b.resolve_path("other:B.md", ["specs"])
        self.assertEqual((p, repo), (self.base / "other" / "B.md", "other"))
        p, repo = b.resolve_path("B.md", ["specs", "other"])
        self.assertEqual(repo, "other")  # first repo of the cluster that holds the file
        p, repo = b.resolve_path("../other/B.md", ["specs"])
        self.assertEqual(repo, "other")
        self.assertEqual(b.resolve_path("/abs/x.md", [])[0], Path("/abs/x.md"))

    def test_find_moved_unique_and_ambiguous(self) -> None:
        root = self.base / "specs"
        new, cands = b.find_moved(root, "Moved.md")
        self.assertEqual(new, "spec/Moved.md")
        self.assertEqual(cands, ["spec/Moved.md"])
        self.assertEqual(b.find_moved(root, "Nope.md"), (None, []))

    def test_resolve_one_reports_moved_missing_and_derived(self) -> None:
        R = b.Resolver()
        ok = R.resolve_one("A.md", ["specs"])
        self.assertTrue(ok["exists"])
        self.assertEqual(ok["bytes"], 400)
        moved = R.resolve_one("Moved.md", ["specs"])
        self.assertTrue(moved["exists"])
        self.assertEqual(moved["moved_from"], "Moved.md")
        self.assertEqual(moved["path"], "spec/Moved.md")
        gone = R.resolve_one("Absent.md", ["specs"])
        self.assertFalse(gone["exists"])
        self.assertIn("why_missing", gone)
        der = R.resolve_one("A.md#L1-75 (derived excerpt)", ["specs"])
        self.assertEqual(der["derived"], "L1-75 (derived excerpt)")
        self.assertTrue(der["exists"])
        # head and branch of the checkout are recorded
        meta = R.checkouts[ok["checkout"]]
        self.assertEqual(len(meta["head"]), 40)

    def test_dirty_files_are_reported(self) -> None:
        (self.base / "specs" / "A.md").write_text("changed")
        R = b.Resolver()
        f = R.resolve_one("A.md", ["specs"])
        self.assertIn("A.md", R.checkouts[f["checkout"]]["dirty_files"])

    def test_submodule_style_git_file_is_a_toplevel(self) -> None:
        sub = self.base / "specs" / "sub"
        (sub / ".git").write_text("gitdir: /nowhere\n")
        b._toplevel_cache.clear()
        self.assertEqual(b.git_toplevel(sub / "Deep.md"), sub)


class Tagging(unittest.TestCase):
    def rec(self, path: str, size: int, **kw) -> dict:
        return {"exists": True, "path": path, "bytes": size, **kw}

    def test_ledger_paths(self) -> None:
        for p in ["milestones/X.org", "A.status.org", "B.milestones.org", "issues/2026-x.md", "C.handoff.md"]:
            self.assertTrue(b.is_ledger_path(p), p)
        for p in ["spec/A.md", "Glossary.md", "docs/status-codes.md"]:
            self.assertFalse(b.is_ledger_path(p), p)

    def test_skip_pure_ledger_and_named_ledger_but_not_mixed(self) -> None:
        pure = [self.rec("milestones/a.milestones.org", 1000)]
        self.assertIn("ledgers", b.skip_reason_of("whatever", pure, ""))
        mixed = [self.rec("spec/a.md", 600), self.rec("milestones/a.status.org", 400)]
        self.assertIsNone(b.skip_reason_of("design", mixed, ""))
        self.assertIsNotNone(b.skip_reason_of("thing-status", [self.rec("spec/a.md", 400),
                                                              self.rec("m/a.status.org", 600)], ""))
        issues = [self.rec("issues/1.md", 100)]
        self.assertIn("issue records", b.skip_reason_of("issues-x", issues, ""))
        self.assertIn("scratch", b.skip_reason_of("rb-commercialization-scratch-research", mixed, ""))

    def test_ledger_fraction_ignores_derived_excerpts(self) -> None:
        files = [self.rec("milestones/big.org", 10_000, derived="L1-5"), self.rec("spec/a.md", 100)]
        self.assertEqual(b.ledger_fraction(files), 0.0)

    def test_persona(self) -> None:
        self.assertEqual(b.persona_of("Build expert: does X work?"), "Build expert")
        self.assertEqual(b.persona_of("Table-level schema. Persona: PostgreSQL reviewer."), "PostgreSQL reviewer")
        self.assertTrue(b.persona_of("A long sentence without a colon. Next one.").startswith("A long sentence"))

    def test_waves(self) -> None:
        self.assertEqual(b.assign_wave("platform-billing-commercial", "agent-harbor/platform", "agent-harbor", []),
                         "agent-harbor platform")
        self.assertEqual(b.assign_wave("session-core", "agent-harbor", "agent-harbor", []),
                         "agent-harbor credentials/sessions")
        self.assertEqual(b.assign_wave("rb-store-and-local-caching", "reprobuild-specs", "metacraft", []), "reprobuild")
        self.assertEqual(b.assign_wave("runquota-observation-store", "reprobuild-specs+runquota", "metacraft", []),
                         "runquota+io-mon")
        self.assertEqual(b.assign_wave("mcr-emulator", "codetracer-specs", "codetracer", []), "codetracer MCR")
        self.assertEqual(b.assign_wave("bod-schema", "metacraft-specs", "metacraft", []), "metacraft-specs back-office")
        self.assertEqual(b.assign_wave("ci-runner-fleet-and-releases", "metacraft-specs", "metacraft", []), "infra")
        self.assertEqual(b.assign_wave("grip-stdlib-catalog-core-io", "grip-stdlib-research", "remaining", []), "grip")
        with self.assertRaises(ValueError):
            b.assign_wave("totally-unknown", "nowhere", "metacraft", [])

    def test_every_wave_is_a_known_wave(self) -> None:
        for name, repo, pas in [("isonim-editor", "isonim-pm", "remaining"),
                                ("policies-ci-build-nix", "metacraft-dev-guidelines", "blocksense-infra"),
                                ("blocksenseos-tee-design", "BlocksenseOS", "blocksense-infra"),
                                ("vivafolio-hosted-saas", "vivafolio-specs", "metacraft")]:
            self.assertIn(b.assign_wave(name, repo, pas, []), b.WAVES)

    def test_split_proposal_respects_target_and_keeps_all_files(self) -> None:
        files = [{"exists": True, "path": f"d{i // 3}/f{i}.md", "bytes": 4 * 40_000} for i in range(9)]
        parts = b.split_proposal(files, "x", target=100_000)
        self.assertEqual(sum(p["files"] for p in parts), 9)
        self.assertTrue(all(p["est_tokens"] <= 120_000 for p in parts))
        self.assertGreater(len(parts), 2)

    def test_baseline(self) -> None:
        self.assertEqual(b.baseline_for("bod-schema", "metacraft-specs", "")["strength"], "repeated")
        self.assertEqual(b.baseline_for("x", "y", "see Documents/repomix/Foo.md here")["ref"],
                         "~/Documents/repomix/Foo.md")
        self.assertEqual(b.baseline_for("x", "y", "nothing")["kind"], "none")
        self.assertEqual(b.baseline_for("x", "grip-specs", "Past campaign: yes")["kind"], "whole-bundle")

    def test_names(self) -> None:
        self.assertTrue(b.is_kebab("rb-store-and-local-caching"))
        self.assertFalse(b.is_kebab("Rb_store"))
        self.assertEqual(b.kebab("Rb_store And"), "rb-store-and")


class Rendering(unittest.TestCase):
    def test_table_is_padded_like_prettier(self) -> None:
        lines = b.md_table(["name", "n", "c"], [["`a`", "5", "B"], ["longer name", "100", "S"]], "lrc")
        self.assertEqual(lines[0], "| name        |   n |  c  |")
        self.assertEqual(lines[1], "| ----------- | --: | :-: |")
        self.assertEqual(lines[2], "| `a`         |   5 |  B  |")

    def test_pipes_and_asterisks_are_escaped_outside_code(self) -> None:
        lines = b.md_table(["a"], [["x|y"], ["`p*`"], ["bod-*"]])
        self.assertIn("x\\|y", lines[2])
        self.assertIn("`p*`", lines[3])
        self.assertIn("bod-\\*", lines[4])

    def test_k(self) -> None:
        self.assertEqual(b.k(1499), "1K")
        self.assertEqual(b.k(999), "999")


class JsonDump(unittest.TestCase):
    def test_round_trips_and_inlines_small_containers(self) -> None:
        obj = {"a": [1, 2, 3], "files": [{"path": "x" * 80, "bytes": 1}, {"path": "y" * 80, "bytes": 2}], "e": {}}
        text = b.dump_json(obj)
        self.assertEqual(json.loads(text), obj)
        self.assertIn('"a": [1, 2, 3]', text)
        self.assertGreater(text.count("\n"), 3)


class JsonForm(unittest.TestCase):
    def test_files_round_trip_through_the_compact_form(self) -> None:
        r = {"files": [{"checkout": "~/a", "path": "x.md", "bytes": 8},
                       {"checkout": "~/a", "path": "milestones/y.org", "bytes": 4},
                       {"checkout": "~/b", "path": "z.md", "bytes": 12, "derived": "L1"}],
             "primer": [], "moved": [{"from": "o.md", "to": "n.md"}],
             "exclude_ledgers": {"files": ["milestones/y.org"], "est_tokens": 1}}
        out = b.to_json_form({"clusters": [r]})["clusters"][0]
        self.assertEqual(b.files_of(out), [("~/a", "x.md", 8), ("~/a", "milestones/y.org", 4), ("~/b", "z.md", 12)])
        self.assertEqual(out["files"]["~/a"][1], ["milestones/y.org", 4, "L"])
        self.assertEqual(out["files"]["~/b"][0], ["z.md", 12, "D"])
        self.assertEqual(out["moved"], [["o.md", "n.md"]])
        self.assertEqual(out["exclude_ledgers"], {"count": 1, "est_tokens": 1})


class CommittedTable(unittest.TestCase):
    """The committed table is internally consistent; paths resolve where checkouts exist."""

    path = Path(__file__).resolve().parent.parent / "master-table.json"

    def setUp(self) -> None:
        if not self.path.exists():
            self.skipTest("master-table.json not generated yet")
        self.t = json.loads(self.path.read_text())

    def test_names_unique_kebab_and_tiered(self) -> None:
        names = [c["name"] for c in self.t["clusters"]]
        self.assertEqual(len(names), len(set(names)))
        for c in self.t["clusters"]:
            self.assertTrue(b.is_kebab(c["name"]), c["name"])
            self.assertIn(c["tier"], {"A", "B", "C", "S"})
            self.assertIn(c["wave"], self.t["waves"])
            if c["tier"] == "S":
                self.assertTrue(c["skip_reason"], c["name"])
            self.assertTrue(c["persona"], c["name"])
        self.assertEqual(sorted(p["name"] for p in self.t["pilots"]),
                         sorted(c["name"] for c in self.t["clusters"] if c["tier"] == "A"))

    def test_seams_name_clusters_in_the_table(self) -> None:
        names = {c["name"] for c in self.t["clusters"]}
        for c in self.t["clusters"]:
            self.assertTrue(set(c["seams"]) <= names, c["name"])

    def test_listed_paths_resolve_in_recorded_checkouts(self) -> None:
        checked = 0
        for c in self.t["clusters"]:
            for co, path, _ in b.files_of(c) + b.files_of(c, "primer"):
                root = b.untilde(co)
                if not root.exists():
                    continue
                self.assertTrue((root / path).exists(), f"{c['name']}: {co}::{path}")
                checked += 1
        if not checked:
            self.skipTest("no checkout of the table exists on this machine")

    def test_recomputed_tokens_match_file_sizes(self) -> None:
        for c in self.t["clusters"]:
            if c["est_source"].startswith("bytes"):
                self.assertEqual(c["est_tokens"], sum(n for _, _, n in b.files_of(c)) // 4, c["name"])


if __name__ == "__main__":
    unittest.main()
