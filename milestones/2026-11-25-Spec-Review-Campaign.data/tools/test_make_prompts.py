# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:disable
"""Tests for make_prompts.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_make_prompts.py

Mocks: none. The tests read the real Review-Methodology.md and the committed
master-table.json and write real files to throw-away directories; the verbatim
test compares bytes against the template source with its OWN extraction (a
different code path from the one under test: a regular expression over the raw
bytes, plus two literal fragments typed here). Classes that need the template
or the installed `ah` skip themselves where those are absent.
"""

import hashlib
import json
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import make_prompts as mp  # noqa: E402

HAVE_TEMPLATE = mp.DEFAULT_TEMPLATE.exists()
HAVE_TABLE = mp.DEFAULT_MASTER_TABLE.exists()
SYNTH_TABLE = {
    "waves": ["w one", "w/two"],
    "clusters": [
        {"name": "alpha", "tier": "A", "persona": "Storage expert", "wave": "w one", "seams": ["beta", "gamma"]},
        {"name": "beta", "tier": "B", "persona": "Network expert.", "wave": "w one", "seams": ["alpha"]},
        {"name": "gamma", "tier": "C", "persona": "x", "wave": "w one", "seams": []},
        {"name": "delta", "tier": "B", "persona": "Billing expert", "wave": "w/two", "seams": ["alpha", "beta"]},
    ],
}


def independent_template_blocks(path: Path) -> tuple[bytes, bytes]:
    """Role paragraph and the remaining quoted block, extracted by regex."""
    raw = path.read_bytes()
    section = raw.split(b"## 2. The standard review-prompt template", 1)[1]
    lines = []
    for ln in section.split(b"\n"):
        if ln.startswith(b">"):
            lines.append(ln[2:] if ln.startswith(b"> ") else ln[1:])
        elif lines:
            break
    block = b"\n".join(lines).strip(b"\n")
    role, rest = block.split(b"\n\n", 1)
    return role, rest


