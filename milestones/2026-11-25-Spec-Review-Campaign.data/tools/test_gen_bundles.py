# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:disable
"""Tests for gen_bundles.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_gen_bundles.py

Mocks: none. Planning and escaping are pure; the packing tests build real
throw-away git repositories and run the real installed `ah` (the behaviour
under test is what `ah bundle` does with escaped patterns and empty matches,
so a fake would test nothing). They skip themselves when `ah` is absent. The
last class checks the committed master-table.json against the checkouts on
this machine and skips itself where they are absent.

The snapshot-mode tests (class SnapshotMode) use a throw-away git repository
built in a temporary directory, not the operator's checkouts: hermetic (the
result cannot depend on which branch, dirty state or remote a machine has),
fast (two tiny commits), and safe (the mode is read-only, which one test
asserts on the fixture). The packing ones skip without `ah`, like the above.
"""

import json
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gen_bundles as g  # noqa: E402

AH = shutil.which("ah")

NASTY = ['plain.md', 'with "quote".md', 'back\\slash.md', 'tab\there.md', 'café/日本.md',
         'new\nline.md', 'del\x7f.md', 'emoji-\U0001F600.md', "it's.md", 'a]b[c*d?e{f}.md']


def git(root: Path, *args: str) -> None:
    subprocess.run(["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
                    "-c", "commit.gpgsign=false", *args], check=True, capture_output=True)


def make_repo(root: Path, files: dict[str, str]) -> None:
    root.mkdir(parents=True, exist_ok=True)
    git(root, "init", "-q")
    for rel, text in files.items():
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "init")


def cluster(**kw) -> dict:
    c = {"name": "c1", "persona": "tester", "rationale": "scope", "tier": "A", "wave": "w",
         "files": {"~/r/one": [["a.md", 10], ["a.milestones.org", 5, "L"], ["b.md", 7]]},
         "primer": {"~/r/one": [["g.md", 3]]}, "seams": ["other"], "seams_external": [],
         "shared_files": []}
    c.update(kw)
    return c


class Escaping(unittest.TestCase):
    def test_toml_string_roundtrips_hostile_strings(self) -> None:
        for s in NASTY + ["", "\x00\x1f", "\\u0041", "#not a comment", "a=b"]:
            doc = f"v = {g.toml_string(s)}\n"
            self.assertEqual(tomllib.loads(doc)["v"], s, repr(s))

    def test_lone_surrogate_refused(self) -> None:
        with self.assertRaises(g.BundleError):
            g.toml_string("\ud800")

    def test_glob_escape(self) -> None:
        self.assertEqual(g.glob_escape("a/[feed]/p.mdx"), "a/[[]feed[]]/p.mdx")
        self.assertEqual(g.glob_escape("x*?{}.md"), "x[*][?][{][}].md")
        self.assertEqual(g.glob_escape("plain/p.md"), "plain/p.md")

    def test_key_quoting(self) -> None:
        self.assertEqual(g.toml_bare_or_quoted_key("a-b_c1"), "a-b_c1")
        doc = f"[bundles.{g.toml_bare_or_quoted_key('we ird.na\"me')}]\nx = 1\n"
        self.assertEqual(list(tomllib.loads(doc)["bundles"]), ['we ird.na"me'])


