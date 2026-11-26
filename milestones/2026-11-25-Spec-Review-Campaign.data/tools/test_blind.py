# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore unzipped unpack unpacked runquota readmes gpgsign normalise nosuchfile
"""Tests for blind.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_blind.py

Mocks: none. No real review answers exist yet, so every answer here is a
synthetic one written for these tests: three answers for one cluster, one in
the voice of each delivery shape (packed file, separate files, zip), each full
of the shape-revealing words and path forms the script must remove. The
manifest is built by the real `gen_bundles.make_files_dir` from throw-away git
repositories, so the parser is tested against the generator's actual output.
The leak-test statistics are compared with an independent computation
(`math.comb` sums written out in the test) and with the protocol's stated
p-values (17 of 30: about 0.007; 15 of 30: about 0.04).
"""

import random
import subprocess
import sys
import tempfile
import unittest
from math import comb
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import blind as b  # noqa: E402
import gen_bundles as g  # noqa: E402


def git(root: Path, *args: str) -> None:
    subprocess.run(["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
                    "-c", "commit.gpgsign=false", *args], check=True, capture_output=True)


def make_repo(root: Path, files: dict[str, str]) -> None:
    root.mkdir(parents=True)
    git(root, "init", "-q")
    for rel, text in files.items():
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "init")


def real_manifest_text(tmp: Path) -> str:
    """MANIFEST.md of a two-repository cluster with four README.md files."""
    make_repo(tmp / "specs", {"README.md": "# s\n", "docs/Store.md": "# st\n", "Glossary.md": "# g\n"})
    make_repo(tmp / "code", {"README.md": "# c\n", "libs/ipc/README.md": "# i\n", "libs/db/README.md": "# d\n"})
    cl = {"name": "RQC", "persona": "p", "rationale": "r", "tier": "A", "wave": "w",
          "files": {"~/specs": [["README.md", 1], ["docs/Store.md", 1]],
                    "~/code": [["README.md", 1], ["libs/ipc/README.md", 1], ["libs/db/README.md", 1]]},
          "primer": {"~/specs": [["Glossary.md", 1]]}}
    bundles = g.plan_cluster(cl, tmp)
    states = {x.name: g.checkout_state(x.checkout_path, x.paths) for x in bundles}
    g.make_files_dir(cl, bundles, states, tmp / "files")
    return (tmp / "files/MANIFEST.md").read_text(encoding="utf-8")


EXTERNALS = "\n## External dependencies I could not verify\n\n- The scheduler spec: I would need its lease table.\n- `quota.md`: the full file.\n"

RAW_P = """Here is my review of the packed file. I read every file listed in MANIFEST.md.

1. **HIGH** / `## libs/ipc/README.md` section "Framing" of the packed document / The frame length is unbounded. / Scenario: a 4 GiB length. / Fix: cap it.
2. **MEDIUM** / specs/docs/Store.md :: 3.2 Eviction / Eviction races the writer. / Scenario: two readers. / Fix: lock.
3. **LOW** / README.md (top of the packed file) / Vague title. / Scenario: none. / Fix: rename.
""" + EXTERNALS + "\nLet me know if you want me to expand on any of these.\n"

RAW_F = """Review. I can see 6 files attached; I opened each attachment.

### Finding 1 - HIGH
**Location (file + section):** files/code__libs__ipc__README.md, section Framing
**Problem:** The frame length is unbounded. A Python script I ran confirms it.

### Finding 2 - MEDIUM
**Location:** specs__docs__Store.md, 3.2 Eviction
**Problem:** Eviction races the writer.
""" + EXTERNALS

RAW_Z = """I unzipped archive.zip and extracted 6 files.

HIGH / inputs/unpacked/code__libs__ipc__README.md - section "Framing" / The frame length is unbounded. / Scenario / Fix
MEDIUM / docs/Store.md (Eviction) / Eviction races the writer. / Scenario / Fix
""" + EXTERNALS

LEAKY = (r"(?i)\b(zip\w*|unzip\w*|archive\w*|unpack\w*|extract\w*|attach\w*|packed|bundle\w*|members?|python)\b"
         r"|MANIFEST\.md|files/|review\.md|pasted text|__|\bI ran\b|\b\d+ files\b")