@unittest.skipUnless(HAVE_TEMPLATE and HAVE_TABLE, "template or master table absent")
class RealInputs(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = Path(tempfile.mkdtemp(prefix="mkprompts-"))
        cls.out = cls.tmp / "p"
        cls.manifest = mp.write_prompts(cls.out)
        cls.clusters, cls.table = mp.load_clusters()
        cls.role, cls.rest = independent_template_blocks(mp.DEFAULT_TEMPLATE)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def prompt_files(self):
        return sorted(p for p in self.out.rglob("*.txt"))

    def test_counts(self):
        self.assertEqual(len(self.clusters), 75)
        self.assertEqual(len(self.prompt_files()), 75 * 3 * 4)
        self.assertEqual(self.manifest["prompt_count"], 900)
        self.assertEqual(len(self.manifest["files"]), 900)

    def test_verbatim_template_in_every_prompt(self):
        # Typed here, so a bug that changes both extractions still fails.
        self.assertIn(b"**MANDATORY closing instruction.** *\"If the design references a concept, spec,", self.rest)
        self.assertTrue(self.role.startswith(b"**Role.** You are a rigorous software / security architect"))
        for path in self.prompt_files():
            data = path.read_bytes()
            self.assertIn(self.role, data, path)
            self.assertIn(self.rest, data, path)
            # The rest of the template is the tail of the file, unchanged.
            self.assertTrue(data.endswith(self.rest + b"\n"), path)
            # And the role paragraph is the head.
            self.assertTrue(data.startswith(self.role + b"\n\n"), path)

    def test_no_priming_words(self):
        pattern = re.compile(
            r"previous round|already|expect|converged|earlier round|known (defect|issue)|planted",
            re.I,
        )
        for path in self.prompt_files():
            self.assertIsNone(pattern.search(path.read_text(encoding="utf-8")), path)
            self.assertEqual(mp.find_forbidden(path.read_text(encoding="utf-8")), [], path)

    def test_structure_of_a_prompt(self):
        for c in self.clusters:
            base = (self.out / c["name"] / "P.txt").read_text(encoding="utf-8")
            paras = base.rstrip("\n").split("\n\n", 3)
            self.assertEqual(len(paras), 4)
            self.assertIn(c["persona"].rstrip("."), paras[1])
            self.assertTrue(paras[2].startswith("**Material.** The material is the one attached file."))
            for s in c["seams"]:
                self.assertIn(s, paras[2])
            if not c["seams"]:
                self.assertNotIn("Neighboring", paras[2])

    def test_delivery_sentences_differ_only_in_material(self):
        for c in self.clusters:
            texts = {f: (self.out / c["name"] / f"{f}.txt").read_text(encoding="utf-8") for f in "PFZ"}
            self.assertIn("attached archive; unpack it", texts["Z"])
            self.assertIn("attached files, one per document", texts["F"])
            self.assertIn("one attached file. It contains MANIFEST.md first", texts["P"])
            strip = lambda f: re.sub(r"\*\*Material\.\*\* .*?(?=Neighboring|\n\n)", "", texts[f], flags=re.S)  # noqa: E731
            self.assertEqual(strip("P"), strip("F"))
            self.assertEqual(strip("P"), strip("Z"))

    def test_lens_variant_adds_exactly_one_sentence(self):
        for c in self.clusters:
            base = (self.out / c["name"] / "F.txt").read_text(encoding="utf-8")
            for lens, sentence in mp.LENS_SENTENCES.items():
                variant = (self.out / c["name"] / f"F.{lens}.txt").read_text(encoding="utf-8")
                self.assertEqual(variant.replace("\n\n" + sentence, "", 1), base)
                self.assertEqual(sentence.count("."), 1)

    def test_manifest_matches_files_and_check_passes(self):
        for f in self.manifest["files"]:
            data = (self.out / f["path"]).read_bytes()
            self.assertEqual(hashlib.sha256(data).hexdigest(), f["sha256"])
            self.assertEqual(len(data), f["bytes"])
        listed = (self.out / "manifest.sha256").read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(listed), 900)
        self.assertEqual(mp.check_prompts(self.out), 900)
        self.assertEqual(mp.check_prompts(self.out, cluster=self.clusters[0]["name"]), 12)

    def test_deterministic(self):
        other = self.tmp / "again"
        mp.write_prompts(other)
        for name in ("manifest.json", "manifest.sha256"):
            self.assertEqual((self.out / name).read_bytes(), (other / name).read_bytes())

    def test_check_detects_tampering(self):
        copy = self.tmp / "tampered"
        shutil.copytree(self.out, copy)
        target = copy / self.clusters[3]["name"] / "Z.txt"
        target.write_text(target.read_text(encoding="utf-8") + "x", encoding="utf-8")
        with self.assertRaises(mp.PromptError):
            mp.check_prompts(copy, cluster=self.clusters[3]["name"])
        target.unlink()
        with self.assertRaises(mp.PromptError):
            mp.check_prompts(copy, cluster=self.clusters[3]["name"])

    def test_neutral_role_line_changes_only_the_role_phrase(self):
        neutral = self.tmp / "neutral"
        m = mp.write_prompts(neutral, role_line="neutral")
        self.assertEqual(m["role_line"], "neutral")
        name = self.clusters[0]["name"]
        a = (self.out / name / "P.txt").read_text(encoding="utf-8")
        b = (neutral / name / "P.txt").read_text(encoding="utf-8")
        self.assertEqual(a.replace(mp.ROLE_PHRASE, mp.NEUTRAL_ROLE_PHRASE), b)
        self.assertIn(self.rest, (neutral / name / "P.txt").read_bytes())
        self.assertEqual(mp.check_prompts(neutral), 900)

    def test_sample_copy(self):
        names = [self.clusters[0]["name"], self.clusters[30]["name"], self.clusters[60]["name"]]
        to = self.tmp / "sample"
        copied = mp.copy_sample(self.out, to, names)
        self.assertEqual(len(copied), 36)
        for rel in copied:
            self.assertEqual((to / rel).read_bytes(), (self.out / rel).read_bytes())
        self.assertEqual(json.loads((to / "manifest.json").read_text())["prompt_count"], 36)
        with self.assertRaises(mp.PromptError):
            mp.copy_sample(self.out, self.tmp / "s2", ["no-such-cluster"])

    def test_ledgers_cover_every_cluster_once(self):
        paths = mp.write_ledgers(ledger_dir=self.tmp / "ledgers")
        self.assertEqual(len(paths), 7)
        seen = []
        for p in paths:
            text = p.read_text(encoding="utf-8")
            heads = re.findall(r"^\*\* (M\d+): (\S+)$", text, re.M)
            seen += [n for _, n in heads]
            self.assertEqual(text.count(":status: planned"), len(heads))
            self.assertEqual(text.count("*** Verification"), len(heads))
            self.assertEqual(text.count("*** Implementation Details (Rounds)"), len(heads))
            self.assertEqual(text.count("test_name:"), len(heads))
            self.assertIn(":convergence_verdict: none", text)
            ids = [i for i, _ in heads]
            for m in re.finditer(r"^\*\* (M\d+): .*\n   :PROPERTIES:\n   :status: planned\n   :depends_on:(.*)$", text, re.M):
                for dep in m.group(2).split():
                    self.assertLess(ids.index(dep), ids.index(m.group(1)))
        self.assertEqual(sorted(seen), sorted(c["name"] for c in self.clusters))

    @unittest.skipUnless(shutil.which("ah"), "ah not installed")
    def test_ledgers_lint_clean(self):
        for p in mp.write_ledgers(ledger_dir=self.tmp / "ledgers-lint"):
            r = subprocess.run(["ah", "lint", "--check-tests", str(p)], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, (p, r.stdout, r.stderr))