class Planning(unittest.TestCase):
    def test_ledgers_excluded_and_primer_first(self) -> None:
        (b,) = g.plan_cluster(cluster(), Path("/h"))
        self.assertEqual(b.include, ["a.md", "b.md"])
        self.assertEqual(b.primer, ["g.md"])
        self.assertEqual(b.ledgers_excluded, ["a.milestones.org"])
        self.assertEqual(b.paths, ["g.md", "a.md", "b.md"])
        self.assertEqual(b.name, "c1")
        self.assertEqual(b.checkout_path, Path("/h/r/one"))

    def test_multi_checkout_names_and_primer_only(self) -> None:
        c = cluster(files={"~/r/one": [["a.md", 1]]},
                    primer={"~/r/two": [["g.md", 1]]})
        bs = g.plan_cluster(c, Path("/h"))
        self.assertEqual([b.name for b in bs], ["c1--one", "c1--two"])
        self.assertEqual(bs[1].include, [])
        self.assertTrue(any("primer only" in w for w in bs[1].warnings))

    def test_basename_collision_refused(self) -> None:
        c = cluster(files={"~/x/same": [["a.md", 1]], "~/y/same": [["a.md", 1]]}, primer={})
        with self.assertRaises(g.BundleError):
            g.plan_cluster(c)

    def test_path_in_primer_and_body_packed_once(self) -> None:
        c = cluster(files={"~/r/one": [["g.md", 1], ["b.md", 1]]})
        (b,) = g.plan_cluster(c, Path("/h"))
        self.assertEqual(b.paths, ["g.md", "b.md"])
        self.assertTrue(any("both primer and body" in w for w in b.warnings))

    def test_empty_cluster_refused(self) -> None:
        with self.assertRaises(g.BundleError):
            g.plan_cluster(cluster(files={}, primer={}))

    def test_select(self) -> None:
        t = {"clusters": [cluster(name="a"), cluster(name="b", tier="B"),
                          cluster(name="s", status="skip")]}
        self.assertEqual([c["name"] for c in g.select_clusters(t)], ["a", "b"])
        self.assertEqual([c["name"] for c in g.select_clusters(t, tier="A")], ["a"])
        self.assertEqual([c["name"] for c in g.select_clusters(t, ["s"])], ["s"])
        with self.assertRaises(g.BundleError):
            g.select_clusters(t, ["nope"])

    def test_render_roundtrip_with_hostile_paths(self) -> None:
        files = [[p, 1] for p in NASTY]
        c = cluster(persona='Mr "X" --> \\ evil\nline', files={"~/r/one": files}, primer={})
        bundles = g.plan_cluster(c, Path("/h"), max_tokens=123)
        cfg = tomllib.loads(g.render_toml(bundles))["bundles"]["c1"]
        self.assertEqual(cfg["include"], [g.glob_escape(p) for p in NASTY])
        self.assertEqual(cfg["max-tokens"], 123)
        self.assertEqual(cfg["format"], "markdown")
        self.assertNotIn("\n", cfg["header"])
        self.assertNotIn("-->", cfg["header"])
        self.assertNotIn("primer", cfg)