class Manifest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="blind-"))
        self.addCleanup(__import__("shutil").rmtree, self.tmp, True)
        self.m = b.parse_manifest(real_manifest_text(self.tmp))

    def test_parse_real_generator_output(self) -> None:
        self.assertEqual(len(self.m.entries), 6)
        self.assertTrue(self.m.multi_repo)
        flats = {e.flat for e in self.m.entries}
        self.assertIn("code__libs__ipc__README.md", flats)
        self.assertEqual(sum(e.flat.endswith("README.md") for e in self.m.entries), 4)
        e = next(e for e in self.m.entries if e.flat == "specs__Glossary.md")
        self.assertEqual((e.role, e.original, e.repository), ("primer", "Glossary.md", "specs"))
        self.assertEqual(self.m.canonical(e), "specs/Glossary.md")

    def test_parse_rejects_other_text(self) -> None:
        with self.assertRaises(b.BlindError):
            b.parse_manifest("# Manifest\n\n| Role | Path |\n| --- | --- |\n| review | `a.md` |\n")
        with self.assertRaises(b.BlindError):
            b.parse_manifest("| Role | Name | Original path | Repository | Commit | Bytes | Est. tokens |\n")

    def test_resolution_forms(self) -> None:
        r = lambda s: b.normalise_location(s, self.m)
        for raw in ("`code__libs__ipc__README.md` section Framing", "files/code__libs__ipc__README.md, section Framing",
                    "code/libs/ipc/README.md :: Framing", "inputs/unpacked/code__libs__ipc__README.md - section \"Framing\"",
                    "libs/ipc/README.md (Framing)", "Section Framing of libs/ipc/README.md",
                    "## libs/ipc/README.md section Framing"):
            canon, ok, _ = r(raw)
            self.assertTrue(ok, raw)
            self.assertEqual(canon.split(" :: ")[0], "code/libs/ipc/README.md", raw)
            self.assertIn("Framing", canon.split(" :: ")[1], raw)

    def test_ambiguous_or_unknown_is_unresolved(self) -> None:
        canon, ok, _ = b.normalise_location("README.md (top of the packed file)", self.m)
        self.assertFalse(ok)  # README.md exists in two repositories
        self.assertTrue(canon.startswith("UNRESOLVED :: "))
        self.assertNotIn("packed", canon)
        canon, ok, _ = b.normalise_location("the attached archive, section 2", self.m)
        self.assertFalse(ok)
        self.assertEqual(canon, "UNRESOLVED :: the [X] [X], section 2")
        canon, ok, _ = b.normalise_location("nosuchfile.md section 1", self.m)
        self.assertFalse(ok)

    def test_second_file_recorded_not_resolved(self) -> None:
        canon, ok, extra = b.normalise_location("docs/Store.md and code/libs/db/README.md, Eviction", self.m)
        self.assertTrue(ok)
        self.assertTrue(canon.startswith("specs/docs/Store.md :: "))
        self.assertEqual(extra, ["code/libs/db/README.md"])

    def test_single_repository_manifest_uses_bare_paths(self) -> None:
        m = b.parse_manifest(
            "| Role | Name | Original path | Repository | Commit | Bytes | Est. tokens |\n"
            "| --- | --- | --- | --- | --- | ---: | ---: |\n"
            "| review | `specs__A.md` | `specs/A.md` | repo | `abc` | 1 | 1 |\n")
        self.assertEqual(b.normalise_location("specs__A.md s1", m)[0], "specs/A.md :: s1")
        self.assertEqual(b.normalise_location("specs/A.md s1", m)[0], "specs/A.md :: s1")
        self.assertEqual(b.normalise_location("A.md s1", m)[0], "specs/A.md :: s1")


