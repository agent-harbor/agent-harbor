# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore blake3 reprostored gpgsign srcs
"""Tests for planted.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_planted.py

Mocks: none. The synthetic-repository tests build throw-away real git
repositories (the code under test reads the source through `git show`). The
last class runs the real six defects against the reprobuild-specs checkout on
this machine at the commit the v2 master table pins, writing under a temporary
directory only, and skips itself where the checkout (or the pinned commit) is
absent.
"""

import dataclasses
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import planted as p  # noqa: E402

HOME = Path(os.environ.get("CAMPAIGN_HOME", str(Path.home())))
REAL_SOURCE = HOME / "m/dev/reprobuild-specs"


def git(root: Path, *args: str) -> None:
    subprocess.run(["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
                    "-c", "commit.gpgsign=false", *args], check=True, capture_output=True)


def make_repo(root: Path, files: dict[str, str]) -> str:
    root.mkdir(parents=True)
    git(root, "init", "-q")
    for n, t in files.items():
        (root / n).parent.mkdir(parents=True, exist_ok=True)
        (root / n).write_bytes(t.encode("utf-8"))
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "init")
    return subprocess.run(["git", "-C", str(root), "rev-parse", "HEAD"], capture_output=True,
                          text=True, check=True).stdout.strip()


A = ("# A\n\n## Limits\n\nThe grace period is 5 minutes.\n\nShards use two hex chars.\n\n"
     "## Open\n\nDefault grace is five minutes, as above.\n")
B = "# B\n\n## Roots\n\nKinds: profile, workspace.\nSocket: /run/x.sock\n"
FILES = {"a.md": A, "b.md": B, "c.md": "# C\n\nuntouched é— text\n"}
DEFECTS = (
    p.Defect("T1", "within", "a.md", "The grace period is 5 minutes.", "The grace period is 30 seconds.",
             "a.md", "Default grace is five minutes", "same file contradiction"),
    p.Defect("T2", "within", "a.md", "two hex chars", "four hex chars",
             "a.md", "## Open", "second within-file"),
    p.Defect("T3", "cross", "b.md", "Kinds: profile, workspace.", "Kinds: profile, project.",
             "a.md", "# A", "cross-file"),
)
NAMES = ("a.md", "b.md", "c.md")