@unittest.skipUnless(HAVE_TEMPLATE, "template absent")
class SyntheticTable(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="mkprompts-syn-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.table = self.tmp / "t.json"
        self.table.write_text(json.dumps(SYNTH_TABLE), encoding="utf-8")

    def test_only_tiers_a_and_b(self):
        clusters, _ = mp.load_clusters(self.table)
        self.assertEqual([c["name"] for c in clusters], ["alpha", "beta", "delta"])

    def test_ledger_depends_only_on_earlier_same_wave_neighbors(self):
        paths = mp.write_ledgers(self.table, self.tmp / "l")
        self.assertEqual([p.name for p in paths], ["w-one.milestones.org", "w-two.milestones.org"])
        one = paths[0].read_text(encoding="utf-8")
        self.assertIn("** M1: alpha\n   :PROPERTIES:\n   :status: planned\n   :depends_on:\n   :seam_neighbors_in_wave: beta", one)
        self.assertIn("** M2: beta\n   :PROPERTIES:\n   :status: planned\n   :depends_on: M1\n   :seam_neighbors_in_wave: alpha", one)
        two = paths[1].read_text(encoding="utf-8")
        self.assertIn(":depends_on:\n   :seam_neighbors_in_wave:\n", two)  # seams in another wave are dropped

    def test_errors_are_raised_not_exited(self):
        with self.assertRaises(mp.PromptError):
            mp.load_clusters(self.tmp / "missing.json")
        bad = json.loads(json.dumps(SYNTH_TABLE))
        bad["clusters"][0]["seams"] = ["nope"]
        self.table.write_text(json.dumps(bad), encoding="utf-8")
        with self.assertRaises(mp.PromptError):
            mp.load_clusters(self.table)
        bad["clusters"][0]["seams"] = []
        bad["clusters"][0]["name"] = "../evil"
        self.table.write_text(json.dumps(bad), encoding="utf-8")
        with self.assertRaises(mp.PromptError):
            mp.load_clusters(self.table)
        with self.assertRaises(mp.PromptError):
            mp.read_template(self.tmp / "no-template.md")
        with self.assertRaises(mp.PromptError):
            mp.write_ledgers(self.table, self.tmp / "l", "26-11-2026")

    def test_template_that_lost_its_role_is_refused(self):
        src = mp.DEFAULT_TEMPLATE.read_text(encoding="utf-8").replace("multi-tenant cloud platform", "thing")
        broken = self.tmp / "m.md"
        broken.write_text(src, encoding="utf-8")
        with self.assertRaises(mp.PromptError):
            mp.read_template(broken)

    def test_priming_persona_is_refused(self):
        template = mp.read_template()
        cluster = dict(SYNTH_TABLE["clusters"][0], persona="reviewer who knows what to expect")
        with self.assertRaises(mp.PromptError):
            mp.build_prompt(template, cluster, "P")
        with self.assertRaises(mp.PromptError):
            mp.build_prompt(template, SYNTH_TABLE["clusters"][0], "Q")
        with self.assertRaises(mp.PromptError):
            mp.build_prompt(template, SYNTH_TABLE["clusters"][0], "P", "legal")
        with self.assertRaises(mp.PromptError):
            mp.build_prompt(template, SYNTH_TABLE["clusters"][0], "P", role_line="x")

    def test_cli_returns_exit_codes(self):
        out = self.tmp / "o"
        self.assertEqual(mp.main(["--master-table", str(self.table), "write", "--out", str(out)]), 0)
        self.assertEqual(mp.main(["--master-table", str(self.table), "check", "--out", str(out)]), 0)
        self.assertEqual(mp.main(["--master-table", str(self.table), "check", "--out", str(out), "--cluster", "gamma"]), 1)
        self.assertEqual(mp.main(["--master-table", str(self.table), "check", "--out", str(self.tmp / "none")]), 1)


if __name__ == "__main__":
    unittest.main()