class Scrub(unittest.TestCase):
    def test_words_and_artefacts(self) -> None:
        cases = {
            "I ran a script": "[X] a script",
            "I unzipped archive.zip and unpacked it": "I [X] [X] and [X] it",
            "see the attached attachments": "see the [X] [X]",
            "Extracted, extracting and extraction": "[X], [X] and extraction",
            "in packed.md and review.md": "in [X] and [X]",
            "Pasted text had 13 files": "[X] had [X]",
            "thirteen documents were listed": "[X] were listed",
            "a team member bundles things; Python": "a team [X] [X] things; [X]",
            "could not open the file": "[X] the file",
            "Unpacked-Spec.md and Spec-Review.md": "[X]-Spec.md and Spec-Review.md",
            "profiles/x.md and specs/files/x.md stay": "profiles/x.md and specs/files/x.md stay",
        }
        for src, want in cases.items():
            self.assertEqual(b.scrub_text(src)[0], want, src)

    def test_manifest_paths_survive_even_with_listed_words_in_their_names(self) -> None:
        m = b.parse_manifest(
            "| Role | Name | Original path | Repository | Commit | Bytes | Est. tokens |\n"
            "| --- | --- | --- | --- | --- | ---: | ---: |\n"
            "| review | `Unpacked-Spec.md` | `Unpacked-Spec.md` | r | `a` | 1 | 1 |\n"
            "| review | `x__Archive-Format.md` | `x/Archive-Format.md` | r | `a` | 1 | 1 |\n")
        got, _ = b.scrub_text("Unpacked-Spec.md and files/x__Archive-Format.md; the archive is unpacked", m)
        self.assertEqual(got, "Unpacked-Spec.md and x/Archive-Format.md; the [X] is [X]")

    def test_changes_are_recorded(self) -> None:
        _, ch = b.scrub_text("I ran Python", line_no=7)
        self.assertEqual(ch, [(7, "phrase", "I ran", "[X]"), (7, "word", "Python", "[X]")])


class OneAnswer(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="blind-"))
        self.addCleanup(__import__("shutil").rmtree, self.tmp, True)
        self.m = b.parse_manifest(real_manifest_text(self.tmp))

    def test_three_shapes_look_alike(self) -> None:
        outs = {k: b.blind_answer(f"RQC-{k}-CG-r1", raw, self.m)
                for k, raw in (("P", RAW_P), ("F", RAW_F), ("Z", RAW_Z))}
        for k, o in outs.items():
            self.assertNotRegex(o.text, LEAKY, k)
            self.assertTrue(o.text.rstrip().endswith("- `quota.md`: the full file."), k)
            self.assertNotIn("Let me know", o.text)
            self.assertNotIn("Here is my review", o.text)
        want = "code/libs/ipc/README.md :: Framing"
        self.assertEqual(outs["F"].locations[0][1], want)
        self.assertEqual(outs["Z"].locations[0][1], want)
        # P's reviewer wrote a longer heading; it is kept, minus the format word
        self.assertEqual(outs["P"].locations[0][1], 'code/libs/ipc/README.md :: section "Framing" of the [X] document')
        locs = lambda k: [c for _, c, _ in outs[k].locations]
        self.assertEqual(locs("P")[1].split(" :: ")[0], "specs/docs/Store.md")
        self.assertEqual(locs("F")[1], "specs/docs/Store.md :: 3.2 Eviction")
        self.assertEqual(locs("Z")[1], "specs/docs/Store.md :: Eviction")
        # the README.md that is in two repositories stays unresolved, and is not hidden
        self.assertEqual([ok for _, _, ok in outs["P"].locations], [True, True, False])
        self.assertEqual(b.unresolved_share(list(outs.values())), {"F": (0, 2), "P": (1, 3), "Z": (0, 2)})

    def test_changes_list_quotes_what_was_changed(self) -> None:
        o = b.blind_answer("RQC-P-CG-r1", RAW_P, self.m)
        rules = {rule for _, rule, _, _ in o.changes}
        self.assertTrue({"trim-before", "trim-after", "location", "word"} <= rules, rules)
        self.assertTrue(any(before.startswith("`## libs/ipc") for _, r, before, _ in o.changes if r == "location"))
        self.assertIn("rule\tbefore", b.changes_text(o))

    def test_flat_names_in_body_become_canonical_paths(self) -> None:
        raw = ("HIGH / code/libs/ipc/README.md :: Framing / See files/specs__docs__Store.md and "
               "code__libs__db__README.md for context. / x / y\n" + EXTERNALS)
        o = b.blind_answer("RQC-F-CG-r1", raw, self.m)
        self.assertIn("See specs/docs/Store.md and code/libs/db/README.md for context.", o.text)

    def test_trim_rules(self) -> None:
        lines = ("preamble\n\n* HIGH / a / b\nbody\n\n## External dependencies I could not verify\n\n"
                 "- x\n  continued\n- y\n\nPlain closing paragraph.\n").split("\n")
        self.assertEqual(b.find_first_finding(lines), 2)
        self.assertEqual(lines[b.find_externals_end(lines) - 1], "- y")
        # a later heading ends the section; a rule too
        t = ["HIGH / a", "## External dependencies I could not verify", "- x", "## Notes", "n"]
        self.assertEqual(b.find_externals_end(t), 3)
        t = ["HIGH / a", "**External dependencies I could not verify**", "", "- x", "", "---", "bye"]
        self.assertEqual(b.find_externals_end(t), 4)
        # table rows and a leading prose line belong to the section
        t = ["HIGH / a", "# External dependencies I could not verify", "", "None listed below.", "", "| a | b |", "| - | - |"]
        self.assertEqual(b.find_externals_end(t), 7)
        # the title quoted in running text of a finding does not start the section
        t = ["HIGH / a / quote External dependencies I could not verify here", "### External dependencies I could not verify", "- x"]
        self.assertEqual(b.find_externals_end(t), 3)

    def test_finding_markers(self) -> None:
        yes = ["HIGH / x", "1. **CRITICAL** / x", "### Finding 3 - LOW", "- **MEDIUM** — x", "> HIGH / x", "**Severity: HIGH**",
               "Severity: CRITICAL"]
        no = ["High-level summary", "The HIGH risk is", "", "Findings follow", "## Overview"]
        for ln in yes:
            self.assertTrue(b.is_finding_line(ln), ln)
        for ln in no:
            self.assertFalse(b.is_finding_line(ln), ln)

    def test_unusable_answers_raise(self) -> None:
        with self.assertRaises(b.BlindError):
            b.blind_answer("RQC-P-CG-r1", "No findings here.\n" + EXTERNALS, self.m)
        with self.assertRaises(b.BlindError):
            b.blind_answer("RQC-P-CG-r1", "HIGH / a.md / p / s / f\n", self.m)
        with self.assertRaises(b.BlindError):
            b.blind_answer("RQC-P-CG-r1", EXTERNALS + "\nHIGH / a.md / p / s / f\n", self.m)

    def test_crlf_input(self) -> None:
        o = b.blind_answer("RQC-P-CG-r1", RAW_P.replace("\n", "\r\n"), self.m)
        self.assertNotIn("\r", o.text)