class Synthetic(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="planted-"))
        self.addCleanup(__import__("shutil").rmtree, self.tmp, True)
        self.commit = make_repo(self.tmp / "src", FILES)
        self.src, self.out = self.tmp / "src", self.tmp / "out"

    def build(self, defects=DEFECTS) -> dict:
        return p.build(self.src, self.out, files=NAMES, defects=defects)

    def test_build_and_verify_roundtrip(self) -> None:
        key = self.build()
        self.assertEqual(key["source_commit"], self.commit)
        self.assertEqual([d["id"] for d in key["defects"]], ["T1", "T2", "T3"])
        t1 = key["defects"][0]
        self.assertEqual((t1["file"], t1["section"], t1["line"]), ("a.md", "## Limits", 5))
        self.assertEqual(key["expected_hunks"], 3)
        self.assertEqual(key["defects"][2]["counterpart_section"], "# A")
        self.assertEqual((self.out / "files/c.md").read_bytes(), FILES["c.md"].encode("utf-8"))
        self.assertIn("30 seconds", (self.out / "files/a.md").read_text())
        self.assertEqual([f["changed"] for f in key["files"]], [True, True, False])
        diff = (self.out / "planted.diff").read_text()
        self.assertEqual(sum(1 for ln in diff.splitlines() if ln.startswith("@@")), 3)
        self.assertEqual(p.verify(self.src, self.out), [])

    def test_build_is_deterministic(self) -> None:
        self.build()
        first = {n.name: n.read_bytes() for n in self.out.rglob("*") if n.is_file()}
        self.build()
        self.assertEqual(first, {n.name: n.read_bytes() for n in self.out.rglob("*") if n.is_file()})

    def test_source_is_read_from_git_not_the_working_tree(self) -> None:
        (self.src / "a.md").write_text("DIRTY\n", encoding="utf-8")  # uncommitted edit
        self.build()
        self.assertEqual(p.verify(self.src, self.out), [])
        self.assertTrue((self.src / "a.md").read_text() == "DIRTY\n")  # and never written to

    def test_hunk_count_helper(self) -> None:
        self.assertEqual(len(p.hunks(A, A.replace("5 minutes", "6 minutes"))), 1)
        adjacent = "x\ny\nz\n"
        self.assertEqual(len(p.hunks(adjacent, "x\nY\nZ\n")), 1)  # adjacent lines: one hunk
        far = A.replace("5 minutes", "6 minutes").replace("as above", "as before")
        self.assertEqual(len(p.hunks(A, far)), 2)
        two = A.replace("5 minutes", "6 minutes").replace("two hex", "four hex")
        self.assertEqual(len(p.hunks(A, two)), 2)

    def tamper(self, name: str, old: str, new: str) -> None:
        f = self.out / "files" / name
        f.write_text(f.read_text(encoding="utf-8").replace(old, new, 1), encoding="utf-8")

    def test_verify_catches_an_extra_edit(self) -> None:
        self.build()
        self.tamper("c.md", "untouched", "touched")
        bad = p.verify(self.src, self.out)
        self.assertTrue(any("c.md: copy does not match" in b for b in bad), bad)
        self.assertTrue(any("c.md:" in b and "hunk" in b for b in bad), bad)

    def test_verify_catches_an_extra_edit_even_if_the_key_hash_is_updated(self) -> None:
        self.build()
        self.tamper("c.md", "untouched", "touched")
        kp = self.out / "ground-truth.json"
        key = json.loads(kp.read_text())
        import hashlib
        for f in key["files"]:
            if f["name"] == "c.md":
                f["copy_sha256"] = hashlib.sha256((self.out / "files/c.md").read_bytes()).hexdigest()
                f["changed"] = True
        kp.write_text(json.dumps(key))
        bad = p.verify(self.src, self.out)
        self.assertTrue(any("hunk matches 0 recorded defects" in b for b in bad), bad)
        self.assertTrue(any("copy has 4 hunks" in b for b in bad), bad)

    def test_verify_catches_a_missing_or_changed_defect(self) -> None:
        self.build()
        self.tamper("a.md", "30 seconds", "5 minutes")  # defect silently undone
        bad = p.verify(self.src, self.out)
        self.assertTrue(any("T1: matched by 0 hunks" in b for b in bad), bad)
        self.build()
        self.tamper("a.md", "30 seconds", "45 seconds")  # defect edited differently
        self.assertTrue(p.verify(self.src, self.out))

    def test_verify_catches_source_drift_and_extra_files(self) -> None:
        self.build()
        (self.out / "files/extra.md").write_text("x")
        self.assertTrue(any("files/ holds" in b for b in p.verify(self.src, self.out)))
        (self.out / "files/extra.md").unlink()
        # the key records a commit; a different commit's content is detected by hash
        key = json.loads((self.out / "ground-truth.json").read_text())
        make_second = self.src / "a.md"
        make_second.write_text(A + "more\n", encoding="utf-8")
        git(self.src, "commit", "-qam", "second")
        self.assertEqual(p.verify(self.src, self.out), [])  # pinned to the recorded commit
        key["source_commit"] = p.head_commit(self.src)
        (self.out / "ground-truth.json").write_text(json.dumps(key))
        self.assertTrue(any("source hash" in b for b in p.verify(self.src, self.out)))

    def test_verify_reports_unreadable_or_foreign_key(self) -> None:
        self.assertIn("cannot read ground-truth.json", p.verify(self.src, self.out)[0])
        self.build()
        key = json.loads((self.out / "ground-truth.json").read_text())
        key["schema"] = "other"
        (self.out / "ground-truth.json").write_text(json.dumps(key))
        self.assertIn("unknown schema", p.verify(self.src, self.out)[0])

    def test_verify_checks_the_diff_file(self) -> None:
        self.build()
        (self.out / "planted.diff").write_text("")
        self.assertTrue(any("planted.diff" in b for b in p.verify(self.src, self.out)))

    def test_apply_refuses_ambiguous_or_invisible_edits(self) -> None:
        srcs = {n: t for n, t in FILES.items()}
        d = DEFECTS[0]
        with self.assertRaises(p.PlantedError):  # original absent
            p.apply_defects(srcs, (dataclasses.replace(d, original="nope"),))
        with self.assertRaises(p.PlantedError):  # original occurs twice
            p.apply_defects({**srcs, "a.md": A + A}, (d,))
        with self.assertRaises(p.PlantedError):  # replacement already in the source
            p.apply_defects(srcs, (dataclasses.replace(d, replacement="Default grace"),))
        with self.assertRaises(p.PlantedError):  # unknown file
            p.apply_defects(srcs, (dataclasses.replace(d, file="zzz.md"),))
        with self.assertRaises(p.PlantedError):  # counterpart on the edited line
            p.apply_defects(srcs, (dataclasses.replace(d, counterpart_text="grace period is"),))
        with self.assertRaises(p.PlantedError):  # duplicate ids
            p.apply_defects(srcs, (d, d))
        with self.assertRaises(p.PlantedError):  # no-op edit
            p.apply_defects(srcs, (dataclasses.replace(d, replacement=d.original),))

    def test_unknown_commit_and_non_repo(self) -> None:
        with self.assertRaises(p.PlantedError):
            p.build(self.src, self.out, commit="0" * 40, files=NAMES, defects=DEFECTS)
        with self.assertRaises(p.PlantedError):
            p.build(self.tmp, self.out, files=NAMES, defects=DEFECTS)

    def test_manifest_is_small_deterministic_and_carries_no_defect_text(self) -> None:
        self.build()
        dest = self.tmp / "inputs" / "planted-manifest.json"
        m = p.write_manifest(self.out, dest)
        self.assertEqual(json.loads(dest.read_text()), m)
        self.assertEqual(m["source_commit"], self.commit)
        self.assertEqual([f["changed"] for f in m["files"]], [True, True, False])
        self.assertEqual(m["hunks"], 3)
        self.assertEqual([d["id"] for d in m["defects"]], ["T1", "T2", "T3"])
        text = dest.read_text()
        for d in DEFECTS:  # the answers stay out of the committable file
            self.assertNotIn(d.original, text)
            self.assertNotIn(d.replacement, text)
        self.assertEqual(m["planted_diff_sha256"],
                         __import__("hashlib").sha256((self.out / "planted.diff").read_bytes()).hexdigest())
        before = dest.read_bytes()
        self.build()
        p.write_manifest(self.out, dest)
        self.assertEqual(dest.read_bytes(), before)
        self.assertEqual(p.verify(self.src, self.out, dest), [])

    def test_verify_catches_a_manifest_that_does_not_describe_the_copy(self) -> None:
        self.build()
        dest = self.tmp / "m.json"
        p.write_manifest(self.out, dest)
        m = json.loads(dest.read_text())
        m["hunks"] = 7
        dest.write_text(json.dumps(m))
        self.assertTrue(any("does not describe" in b for b in p.verify(self.src, self.out, dest)))
        self.assertTrue(any("cannot read" in b for b in p.verify(self.src, self.out, self.tmp / "no.json")))

    def test_load_copy_and_blob_ids_match_git(self) -> None:
        key = self.build()
        copy = p.load_copy(self.out)
        self.assertEqual(sorted(copy), sorted(NAMES))
        self.assertEqual(copy["c.md"], FILES["c.md"].encode("utf-8"))
        for f in key["files"]:
            git_id = subprocess.run(["git", "-C", str(self.src), "rev-parse", f"{self.commit}:{f['name']}"],
                                    capture_output=True, text=True, check=True).stdout.strip()
            self.assertEqual(f["source_blob"], git_id)
            self.assertEqual(f["copy_blob"], p.blob_sha1(copy[f["name"]]))
        with self.assertRaises(p.PlantedError):
            p.load_copy(self.tmp / "nothing")

    def test_nested_paths_are_kept_as_directories(self) -> None:
        make = self.tmp / "nested"
        make_repo(make, {"spec/a.md": A, "spec/sub/b.md": B})
        defects = (dataclasses.replace(DEFECTS[0], file="spec/a.md", counterpart_file="spec/a.md"),)
        out = self.tmp / "nested-out"
        p.build(make, out, files=("spec/a.md", "spec/sub/b.md"), defects=defects)
        self.assertTrue((out / "files/spec/sub/b.md").is_file())
        self.assertEqual(p.verify(make, out), [])

    def test_pinned_commit_comes_from_the_table(self) -> None:
        table = self.tmp / "t.json"
        table.write_text(json.dumps({"clusters": [
            {"name": "x", "resolved_at": [{"repo": "~/r", "commit": "ab" * 20}]},
            {"name": "two", "resolved_at": [{"commit": "a" * 40}, {"commit": "b" * 40}]}]}))
        self.assertEqual(p.pinned_commit(table, "x"), "ab" * 20)
        for bad in ("two", "missing"):
            with self.assertRaises(p.PlantedError):
                p.pinned_commit(table, bad)
        with self.assertRaises(p.PlantedError):
            p.pinned_commit(self.tmp / "none.json", "x")

    def test_cli(self) -> None:
        run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "planted.py"), *a],
                                        capture_output=True, text=True)
        r = run("verify", "--source", str(self.src), "--out", str(self.out))
        self.assertEqual(r.returncode, 1)  # nothing built yet: key unreadable
        self.build()
        r = run("verify", "--source", str(self.src), "--out", str(self.out))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        r = run("build", "--source", str(self.tmp), "--out", str(self.tmp / "o2"),
                "--commit", "0" * 40)
        self.assertEqual(r.returncode, 2)


