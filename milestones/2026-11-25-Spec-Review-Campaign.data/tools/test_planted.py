# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore blake3 reprostored gpgsign srcs
"""Tests for planted.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_planted.py

Mocks: none. The synthetic-repository tests build throw-away real git
repositories (the code under test reads the source through `git show`). The
last class runs the real six defects against the reprobuild-specs checkout on
this machine, writing under a temporary directory only, and skips itself where
the checkout (or the recorded commit) is absent.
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

    def test_cli(self) -> None:
        run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "planted.py"), *a],
                                        capture_output=True, text=True)
        r = run("verify", "--source", str(self.src), "--out", str(self.out))
        self.assertEqual(r.returncode, 1)  # nothing built yet: key unreadable
        self.build()
        r = run("verify", "--source", str(self.src), "--out", str(self.out))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        r = run("build", "--source", str(self.tmp), "--out", str(self.tmp / "o2"))
        self.assertEqual(r.returncode, 2)


class DefectTable(unittest.TestCase):
    def test_six_defects_three_and_three(self) -> None:
        self.assertEqual(len(p.DEFECTS), 6)
        self.assertEqual([d.kind for d in p.DEFECTS], ["within"] * 3 + ["cross"] * 3)
        self.assertEqual({d.file for d in p.DEFECTS if d.kind == "within"}, {p.CAS})
        cross = [d for d in p.DEFECTS if d.kind == "cross"]
        self.assertEqual({(d.file, d.counterpart_file) for d in cross}, {(p.DAEMON, p.CAS)})
        for d in p.DEFECTS:
            self.assertNotEqual(d.original, d.replacement)
            self.assertGreater(len(d.why), 40)
            # nothing marks a defect: no marker words in the planted text
            self.assertNotRegex(d.replacement, r"(?i)planted|defect|todo|fixme|xxx|bug")
        self.assertEqual(len({d.id for d in p.DEFECTS}), 6)

    def test_the_seven_files_are_the_rs_cluster(self) -> None:
        table = json.loads((HERE.parent / "master-table.json").read_text(encoding="utf-8"))
        (rs,) = [c for c in table["clusters"] if c["name"] == "rb-store-and-local-caching"]
        (entries,) = rs["files"].values()
        spec = sorted(e[0] for e in entries if "L" not in (e[2] if len(e) > 2 else ""))
        self.assertEqual(sorted(p.RS_FILES), spec)


@unittest.skipUnless(REAL_SOURCE.is_dir(), "reprobuild-specs checkout absent on this machine")
class RealSpecs(unittest.TestCase):
    def test_real_build_has_exactly_six_hunks(self) -> None:
        try:
            p.source_bytes(REAL_SOURCE, p.head_commit(REAL_SOURCE), p.CAS)
        except p.PlantedError as e:
            self.skipTest(str(e))
        with tempfile.TemporaryDirectory() as d:
            out = Path(d) / "planted"
            try:
                key = p.build(REAL_SOURCE, out)
            except p.PlantedError as e:
                # The spec text moved on at HEAD; the key is pinned to a commit instead.
                self.skipTest(f"defects no longer apply at HEAD: {e}")
            self.assertEqual(p.verify(REAL_SOURCE, out), [])
            diff = (out / "planted.diff").read_text(encoding="utf-8")
            self.assertEqual(sum(1 for ln in diff.splitlines() if ln.startswith("@@")), 6)
            self.assertEqual(len(key["files"]), 7)
            self.assertEqual(key["expected_hunks"], 6)
            self.assertEqual(sum(f["changed"] for f in key["files"]), 2)
            self.assertEqual(sorted(f.name for f in (out / "files").iterdir()), sorted(p.RS_FILES))


if __name__ == "__main__":
    unittest.main(verbosity=2)