class Many(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="blind-"))
        self.addCleanup(__import__("shutil").rmtree, self.tmp, True)
        self.m = b.parse_manifest(real_manifest_text(self.tmp))
        self.answers = {"RQC-P-CG-r1": RAW_P, "RQC-F-CG-r1": RAW_F, "RQC-Z-CG-r1": RAW_Z,
                        "RQC-P-GM-r1": RAW_P}

    def test_ids_are_random_unique_seeded_and_order_is_a_shuffle(self) -> None:
        res = b.blind_all(self.answers, {"RQC": self.m}, "seed-1")
        ids = [r.blind_id for r in res]
        self.assertEqual(len(set(ids)), 4)
        self.assertTrue(all(len(i) == 6 and set(i) <= set(b.ID_ALPHABET) for i in ids))
        self.assertEqual([r.position for r in res], [1, 2, 3, 4])
        again = b.blind_all(self.answers, {"RQC": self.m}, "seed-1")
        self.assertEqual([(r.cell, r.blind_id) for r in res], [(r.cell, r.blind_id) for r in again])
        other = b.blind_all(self.answers, {"RQC": self.m}, "seed-2")
        self.assertNotEqual({r.cell: r.blind_id for r in res}, {r.cell: r.blind_id for r in other})
        # no cell, format or service information in an id
        for r in res:
            self.assertNotIn(r.cell.lower(), r.blind_id)

    def test_order_differs_from_cell_order_for_some_seed(self) -> None:
        orders = {tuple(r.cell for r in b.blind_all(self.answers, {"RQC": self.m}, f"s{i}")) for i in range(10)}
        self.assertGreater(len(orders), 1)

    def test_missing_manifest_and_bad_cell(self) -> None:
        with self.assertRaises(b.BlindError):
            b.blind_all({"BP-P-CG-r1": RAW_P}, {"RQC": self.m}, "s")
        with self.assertRaises(b.BlindError):
            b.blind_all({"nonsense": RAW_P}, {"RQC": self.m}, "s")
        with self.assertRaises(b.BlindError) as e:
            b.blind_all({"RQC-P-CG-r1": "nothing"}, {"RQC": self.m}, "s")
        self.assertIn("RQC-P-CG-r1", str(e.exception))
        with self.assertRaises(b.BlindError):
            b.blind_all({}, {}, "s")

    def test_outputs_and_key_are_separate_and_refuse_overwrite(self) -> None:
        res = b.blind_all(self.answers, {"RQC": self.m}, "seed-1")
        out, key, ch = self.tmp / "answers/blind", self.tmp / "answers/key.tsv", self.tmp / "answers/changes"
        b.write_outputs(res, "seed-1", out, key, ch)
        self.assertEqual(sorted(p.name for p in out.iterdir()), sorted([f"{r.blind_id}.md" for r in res] + ["order.txt"]))
        self.assertEqual((out / "order.txt").read_text().split(), [r.blind_id for r in res])
        k = b.read_key(key.read_text())
        self.assertEqual({v["cell"] for v in k.values()}, set(self.answers))
        self.assertTrue(key.read_text().startswith("# seed=seed-1\n"))
        # nothing the judges can read names a cell, format or delivery artefact
        for p in out.iterdir():
            self.assertNotRegex(p.read_text(), LEAKY)
            for cell in self.answers:
                self.assertNotIn(cell, p.read_text())
        self.assertEqual(len(list(ch.iterdir())), 4)
        with self.assertRaises(b.BlindError):
            b.write_outputs(res, "seed-2", out, key, ch)
        b.write_outputs(res, "seed-1", out, key, ch, force=True)

    def test_cli_blind_and_leak_flow(self) -> None:
        (self.tmp / "MANIFEST.md").write_text((self.tmp / "files/MANIFEST.md").read_text(), encoding="utf-8")
        raw = self.tmp / "raw"
        raw.mkdir()
        for cell, text in self.answers.items():
            (raw / f"{cell}.md").write_text(text, encoding="utf-8")
        run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "blind.py"), *a],
                                        capture_output=True, text=True)
        args = ["blind", "--manifest", f"RQC={self.tmp / 'MANIFEST.md'}", "--seed", "s9",
                "--out-dir", str(self.tmp / "o/blind"), "--key", str(self.tmp / "o/key.tsv"),
                "--changes-dir", str(self.tmp / "o/changes")] + sorted(str(p) for p in raw.iterdir())
        r = run(*args)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("blinded 4 answers", r.stdout)
        self.assertEqual(run(*args).returncode, 2)  # refuses to overwrite
        key = b.read_key((self.tmp / "o/key.tsv").read_text())
        guesses = self.tmp / "g.tsv"
        rows = []
        for bid in key:  # 4 answers: use a design of 4 answers x 2 judges
            rows += [f"{bid}\tj1\tP", f"{bid}\tj2\tF"]
        guesses.write_text("\n".join(rows) + "\n", encoding="utf-8")
        r = run("leak-score", "--key", str(self.tmp / "o/key.tsv"), "--guesses", str(guesses))
        self.assertEqual(r.returncode, 2)  # not the declared 15 x 2 design
        self.assertIn("expected 15", r.stderr)
        r = run("leak-sample", "--key", str(self.tmp / "o/key.tsv"), "--seed", "s9")
        self.assertEqual(r.returncode, 2)  # only 4 readable answers

    def test_cli_blind_takes_scored_answers_and_manifests_from_the_layout(self) -> None:
        """`blind --root`: the attempt scored is the last one whose saved check is `ok`
        (a retry is keyed `<cell>.a2`), and the manifest is found by layout.py."""
        import json
        exp = self.tmp / "exp"
        raw = exp / "answers/raw"
        raw.mkdir(parents=True)
        (exp / "inputs/RQC/files").mkdir(parents=True)
        (exp / "inputs/RQC/files/MANIFEST.md").write_text(
            (self.tmp / "files/MANIFEST.md").read_text(encoding="utf-8"), encoding="utf-8")

        def attempt(stem: str, text: str, verdict: str, is_answer: bool) -> None:
            (raw / f"{stem}.md").write_text(text, encoding="utf-8")
            (raw / f"{stem}.check.json").write_text(
                json.dumps({"verdict": verdict, "is_answer": is_answer}), encoding="utf-8")
            (raw / f"{stem}.stderr").write_text("-v log, never blinded\n", encoding="utf-8")

        attempt("RQC-P-CG-r1", "cut off", "failed:cut", False)
        attempt("RQC-P-CG-r1.a2", RAW_P, "ok", True)
        attempt("RQC-F-CG-r1", RAW_F, "ok", True)
        attempt("RQC-Z-CG-r1", RAW_Z, "rejected:delivery", False)
        (raw / "RQC-Z-GM-r1.md").write_text(RAW_Z, encoding="utf-8")  # never checked: not scored
        run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "blind.py"), *a],
                                        capture_output=True, text=True)
        r = run("blind", "--root", str(exp), "--seed", "s9")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("blinded 2 answers", r.stdout)
        key = b.read_key((exp / "answers/key.tsv").read_text())
        self.assertEqual({v["cell"] for v in key.values()}, {"RQC-P-CG-r1.a2", "RQC-F-CG-r1"})
        self.assertEqual({v["rep"] for v in key.values()}, {"r1", "r1.a2"})
        self.assertEqual(len(list((exp / "answers/blind").glob("*.md"))), 2)
        self.assertEqual(run("blind", "--root", str(exp), "--seed", "s9").returncode, 2)
        # --root and explicit files together are refused; an empty layout says what to do
        self.assertEqual(run("blind", "--root", str(exp), "--seed", "s", str(raw / "RQC-F-CG-r1.md")).returncode, 2)
        empty = run("blind", "--root", str(self.tmp / "nothing"), "--seed", "s")
        self.assertEqual(empty.returncode, 2)
        self.assertIn("no scored answer", empty.stderr)