class PackWithRealAh(unittest.TestCase):
    def setUp(self) -> None:
        if not AH:
            self.skipTest("ah not installed")
        self.tmp = Path(tempfile.mkdtemp(prefix="genb-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo = self.tmp / "repo"
        self.files = {"specs/A.md": "# A\n\nalpha\n", "specs/B.md": "# B\n\nbeta\n",
                      "specs/[feed]/page.md": "# Feed\n\nbrackets\n", "g.md": "# G\n\ngloss\n",
                      'specs/q"uote.md': "# Q\n\nquote\n", "specs/café.md": "# C\n\nunicode\n",
                      "specs/L.milestones.org": "* ledger\n"}
        make_repo(self.repo, self.files)
        self.cl = cluster(files={"~/repo": [["specs/A.md", 1], ["specs/B.md", 1],
                                            ["specs/[feed]/page.md", 1], ['specs/q"uote.md', 1],
                                            ["specs/café.md", 1],
                                            ["specs/L.milestones.org", 1, "L"]]},
                          primer={"~/repo": [["g.md", 1]]})

    def test_all_shapes_verify(self) -> None:
        rep = g.pack_cluster(self.cl, self.tmp / "out", self.tmp, ah=AH)
        (packed,) = rep["packed"].values()
        self.assertEqual(packed["returncode"], 0, packed)
        self.assertTrue(packed["verify"]["ok"], packed["verify"])
        self.assertEqual(packed["verify"]["found_once"], 6)
        text = (self.tmp / "out/c1/packed/c1.md").read_text(encoding="utf-8")
        self.assertNotIn("ledger", text)  # ledger excluded
        self.assertTrue(rep["zip"]["verify"]["ok"], rep["zip"]["verify"])
        self.assertEqual(rep["zip"]["file_count"], 7)  # 6 files + MANIFEST.md
        self.assertEqual(rep["files"]["file_count"], 7)
        # flat names: the bracketed directory became a name, nothing is nested
        self.assertTrue((self.tmp / "out/c1/files/specs__[feed]__page.md").is_file())
        self.assertEqual([p.name for p in (self.tmp / "out/c1/files").iterdir() if p.is_dir()], [])
        self.assertEqual(rep["files"]["name_map"]["specs__A.md"], "repo:specs/A.md")
        self.assertFalse(rep["checkouts"]["c1"]["dirty"])
        man = (self.tmp / "out/c1/files/MANIFEST.md").read_text(encoding="utf-8")
        self.assertIn(rep["checkouts"]["c1"]["head"], man)
        self.assertIn("specs/L.milestones.org", man)  # listed as excluded
        self.assertIn("`other`", man)  # seam

    def test_empty_match_is_exit_zero_and_our_verifier_catches_it(self) -> None:
        # The defect this module guards against: ah accepts a pattern that
        # matches nothing. Bypass check_patterns to prove the second guard.
        (b,) = g.plan_cluster(self.cl, self.tmp)
        b.include = b.include + ["specs/Missing.md"]
        cfg = self.tmp / "m.toml"
        cfg.write_text(g.render_toml([b]), encoding="utf-8")
        out = self.tmp / "m.md"
        r = subprocess.run([AH, "--config", str(cfg), "bundle", b.name, "--out", str(out)],
                           cwd=self.repo, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, "ah behaviour changed: now refuses?; update the notes")
        v = g.verify_packed(out.read_text(encoding="utf-8"), b)
        self.assertFalse(v["ok"])
        self.assertEqual(v["missing"], ["specs/Missing.md"])
        self.assertTrue(g.check_patterns(b))  # and the pre-flight check says so too

    def test_dirty_checkout_is_flagged(self) -> None:
        (self.repo / "specs/A.md").write_text("changed\n", encoding="utf-8")
        (self.repo / "untracked.md").write_text("u\n", encoding="utf-8")
        st = g.checkout_state(self.repo, ["specs/A.md", "specs/B.md"])
        self.assertTrue(st["dirty"])
        self.assertEqual(st["dirty_packed_files"], ["specs/A.md"])
        self.assertEqual(st["dirty_entries"], 2)


class Verification(unittest.TestCase):
    def bundle(self) -> g.Bundle:
        return g.plan_cluster(cluster(), Path("/nonexistent"))[0]

    def test_verify_packed_cases(self) -> None:
        b = self.bundle()
        good = "## `g.md`\n\nx\n\n## `a.md`\n\n## `b.md`\n"
        self.assertTrue(g.verify_packed(good, b)["ok"])
        v = g.verify_packed("## `g.md`\n## `a.md`\n## `a.md`\n", b)
        self.assertFalse(v["ok"])
        self.assertEqual(v["missing"], ["b.md"])
        self.assertEqual(v["repeated"], {"a.md": 2})
        self.assertFalse(g.verify_packed("## `b.md`\n## `a.md`\n## `g.md`\n", b)["in_listed_order"])
        self.assertFalse(g.verify_packed("", b)["ok"])

    def test_check_patterns_rejects_bad_paths(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / "r"
            root.mkdir()
            (root / "ok.md").write_text("x")
            (Path(d) / "outside.md").write_text("x")
            (root / "link.md").symlink_to(Path(d) / "outside.md")
            (root / "dir").mkdir()
            b = g.Bundle("n", "n", "~/r", root, [], ["ok.md", "../outside.md", "/abs.md",
                                                       "link.md", "dir", "gone.md"], "h")
            probs = g.check_patterns(b)
            self.assertEqual(len(probs), 5, probs)
            self.assertFalse(any(p.startswith("ok.md") for p in probs))

    def test_zip_is_deterministic_and_relative(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            src = Path(d) / "s"
            src.mkdir(parents=True)
            for n in ("MANIFEST.md", "z.md", "sub__a.md", "b.md"):
                (src / n).write_text(n)
            names = g.make_zip(src, Path(d) / "1.zip")
            g.make_zip(src, Path(d) / "2.zip")
            self.assertEqual((Path(d) / "1.zip").read_bytes(), (Path(d) / "2.zip").read_bytes())
            self.assertEqual(names, ["MANIFEST.md", "b.md", "sub__a.md", "z.md"])
            self.assertTrue(g.verify_zip(Path(d) / "1.zip", names)["ok"])
            v = g.verify_zip(Path(d) / "1.zip", names + ["extra.md"])
            self.assertFalse(v["ok"])
            self.assertEqual(v["missing"], ["extra.md"])
            with zipfile.ZipFile(Path(d) / "1.zip") as z:
                self.assertTrue(all(not n.startswith("/") for n in z.namelist()))


class FlatNames(unittest.TestCase):
    """Protocol 2.1: `files` and `zip` hold flat, unique names; MANIFEST.md maps
    them back. Real git repositories, no `ah` needed (the packed shape is not
    involved)."""

    def two_checkouts(self, tmp: Path) -> dict:
        """RQ-like cluster: two checkouts, four README.md between them."""
        make_repo(tmp / "specs", {"README.md": "# s\n", "docs/README.md": "# sd\n", "a.md": "a\n"})
        make_repo(tmp / "code", {"README.md": "# c\n", "pkg/README.md": "# cp\n", "b.md": "b\n"})
        return cluster(files={"~/specs": [["README.md", 1], ["docs/README.md", 1], ["a.md", 1]],
                              "~/code": [["README.md", 1], ["pkg/README.md", 1], ["b.md", 1]]},
                       primer={"~/code": [["b.md", 1]]})

    def test_flat_name_function(self) -> None:
        self.assertEqual(g.flat_name("a/b/c.md"), "a__b__c.md")
        self.assertEqual(g.flat_name("c.md", "repo"), "repo__c.md")
        self.assertEqual(g.flat_name("a/b.md", "repo"), "repo__a__b.md")

    def test_four_readmes_become_four_names_and_manifest_maps_them(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            cl = self.two_checkouts(tmp)
            bundles = g.plan_cluster(cl, tmp)
            states = {b.name: g.checkout_state(b.checkout_path, b.paths) for b in bundles}
            names = g.make_files_dir(cl, bundles, states, tmp / "out")
            readmes = [n for n in names if n.endswith("README.md")]
            self.assertEqual(sorted(readmes), ["code__README.md", "code__pkg__README.md",
                                               "specs__README.md", "specs__docs__README.md"])
            # flat: nothing but files at the top level, MANIFEST.md first
            self.assertEqual(names[0], "MANIFEST.md")
            self.assertEqual([p.name for p in (tmp / "out").iterdir() if p.is_dir()], [])
            # every copy has its own source's bytes
            self.assertEqual((tmp / "out/specs__docs__README.md").read_text(), "# sd\n")
            self.assertEqual((tmp / "out/code__pkg__README.md").read_text(), "# cp\n")
            man = (tmp / "out/MANIFEST.md").read_text(encoding="utf-8")
            rows = {}
            for line in man.splitlines():
                cells = [c.strip().strip("`") for c in line.strip("|").split("|")]
                if len(cells) == 7 and cells[0] in ("primer", "review"):
                    rows[cells[1]] = cells
            self.assertEqual(set(rows), set(names) - {"MANIFEST.md"})
            role, flat, orig, repo, commit, _, _ = rows["specs__docs__README.md"]
            self.assertEqual((role, orig, repo), ("review", "docs/README.md", "specs"))
            self.assertEqual(commit, states["c1--specs"]["head"])
            self.assertEqual(rows["code__b.md"][0], "primer")
            self.assertIn("| Role | Name | Original path | Repository | Commit |", man)
            self.assertIn("prefixed by the repository name", man)

    def test_single_checkout_has_no_repository_prefix(self) -> None:
        (b,) = g.plan_cluster(cluster(files={"~/r/one": [["d/a.md", 1]]}, primer={}), Path("/h"))
        self.assertEqual(g.flat_names([b]), {("c1", "d/a.md"): "d__a.md"})

    def test_zip_is_the_same_flat_directory(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            cl = self.two_checkouts(tmp)
            bundles = g.plan_cluster(cl, tmp)
            states = {b.name: g.checkout_state(b.checkout_path, b.paths) for b in bundles}
            names = g.make_files_dir(cl, bundles, states, tmp / "out")
            g.make_zip(tmp / "out", tmp / "z.zip")
            self.assertTrue(g.verify_zip(tmp / "z.zip", names)["ok"])
            with zipfile.ZipFile(tmp / "z.zip") as z:
                self.assertEqual(z.read("specs__docs__README.md"), b"# sd\n")
                self.assertEqual(z.read("MANIFEST.md"), (tmp / "out/MANIFEST.md").read_bytes())
                self.assertFalse([n for n in z.namelist() if "/" in n])

    def test_collisions_are_refused(self) -> None:
        def flat(files):
            return g.flat_names(g.plan_cluster(cluster(files={"~/r/one": [[f, 1] for f in files]},
                                                      primer={}), Path("/h")))
        with self.assertRaises(g.BundleError) as e:
            flat(["a/b.md", "a__b.md"])  # different paths, same flat name
        self.assertIn("a__b.md", str(e.exception))
        with self.assertRaises(g.BundleError):
            flat(["README.md", "readme.md"])  # case-insensitive file systems
        with self.assertRaises(g.BundleError):
            flat(["MANIFEST.md"])  # would overwrite the manifest
        with self.assertRaises(g.BundleError):
            flat(["x/MANIFEST.md", "x__manifest.md"])  # differ only in case

    def test_collision_aborts_before_touching_the_directory(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            tmp = Path(d)
            make_repo(tmp / "r", {"a/b.md": "1\n", "a__b.md": "2\n"})
            cl = cluster(files={"~/r": [["a/b.md", 1], ["a__b.md", 1]]}, primer={})
            bundles = g.plan_cluster(cl, tmp)
            out = tmp / "out"
            out.mkdir()
            (out / "keep.txt").write_text("keep")
            with self.assertRaises(g.BundleError):
                g.make_files_dir(cl, bundles, {"c1": g.checkout_state(tmp / "r", [])}, out)
            self.assertTrue((out / "keep.txt").exists())

    def test_zip_verifier_rejects_nested_names(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            src = Path(d) / "s"
            (src / "sub").mkdir(parents=True)
            for n in ("MANIFEST.md", "sub/a.md"):
                (src / n).write_text(n)
            names = g.make_zip(src, Path(d) / "n.zip")
            v = g.verify_zip(Path(d) / "n.zip", names)
            self.assertFalse(v["ok"])
            self.assertEqual(v["nested"], ["sub/a.md"])


class SnapshotMode(unittest.TestCase):
    """Snapshot mode against a fixture whose working tree differs from the ref."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="genb-snap-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo = self.tmp / "repo"
        make_repo(self.repo, {"a.md": "# A at ref\n", "b.md": "# B at ref\n", "g.md": "# G\n",
                              "d/[x]*?.md": "# hostile\n", "L.milestones.org": "* led\n"})
        git(self.repo, "update-ref", "refs/remotes/origin/dev", "HEAD")
        self.first = subprocess.run(["git", "-C", str(self.repo), "rev-parse", "HEAD"],
                                    capture_output=True, text=True, check=True).stdout.strip()
        # The working tree moves on: a.md edited and committed, b.md deleted, a new
        # file added; the ref (origin/dev) stays at the first commit.
        (self.repo / "a.md").write_text("# A in the working tree\n", encoding="utf-8")
        (self.repo / "b.md").unlink()
        (self.repo / "later.md").write_text("# later\n", encoding="utf-8")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "second")
        self.cl = cluster(files={"~/repo": [["a.md", 1], ["b.md", 1], ["later.md", 1],
                                            ["gone.md", 1], ["d/[x]*?.md", 1],
                                            ["L.milestones.org", 1, "L"]]},
                          primer={"~/repo": [["g.md", 1]]})
        self.refs = {"~/repo": "origin/dev"}

    def snapshot(self):
        (b,) = g.plan_cluster(self.cl, self.tmp)
        dest = self.tmp / "tree"
        dest.mkdir()
        return b, g.read_snapshot(b, "origin/dev", dest), dest

    def test_reads_the_ref_not_the_working_tree_and_records_missing(self) -> None:
        b, snap, dest = self.snapshot()
        self.assertEqual(snap.commit, self.first)
        self.assertEqual((dest / "a.md").read_text(encoding="utf-8"), "# A at ref\n")
        self.assertEqual((dest / "b.md").read_text(encoding="utf-8"), "# B at ref\n")
        self.assertEqual((dest / "d/[x]*?.md").read_text(encoding="utf-8"), "# hostile\n")
        self.assertEqual(sorted(snap.missing), ["gone.md", "later.md"])
        self.assertTrue(all(r.startswith(g.MISSING_AT_REF) for r in snap.missing.values()))
        self.assertFalse((dest / "later.md").exists())
        self.assertNotIn("L.milestones.org", snap.files)  # ledgers never planned

    def test_blob_shas_match_git(self) -> None:
        _, snap, _ = self.snapshot()
        want = subprocess.run(["git", "-C", str(self.repo), "rev-parse", f"{self.first}:a.md"],
                              capture_output=True, text=True, check=True).stdout.strip()
        self.assertEqual(snap.files["a.md"], want)

    def test_header_has_every_provenance_field(self) -> None:
        _, snap, _ = self.snapshot()
        h = g.provenance_header("c1", [snap])
        for want in ("cluster: c1", "repository: ~/repo", "ref: origin/dev", f"commit: {self.first}",
                     "commit date: " + snap.date, g.GENERATOR_VERSION,
                     "snapshot of a ref, not a working tree",
                     f"  {snap.files['a.md'][:12]}  a.md", f"  {g.MISSING_AT_REF}  gone.md"):
            self.assertIn(want, h)
        self.assertNotIn(snap.files["a.md"][:13], h)  # first 12 characters only
        self.assertTrue(h.startswith("<!--") and h.endswith("-->\n"))
        self.assertEqual(h.count("-->"), 1)

    def test_header_cannot_close_its_own_comment(self) -> None:
        snap = g.Snapshot("b", "~/r", "origin/x-->y", "c" * 40, "2026-01-01T00:00:00+00:00",
                          {"p-->q.md\nz": "a" * 40})
        h = g.provenance_header("c", [snap])
        self.assertEqual(h.count("-->"), 1)
        self.assertEqual(len(h.splitlines()), len(g.provenance_header("c", [snap]).splitlines()))
        self.assertNotIn("p-->q", h)

    def test_unknown_ref_and_unmapped_checkout_are_errors(self) -> None:
        (b,) = g.plan_cluster(self.cl, self.tmp)
        with self.assertRaises(g.BundleError):
            g.read_snapshot(b, "origin/nope", self.tmp / "x")
        with self.assertRaises(g.BundleError):
            g.ref_for(b, {"~/other": "origin/dev"})
        self.assertEqual(g.ref_for(b, {"repo": "origin/dev"}), "origin/dev")  # basename match

    def test_load_refs_validates(self) -> None:
        good = self.tmp / "refs.json"
        good.write_text(json.dumps(self.refs), encoding="utf-8")
        self.assertEqual(g.load_refs(good), self.refs)
        for bad in ("[]", '{"a": 1}', '{"a": ""}'):
            good.write_text(bad, encoding="utf-8")
            with self.assertRaises(g.BundleError):
                g.load_refs(good)

    def test_pack_all_shapes_with_header_and_missing(self) -> None:
        if not AH:
            self.skipTest("ah not installed")
        before = subprocess.run(["git", "-C", str(self.repo), "status", "--porcelain=v2", "--branch"],
                                capture_output=True, text=True, check=True).stdout
        rep = g.pack_cluster_snapshot(self.cl, self.tmp / "out", self.refs, self.tmp,
                                      ah=AH, tmp_parent=self.tmp)
        (packed,) = rep["packed"].values()
        self.assertEqual(packed["returncode"], 0, packed)
        self.assertTrue(packed["verify"]["ok"], packed["verify"])
        self.assertEqual(packed["verify"]["found_once"], 4)  # g, a, b, hostile
        text = (self.tmp / "out/c1/packed/c1.md").read_text(encoding="utf-8")
        self.assertTrue(text.startswith("<!-- SNAPSHOT PROVENANCE"))
        self.assertIn("# A at ref", text)
        self.assertNotIn("working tree\n", text.split("-->", 1)[1])
        self.assertNotIn("later.md`", text.split("-->", 1)[1])  # no heading for a missing file
        self.assertEqual(rep["snapshots"]["c1"]["missing_at_ref"].keys(), {"gone.md", "later.md"})
        self.assertEqual(rep["snapshots"]["c1"]["commit"], self.first)
        # files + zip shapes: manifest carries the same block and lists the missing paths
        man = (self.tmp / "out/c1/files/MANIFEST.md").read_text(encoding="utf-8")
        self.assertTrue(man.startswith("<!-- cspell:disable -->\n<!-- SNAPSHOT PROVENANCE"))
        self.assertIn("Listed but missing at the ref", man)
        self.assertIn(f"{g.MISSING_AT_REF}  later.md", man)
        self.assertEqual((self.tmp / "out/c1/files/a.md").read_text(encoding="utf-8"), "# A at ref\n")
        self.assertTrue(rep["zip"]["verify"]["ok"], rep["zip"]["verify"])
        with zipfile.ZipFile(self.tmp / "out/c1/c1.zip") as z:
            self.assertEqual(z.read("MANIFEST.md").decode("utf-8"), man)
        # read-only on the checkout: same status, no fetch, no checkout
        after = subprocess.run(["git", "-C", str(self.repo), "status", "--porcelain=v2", "--branch"],
                               capture_output=True, text=True, check=True).stdout
        self.assertEqual(before, after)
        self.assertEqual((self.repo / "a.md").read_text(encoding="utf-8"), "# A in the working tree\n")
        self.assertEqual(list(self.tmp.glob("genb-snap-*")), [])  # temp tree removed

    def test_shapes_selection_and_all_missing_bundle(self) -> None:
        if not AH:
            self.skipTest("ah not installed")
        rep = g.pack_cluster_snapshot(self.cl, self.tmp / "out", self.refs, self.tmp, ah=AH,
                                      shapes=("packed",), tmp_parent=self.tmp)
        self.assertEqual(rep["files"], {})
        self.assertFalse((self.tmp / "out/c1/files").exists())
        cl2 = cluster(files={"~/repo": [["nothing.md", 1]]}, primer={})
        rep2 = g.pack_cluster_snapshot(cl2, self.tmp / "out2", self.refs, self.tmp, ah=AH,
                                       shapes=("packed",), tmp_parent=self.tmp)
        (v,) = rep2["packed"].values()
        self.assertFalse(v["verify"]["ok"])
        self.assertEqual(list(rep2["snapshots"]["c1"]["missing_at_ref"]), ["nothing.md"])
        self.assertFalse((self.tmp / "out2/c1/packed/c1.md").exists())
        with self.assertRaises(g.BundleError):
            g.pack_cluster_snapshot(self.cl, self.tmp / "o3", self.refs, self.tmp, shapes=("bogus",))

    def test_cli_snapshot_rev(self) -> None:
        if not AH:
            self.skipTest("ah not installed")
        table = self.tmp / "table.json"
        table.write_text(json.dumps({"clusters": [self.cl]}), encoding="utf-8")
        refs = self.tmp / "refs.json"
        refs.write_text(json.dumps(self.refs), encoding="utf-8")
        rc = g.main(["--table", str(table), "--home", str(self.tmp), "pack", "--cluster", "c1",
                     "--out-dir", str(self.tmp / "cli"), "--snapshot-rev", str(refs),
                     "--shapes", "packed", "--ah", AH, "--tmp-dir", str(self.tmp)])
        self.assertEqual(rc, 0)
        self.assertIn("SNAPSHOT PROVENANCE",
                      (self.tmp / "cli/c1/packed/c1.md").read_text(encoding="utf-8"))


class TableV2(unittest.TestCase):
    """Table v2 (schema spec-review-master-table/2) against a throw-away repo.

    The fixture repository has two commits; ``origin/dev`` points at the second
    while ``resolved_at`` pins the first, which is what a v2 table does after
    the mainline moved on. No mocks: real git, real ``ah`` for the packing ones.
    """

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="genb-v2-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo = self.tmp / "repo"
        make_repo(self.repo, {"a.md": "# A pinned\n", "g.md": "# G\n"})
        self.first = subprocess.run(["git", "-C", str(self.repo), "rev-parse", "HEAD"],
                                    capture_output=True, text=True, check=True).stdout.strip()
        (self.repo / "a.md").write_text("# A moved\n", encoding="utf-8")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-q", "-m", "second")
        git(self.repo, "update-ref", "refs/remotes/origin/dev", "HEAD")
        self.refs = {"~/repo": "origin/dev"}
        self.cl = self.v2cluster()

    def v2cluster(self, **kw) -> dict:
        c = cluster(files={"~/repo": [["a.md", 1]]}, primer={"~/repo": [["g.md", 1]]},
                    status="ready", blocked_reason=None, skip_reason=None,
                    unresolved_checkouts=[], needs_attention=False,
                    resolved_at=[{"repo": "~/repo", "ref": "origin/dev", "commit": self.first,
                                  "date": "2026-01-01T00:00:00+00:00"}])
        c.update(kw)
        return c

    def test_is_v2(self) -> None:
        self.assertTrue(g.is_v2({"schema": "spec-review-master-table/2"}))
        self.assertFalse(g.is_v2({"schema": "spec-review-master-table/1"}))
        self.assertFalse(g.is_v2({}))

    def test_packable_v2_reasons(self) -> None:
        self.assertIsNone(g.packable_v2(self.cl, self.refs))
        self.assertIsNone(g.packable_v2(self.v2cluster(needs_attention=True,
                                                       attention_reasons=["1 of 2 have no match"])))
        self.assertIn("blocked: waits", g.packable_v2(self.v2cluster(status="blocked", blocked_reason="waits")))
        self.assertIn("skip", g.packable_v2(self.v2cluster(status="skip", skip_reason="why")))
        self.assertIn("unresolved repository: ~/x",
                      g.packable_v2(self.v2cluster(unresolved_checkouts=["~/x"])))
        self.assertIn("no resolved_at entry", g.packable_v2(self.v2cluster(resolved_at=[])))
        self.assertIn("no ref for: ~/repo", g.packable_v2(self.cl, {"~/other": "origin/dev"}))
        self.assertIsNone(g.packable_v2(self.cl, {"repo": "origin/dev"}))  # basename match

    def test_pins_v2(self) -> None:
        self.assertEqual(g.pins_v2(self.cl), {"~/repo": self.first})
        self.assertEqual(g.pins_v2({}), {})

    def test_read_snapshot_pin_beats_moved_ref(self) -> None:
        (b,) = g.plan_cluster(self.cl, self.tmp)
        dest = self.tmp / "t1"
        dest.mkdir()
        snap = g.read_snapshot(b, "origin/dev", dest, pin=self.first)
        self.assertEqual(snap.commit, self.first)
        self.assertEqual((dest / "a.md").read_text(encoding="utf-8"), "# A pinned\n")
        self.assertNotEqual(snap.ref_moved_to, None)
        self.assertNotEqual(snap.ref_moved_to, self.first)
        dest2 = self.tmp / "t2"
        dest2.mkdir()
        tip = g.read_snapshot(b, "origin/dev", dest2)  # no pin: the tip
        self.assertEqual(tip.commit, snap.ref_moved_to)
        self.assertIsNone(tip.ref_moved_to)
        with self.assertRaises(g.BundleError):
            g.read_snapshot(b, "origin/dev", self.tmp / "t3", pin="0" * 40)

    def test_unpackable_cluster_is_refused_by_the_library(self) -> None:
        with self.assertRaises(g.BundleError):
            g.pack_cluster_snapshot(self.v2cluster(status="blocked", blocked_reason="x"),
                                    self.tmp / "o", self.refs, self.tmp, v2=True)

    def test_pack_v2_pinned_and_consistent(self) -> None:
        if not AH:
            self.skipTest("ah not installed")
        rep = g.pack_cluster_snapshot(self.cl, self.tmp / "out", self.refs, self.tmp, ah=AH,
                                      shapes=("packed",), tmp_parent=self.tmp, v2=True)
        self.assertEqual(rep["mode"], "snapshot-v2")
        self.assertFalse(rep["listing_inconsistent"])
        snap = rep["snapshots"]["c1"]
        self.assertEqual(snap["commit"], self.first)
        self.assertIsNotNone(snap["ref_moved_to"])
        (packed,) = rep["packed"].values()
        self.assertTrue(packed["verify"]["ok"], packed["verify"])
        text = (self.tmp / "out/c1/packed/c1.md").read_text(encoding="utf-8")
        self.assertIn(f"commit: {self.first}", text)
        self.assertIn("# A pinned", text)
        self.assertNotIn("# A moved", text)

    def test_listing_inconsistency_is_reported_not_dropped(self) -> None:
        if not AH:
            self.skipTest("ah not installed")
        cl = self.v2cluster(files={"~/repo": [["a.md", 1], ["ghost.md", 1]]})
        rep = g.pack_cluster_snapshot(cl, self.tmp / "out", self.refs, self.tmp, ah=AH,
                                      shapes=("packed",), tmp_parent=self.tmp, v2=True)
        self.assertTrue(rep["listing_inconsistent"])
        self.assertEqual(list(rep["snapshots"]["c1"]["missing_at_ref"]), ["ghost.md"])
        text = (self.tmp / "out/c1/packed/c1.md").read_text(encoding="utf-8")
        self.assertIn(f"{g.MISSING_AT_REF}  ghost.md", text)

    def test_cli_v2_skips_with_reason_and_takes_tier_list(self) -> None:
        if not AH:
            self.skipTest("ah not installed")
        import contextlib
        import io
        blocked = self.v2cluster(name="c2", tier="B", status="blocked", blocked_reason="waits")
        unres = self.v2cluster(name="c3", tier="B", unresolved_checkouts=["~/x"])
        other = self.v2cluster(name="c4", tier="C")
        table = self.tmp / "t.json"
        table.write_text(json.dumps({"schema": "spec-review-master-table/2",
                                     "clusters": [self.cl, blocked, unres, other]}), encoding="utf-8")
        refs = self.tmp / "refs.json"
        refs.write_text(json.dumps(self.refs), encoding="utf-8")
        argv = ["--table", str(table), "--home", str(self.tmp), "pack", "--tier", "A,B",
                "--out-dir", str(self.tmp / "cli"), "--shapes", "packed", "--ah", AH,
                "--tmp-dir", str(self.tmp)]
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(g.main(argv + ["--snapshot-rev", str(refs)]), 0)
        lines = out.getvalue().splitlines()
        self.assertIn("c1: ok", lines)
        self.assertTrue(any(l.startswith("c2: SKIPPED") and "waits" in l for l in lines), lines)
        self.assertTrue(any(l.startswith("c3: SKIPPED") and "unresolved" in l for l in lines), lines)
        self.assertFalse(any(l.startswith("c4") for l in lines))  # tier C not selected
        self.assertFalse((self.tmp / "cli/c2").exists())
        # a v2 table without --snapshot-rev is refused (never a working tree)
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            self.assertEqual(g.main(argv), 2)
        self.assertIn("--snapshot-rev", err.getvalue())


class CommittedTable(unittest.TestCase):
    def test_tier_a_patterns_resolve_in_real_checkouts(self) -> None:
        table = json.loads(g.TABLE.read_text(encoding="utf-8"))
        bundles = g.plan(table, tier="A")
        if not all(b.checkout_path.is_dir() for b in bundles):
            self.skipTest("campaign checkouts absent on this machine")
        self.assertEqual(len(bundles), 4)  # 3 pilots, one of them spans two checkouts
        for b in bundles:
            self.assertEqual(g.check_patterns(b), [], b.name)
        tomllib.loads(g.render_toml(bundles))


if __name__ == "__main__":
    unittest.main(verbosity=2)