class DefectTable(unittest.TestCase):
    def test_six_defects_three_and_three(self) -> None:
        self.assertEqual(len(p.DEFECTS), 6)
        self.assertEqual([d.kind for d in p.DEFECTS], ["within"] * 3 + ["cross"] * 3)
        self.assertEqual({d.file for d in p.DEFECTS if d.kind == "within"}, {p.ESL})
        cross = [d for d in p.DEFECTS if d.kind == "cross"]
        self.assertEqual({(d.file, d.counterpart_file) for d in cross}, {(p.NRE, p.ESL)})
        for d in p.DEFECTS:
            self.assertNotEqual(d.original, d.replacement)
            self.assertGreater(len(d.why), 40)
            # nothing marks a defect: no marker words in the planted text
            self.assertNotRegex(d.replacement, r"(?i)planted|defect|todo|fixme|xxx|bug")
        self.assertEqual(len({d.id for d in p.DEFECTS}), 6)

    def test_the_nine_files_are_the_rs_cluster_of_table_v2(self) -> None:
        table = json.loads((HERE.parent / "master-table-v2.json").read_text(encoding="utf-8"))
        (rs,) = [c for c in table["clusters"] if c["name"] == p.CLUSTER]
        (entries,) = rs["files"].values()
        spec = sorted(e[0] for e in entries if "L" not in (e[2] if len(e) > 2 else ""))
        self.assertEqual(sorted(p.RS_FILES), spec)
        self.assertEqual(len(p.RS_FILES), 9)
        primer = {e[0] for entries in rs["primer"].values() for e in entries}
        self.assertFalse(primer & set(p.RS_FILES))  # the primer is not planted

    def test_the_manifest_lives_where_layout_says(self) -> None:
        L = p.layout.Layout(Path("/x/experiment"), Path("/x/bulk"))
        self.assertEqual(L.planted_manifest, Path("/x/experiment/inputs/planted-manifest.json"))