class LeakTest(unittest.TestCase):
    @staticmethod
    def tail(n: int, k: int) -> float:
        return sum(comb(n, i) * (1 / 3) ** i * (2 / 3) ** (n - i) for i in range(k, n + 1))

    def test_binomial_tail_matches_independent_sum_and_protocol(self) -> None:
        for k in (0, 10, 15, 17, 30):
            self.assertAlmostEqual(b.binomial_tail(30, k), self.tail(30, k), places=12)
        self.assertEqual(round(b.binomial_tail(30, 17), 3), 0.007)  # protocol: "about 0.007"
        self.assertEqual(round(b.binomial_tail(30, 15), 2), 0.04)  # protocol: "about 0.04"
        self.assertEqual(b.binomial_tail(30, 0), 1.0)
        with self.assertRaises(b.BlindError):
            b.binomial_tail(30, 31)

    def key_and_guesses(self, correct: int, answers: int = 15) -> tuple[dict, list]:
        key = {f"id{i:02d}": {"format": b.FORMATS[i % 3]} for i in range(answers)}
        guesses = []
        n = 0
        for i, bid in enumerate(key):
            for judge in ("j1", "j2"):
                actual = key[bid]["format"]
                wrong = b.FORMATS[(b.FORMATS.index(actual) + 1) % 3]
                guesses.append(b.Guess(bid, judge, actual if n < correct else wrong))
                n += 1
        return key, guesses

    def test_rule_16_is_not_a_leak_17_is(self) -> None:
        for correct, leak in ((10, False), (15, False), (16, False), (17, True), (30, True), (0, False)):
            key, gs = self.key_and_guesses(correct)
            res = b.score_leak(gs, key)
            self.assertEqual((res.correct, res.total, res.leak), (correct, 30, leak), correct)
            self.assertAlmostEqual(res.p_value, self.tail(30, correct), places=12)
        key, gs = self.key_and_guesses(17)
        res = b.score_leak(gs, key)
        self.assertLess(res.p_value, 0.01)
        self.assertEqual(sum(res.confusion.values()), 30)
        self.assertEqual(sum(c for c, _ in res.by_judge.values()), 17)

    def test_design_is_enforced(self) -> None:
        key, gs = self.key_and_guesses(20)
        with self.assertRaises(b.BlindError):  # 14 answers
            b.score_leak([g for g in gs if g.blind_id != "id00"], key)
        with self.assertRaises(b.BlindError):  # same judge twice for one answer
            b.score_leak([b.Guess("id00", "j1", "P") if (g.blind_id, g.judge) == ("id00", "j2") else g for g in gs], key)
        with self.assertRaises(b.BlindError):  # unknown id
            b.score_leak(gs + [b.Guess("zzz", "j1", "P")], key)
        with self.assertRaises(b.BlindError):  # not a format
            b.score_leak([b.Guess("id00", "j1", "X")] + gs[1:], key)
        with self.assertRaises(b.BlindError):  # a third judge on one answer
            b.score_leak(gs + [b.Guess("id00", "j3", "P")], key)

    def test_sample_is_seeded_and_unique(self) -> None:
        ids = [f"x{i:03d}" for i in range(40)]
        a = b.draw_leak_sample(ids, "s")
        self.assertEqual(a, b.draw_leak_sample(list(reversed(ids)), "s"))
        self.assertEqual(len(set(a)), 15)
        self.assertTrue(set(a) <= set(ids))
        self.assertNotEqual(a, b.draw_leak_sample(ids, "other"))
        with self.assertRaises(b.BlindError):
            b.draw_leak_sample(ids[:14], "s")

    def test_chance_level_guessing_rarely_leaks(self) -> None:
        # 2000 simulated judges guessing at random: the declared rule's false-leak rate
        # should be near the binomial tail (about 0.7 percent), not near zero or large.
        rng = random.Random(5)
        trials, leaks = 2000, 0
        for _ in range(trials):
            correct = sum(rng.choice(b.FORMATS) == b.FORMATS[0] for _ in range(30))
            leaks += correct >= b.LEAK_THRESHOLD
        self.assertLess(leaks / trials, 0.03)

    def test_read_guesses_and_key(self) -> None:
        gs = b.read_guesses("blind_id\tjudge\tguess\nab12cd\tj1\tp\n\n# c\nab12cd\tj2\tF\n")
        self.assertEqual(gs, [b.Guess("ab12cd", "j1", "P"), b.Guess("ab12cd", "j2", "F")])
        with self.assertRaises(b.BlindError):
            b.read_guesses("a\tb\n")
        with self.assertRaises(b.BlindError):
            b.read_key("# seed=1\nblind_id\tcell\nx\n")
        with self.assertRaises(b.BlindError):
            b.read_key("# only a comment\n")

    def test_cli_leak_score_exit_codes(self) -> None:
        with tempfile.TemporaryDirectory() as d:
            key, gs = self.key_and_guesses(17)
            kp, gp = Path(d) / "key.tsv", Path(d) / "g.tsv"
            kp.write_text("# seed=1\nblind_id\tcell\tformat\n" + "".join(f"{i}\tc\t{v['format']}\n" for i, v in key.items()))
            gp.write_text("".join(f"{x.blind_id}\t{x.judge}\t{x.guess}\n" for x in gs))
            run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "blind.py"), *a], capture_output=True, text=True)
            r = run("leak-score", "--key", str(kp), "--guesses", str(gp))
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            self.assertIn("correct 17 of 30, p = 0.0072", r.stdout)
            self.assertIn("LEAK", r.stdout)
            key, gs = self.key_and_guesses(16)
            gp.write_text("".join(f"{x.blind_id}\t{x.judge}\t{x.guess}\n" for x in gs))
            r = run("leak-score", "--key", str(kp), "--guesses", str(gp))
            self.assertEqual(r.returncode, 0)
            self.assertIn("no leak", r.stdout)
            r = run("leak-sample", "--key", str(kp), "--seed", "q")
            self.assertEqual((r.returncode, len(r.stdout.split())), (0, 15))


if __name__ == "__main__":
    unittest.main(verbosity=2)
