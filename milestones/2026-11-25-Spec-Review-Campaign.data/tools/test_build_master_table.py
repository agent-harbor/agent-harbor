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


class MainlineMode(unittest.TestCase):
    """The v2 mode (files resolved at a git ref), on a throw-away repository.

    Hermetic and fast: real git on a temp directory, one history that has a
    `spec/` relocation, a two-hop rename, an ambiguous basename, a deletion and
    a commit that exists only locally, so every rule and every missing reason
    is exercised without any checkout of this machine.
    """

    @classmethod
    def setUpClass(cls) -> None:
        # one shared history: the tests only read it (each creates its own extra repos)
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        cls.root = Path(cls.tmp.name) / "repo"
        make_repo(cls.root, {"Kept.md": "k" * 40, "Reloc.md": "r" * 80, "Old/Renamed.md": "n" * 120,
                              "Gone.md": "g" * 16, "a/Dup.md": "x" * 8, "b/Dup.md": "y" * 8,
                              "deep/Only-Here.md": "o" * 200, "Hop.md": "h" * 400,
                              "README.md": "r", "sub/README.md": "s"})
        git(cls.root, "branch", "-m", "dev")
        git(cls.root, "mv", "Reloc.md", "Reloc-tmp.md")
        (cls.root / "spec").mkdir()
        git(cls.root, "mv", "Reloc-tmp.md", "spec/Reloc.md")
        (cls.root / "New").mkdir()
        git(cls.root, "mv", "Old/Renamed.md", "New/Renamed-2.md")
        git(cls.root, "mv", "Hop.md", "Hop-1.md")
        git(cls.root, "commit", "-q", "-m", "reshuffle")
        git(cls.root, "mv", "Hop-1.md", "Hop-2.md")
        git(cls.root, "rm", "-q", "Gone.md")
        git(cls.root, "commit", "-q", "-m", "second hop, delete")
        sha = subprocess.run(["git", "-C", str(cls.root), "rev-parse", "HEAD"],
                             capture_output=True, text=True, check=True).stdout.strip()
        git(cls.root, "update-ref", "refs/remotes/origin/dev", sha)
        (cls.root / "Local-Only.md").write_text("l" * 20)
        git(cls.root, "add", "-A")
        git(cls.root, "commit", "-q", "-m", "local only")
        # uncommitted edit: the working tree must never leak into sizes at the ref
        (cls.root / "Kept.md").write_text("k" * 4000)
        cls.rr = b.RefRepo(cls.root, "origin/dev")

    def test_rules_in_order(self) -> None:
        r = self.rr.resolve("Kept.md")
        self.assertEqual((r["status"], r["path"]), ("kept", "Kept.md"))
        r = self.rr.resolve("Reloc.md")
        self.assertEqual((r["status"], r["path"], r["rule"]), ("remapped", "spec/Reloc.md", "spec-prefix"))
        r = self.rr.resolve("Old/Renamed.md")
        self.assertEqual((r["path"], r["rule"]), ("New/Renamed-2.md", "rename-history"))
        r = self.rr.resolve("Hop.md")  # two renames: follows the chain to the file that exists
        self.assertEqual((r["path"], r["rule"]), ("Hop-2.md", "rename-history"))
        r = self.rr.resolve("Only-Here.md")  # moved without history for this name: unique basename
        self.assertEqual((r["path"], r["rule"]), ("deep/Only-Here.md", "unique-basename"))

    def test_ambiguous_basename_is_listed_not_guessed(self) -> None:
        r = self.rr.resolve("c/Dup.md")
        self.assertEqual(r["status"], "missing")
        self.assertEqual(sorted(r["candidates"]), ["a/Dup.md", "b/Dup.md"])
        self.assertIn("ambiguous", r["reason"])

    def test_generic_names_get_no_basename_match(self) -> None:
        r = self.rr.resolve("other/README.md")
        self.assertEqual(r["status"], "missing")
        self.assertNotIn("candidates", r)

    def test_missing_reasons(self) -> None:
        self.assertIn("deleted at ref", self.rr.resolve("Gone.md")["reason"])
        local = self.rr.resolve("Local-Only.md")
        self.assertEqual(local["status"], "missing")
        self.assertIn("only in the operator's checkout", local["reason"])
        self.assertIn("1 commits ahead", local["reason"])
        self.assertIn("not at the ref and not in", self.rr.resolve("Never.md")["reason"])

    def test_sizes_come_from_the_ref_not_the_working_tree(self) -> None:
        self.assertEqual(self.rr.size_of("Kept.md"), 40)
        self.assertEqual((self.root / "Kept.md").stat().st_size, 4000)

    def test_local_ahead_counts(self) -> None:
        self.assertEqual(self.rr.local_ahead(), {"branch": "dev", "ref": "origin/dev", "ahead": 1, "behind": 0})

    def table(self, clusters: list[dict]) -> dict:
        return {"waves": ["w"], "first_waves": ["w"], "pilots": [], "size_rule": {}, "token_estimator": "bytes/4 over existing files",
                "file_format": "f", "totals": {"est_review_tokens_non_skipped": 0}, "clusters": clusters}

    def cluster(self, name: str, files: dict, **kw) -> dict:
        n = sum(e[1] for v in files.values() for e in v)
        return {"name": name, "wave": "w", "tier": "B", "status": "ready", "skip_reason": None, "flags": [],
                "seams": [], "est_tokens": n // 4, "est_review_tokens": n // 4, "files": files, "primer": {},
                "exclude_ledgers": {"count": 0, "est_tokens": 0}, "est_source": "bytes/4", **kw}

    def test_build_v2_remaps_blocks_and_flags(self) -> None:
        co = "~/fixture"
        good = self.cluster("good", {co: [["Kept.md", 7], ["Reloc.md", 8], ["Old/Renamed.md", 9]]})
        part = self.cluster("part", {co: [["Kept.md", 7], ["Gone.md", 8], ["Never.md", 9], ["Hop.md", 4]]})
        dead = self.cluster("dead", {co: [["Gone.md", 7]]})
        free = self.cluster("free", {"~/elsewhere": [["X.md", 400]]})
        t = b.build_v2(self.table([good, part, dead, free]), {co: "origin/dev"}, root_of=lambda c: self.root)
        by = {c["name"]: c for c in t["clusters"]}
        g = by["good"]
        self.assertEqual([(m["from"], m["to"], m["rule"]) for m in g["remapped"]],
                         [("Reloc.md", "spec/Reloc.md", "spec-prefix"),
                          ("Old/Renamed.md", "New/Renamed-2.md", "rename-history")])
        self.assertEqual(g["files"][co], [["Kept.md", 40], ["spec/Reloc.md", 80], ["New/Renamed-2.md", 120]])
        self.assertEqual(g["est_tokens"], 60)
        self.assertFalse(g["needs_attention"])
        self.assertEqual(g["resolved_at"][0]["ref"], "origin/dev")
        self.assertEqual(len(g["resolved_at"][0]["commit"]), 40)
        self.assertEqual(g["est_tokens_v1"], 6)
        self.assertIn("+undersize", g["flag_changes"])  # 60 tokens: far under 30K
        p = by["part"]  # 2 of 4 missing: exactly half is not "more than half"
        self.assertTrue(p["needs_attention"])
        self.assertEqual(p["status"], "ready")
        self.assertEqual({m["path"] for m in p["missing_at_ref"]}, {"Gone.md", "Never.md"})
        d = by["dead"]
        self.assertEqual((d["status"], d["tier"], d["tier_v1"]), ("blocked", "S", "B"))
        self.assertIn("resolves empty", d["blocked_reason"])
        f = by["free"]  # no ref for its checkout: nothing guessed, v1 size kept and flagged
        self.assertEqual(f["files"]["~/elsewhere"], [["X.md", 400, "U"]])
        self.assertTrue(f["needs_attention"])
        self.assertEqual(f["resolved_at"], [])
        self.assertEqual(t["local_commits_not_on_origin"][co]["ahead"], 1)

    def test_more_than_half_lost_blocks(self) -> None:
        co = "~/fixture"
        c = self.cluster("most", {co: [["Gone.md", 1], ["Never.md", 1], ["Kept.md", 1]]})
        t = b.build_v2(self.table([c]), {co: "origin/dev"}, root_of=lambda x: self.root)
        self.assertEqual(t["clusters"][0]["status"], "blocked")
        self.assertIn("more than half", t["clusters"][0]["blocked_reason"])

    def test_oversize_after_remap_gets_flag_and_checkout_is_untouched(self) -> None:
        big = Path(self.tmp.name) / "big"
        make_repo(big, {"spec/A.md": "a" * 700_000, "spec/B.md": "b" * 700_000})
        before = subprocess.run(["git", "-C", str(big), "status", "--porcelain"], capture_output=True, text=True).stdout
        c = self.cluster("big", {"~/big": [["A.md", 1], ["B.md", 1]]})
        t = b.build_v2(self.table([c]), {"~/big": "HEAD"}, root_of=lambda x: big)
        r = t["clusters"][0]
        self.assertEqual(r["est_tokens"], 350_000)
        self.assertIn("oversize", r["flags"])
        self.assertIn("+oversize", r["flag_changes"])
        self.assertTrue(r["split_proposal"])
        after = subprocess.run(["git", "-C", str(big), "status", "--porcelain"], capture_output=True, text=True).stdout
        self.assertEqual(before, after)

    def test_coverage_lists_unlisted_spec_files_and_gained(self) -> None:
        co = "~/fixture"
        c = self.cluster("cov", {co: [["Kept.md", 1]]})
        t = b.build_v2(self.table([c]), {co: "origin/dev"}, root_of=lambda x: self.root)
        row = t["coverage"][0]
        self.assertEqual(row["listed_in_clusters"], 1)
        paths = {x["path"] for x in row["largest_uncovered_spec_like"]}
        self.assertIn("spec/Reloc.md", paths)
        self.assertNotIn("Kept.md", paths)
        self.assertNotIn("README.md", paths)  # boilerplate is not spec-like

    def test_gained_files_are_those_absent_from_operator_head(self) -> None:
        behind = Path(self.tmp.name) / "behind"
        make_repo(behind, {"Old.md": "o" * 40})
        (behind / "Fresh.md").write_text("f" * 80)
        git(behind, "add", "-A")
        git(behind, "commit", "-q", "-m", "mainline gained a file")
        git(behind, "update-ref", "refs/remotes/origin/dev", "HEAD")
        git(behind, "checkout", "-q", "-b", "stale", "HEAD~1")  # the operator's checkout lags the ref
        c = self.cluster("g", {"~/behind": [["Old.md", 1]]})
        t = b.build_v2(self.table([c]), {"~/behind": "origin/dev"}, root_of=lambda x: behind)
        row = t["coverage"][0]
        self.assertEqual([(x["path"], x["gained_vs_operator_head"]) for x in row["largest_uncovered_spec_like"]],
                         [("Fresh.md", True)])
        self.assertEqual(row["uncovered_spec_like_not_in_operator_head"], 1)