@unittest.skipUnless(REAL_SOURCE.is_dir(), "reprobuild-specs checkout absent on this machine")
class RealSpecs(unittest.TestCase):
    """The real nine files at the commit the v2 table pins (never the working tree)."""

    def test_real_build_has_exactly_six_hunks(self) -> None:
        commit = p.pinned_commit(HERE.parent / "master-table-v2.json")
        try:
            p.source_bytes(REAL_SOURCE, commit, p.ESL)
        except p.PlantedError as e:
            self.skipTest(str(e))
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "planted"
            key = p.build(REAL_SOURCE, out, commit)
            manifest = Path(d) / "inputs" / "planted-manifest.json"
            p.write_manifest(out, manifest)
            self.assertEqual(p.verify(REAL_SOURCE, out, manifest), [])
            diff = (out / "planted.diff").read_text(encoding="utf-8")
            self.assertEqual(sum(1 for ln in diff.splitlines() if ln.startswith("@@")), 6)
            self.assertEqual(len(key["files"]), 9)
            self.assertEqual(key["expected_hunks"], 6)
            self.assertEqual(sum(f["changed"] for f in key["files"]), 2)
            self.assertEqual(sorted(f["name"] for f in key["files"] if f["changed"]), [p.ESL, p.NRE])
            self.assertEqual(sorted(x.relative_to(out / "files").as_posix()
                                    for x in (out / "files").rglob("*") if x.is_file()),
                             sorted(p.RS_FILES))
            self.assertEqual(sum(1 for r in key["defects"] if r["kind"] == "within"), 3)

    def test_the_working_tree_is_never_read(self) -> None:
        # Every byte comes from `git show <commit>:<path>`; prove it by reading a path the
        # working tree may not have at that commit's content: the blob id must match git's.
        commit = p.pinned_commit(HERE.parent / "master-table-v2.json")
        try:
            raw = p.source_bytes(REAL_SOURCE, commit, p.NRE)
        except p.PlantedError as e:
            self.skipTest(str(e))
        git_id = subprocess.run(["git", "-C", str(REAL_SOURCE), "rev-parse", f"{commit}:{p.NRE}"],
                                capture_output=True, text=True, check=True).stdout.strip()
        self.assertEqual(p.blob_sha1(raw), git_id)

    def test_cli_build_and_verify_with_root(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "planted.py"), *a],
                                            capture_output=True, text=True)
            exp = Path(d) / "experiment"
            r = run("build", "--source", str(REAL_SOURCE), "--out", str(Path(d) / "o"), "--root", str(exp))
            if r.returncode == 2 and "failed" in r.stderr:
                self.skipTest(r.stderr.strip())
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertTrue((exp / "inputs" / "planted-manifest.json").is_file())
            r = run("verify", "--source", str(REAL_SOURCE), "--out", str(Path(d) / "o"), "--root", str(exp))
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