class DeriveMainline(unittest.TestCase):
    """Mainline derivation from fragments, against a throw-away origin and clone."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        base = Path(self.tmp.name)
        self.origin = base / "origin"
        make_repo(self.origin, {"spec/A.md": "a"})
        git(self.origin, "branch", "-M", "main")
        git(self.origin, "branch", "dev")
        self.clone = base / "clone"
        subprocess.run(["git", "clone", "-q", str(self.origin), str(self.clone)], check=True, capture_output=True)
        git(self.clone, "checkout", "-q", "-b", "feature")
        (self.clone / "B.md").write_text("b")
        git(self.clone, "add", "-A")
        git(self.clone, "commit", "-q", "-m", "local")

    def test_fragment_mainline_direct_profile_and_none(self) -> None:
        profiles = {"product": {"mainline": "dev"}, "empty": {}}
        self.assertEqual(b.fragment_mainline({"repo": {"mainline": "latest"}}, profiles)[0], "latest")
        br, why = b.fragment_mainline({"repo": {"profile": "product"}}, profiles)
        self.assertEqual(br, "dev")
        self.assertIn("product", why)
        self.assertIsNone(b.fragment_mainline({"repo": {"profile": "empty"}}, profiles)[0])
        self.assertIsNone(b.fragment_mainline({"repo": {"profile": "unknown"}}, profiles)[0])
        self.assertIsNone(b.fragment_mainline({"repo": {}}, profiles)[0])

    def test_present_tracking_ref_needs_no_network(self) -> None:
        r = b.ensure_remote_branch(self.clone, "origin", "dev")
        self.assertTrue(r["present"] and not r["fetched"])

    def test_missing_tracking_ref_is_fetched_alone(self) -> None:
        git(self.origin, "branch", "late")
        r = b.ensure_remote_branch(self.clone, "origin", "late")
        self.assertTrue(r["fetched"] and r["present"], r)
        have = subprocess.run(["git", "-C", str(self.clone), "branch", "-r"], capture_output=True, text=True).stdout
        self.assertIn("origin/late", have)

    def test_no_fetch_flag_and_absent_branch(self) -> None:
        git(self.origin, "branch", "late")
        r = b.ensure_remote_branch(self.clone, "origin", "late", fetch=False)
        self.assertFalse(r["present"])
        self.assertTrue(r["ls_remote"])
        r = b.ensure_remote_branch(self.clone, "origin", "nope")
        self.assertFalse(r["present"])
        self.assertIn("does not exist", r["error"])

    def test_describe_other_branch_ahead_and_origin_head(self) -> None:
        d = b.describe_mainline(self.clone, "origin", "dev")
        self.assertEqual(d["head_branch"], "feature")
        self.assertTrue(d["on_other_branch"])
        self.assertEqual((d["head_ahead"], d["head_behind"]), (1, 0))
        self.assertEqual(d["origin_head"], "origin/main")
        self.assertIsNone(d["local_branch_ahead"])
        git(self.clone, "branch", "dev", "feature")
        self.assertEqual(b.describe_mainline(self.clone, "origin", "dev")["local_branch_ahead"], 1)

    def test_describe_unknown_ref_raises(self) -> None:
        with self.assertRaises(b.RefError):
            b.describe_mainline(self.clone, "origin", "nope")

    def test_unpushed_commits(self) -> None:
        self.assertEqual(b.unpushed_commits(self.clone), {"feature": 1})
        git(self.clone, "push", "-q", "origin", "feature")
        self.assertEqual(b.unpushed_commits(self.clone), {})

    def test_unpushed_commits_ignores_cache_remote(self) -> None:
        pool = Path(self.tmp.name) / "pool"
        subprocess.run(["git", "init", "-q", "--bare", str(pool)], check=True, capture_output=True)
        git(self.clone, "remote", "add", "repro-pool", str(pool))
        git(self.clone, "push", "-q", "repro-pool", "feature")
        git(self.clone, "fetch", "-q", "repro-pool")
        self.assertEqual(b.unpushed_commits(self.clone), {})
        self.assertEqual(b.unpushed_commits(self.clone, ignore_remotes=("repro-pool",)), {"feature": 1})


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
