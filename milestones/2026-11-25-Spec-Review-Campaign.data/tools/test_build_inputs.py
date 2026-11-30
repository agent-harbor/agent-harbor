# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore runquota gpgsign tomllib sha256sum unplanted noexist
# cspell:ignore neighbours nhcr
"""Tests for build_inputs.py, layout.py's recorded-hash form and the planted copy
as the builder consumes it (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_build_inputs.py

Mocks, and why (the only two). (1) A FAKE `ah`: a small local Python script in a
temporary directory that implements the one subcommand the builder runs,
`ah --config <toml> bundle <name> --out <file>`, and `ah --version`. The real
`ah bundle` works offline too, but it is a 0.6.17 release build in the Nix store
that a throw-away test fixture must not depend on; the fake reads the generated
TOML with `tomllib` and writes the same layout the packer writes (a marker
comment, then one `## `path`` section per file, with the primer marker between
primer and include). It imports only `sys, os, json, tomllib, pathlib`; `ah ask`
is never started (a `subprocess.Popen` wrapper fails any other executable). (2)
Nothing else: the repositories are real throw-away git repositories, so
`gen_bundles.read_snapshot` (`git ls-tree` / `cat-file`), `planted.build`
(`git show`), `make_files_dir`, `make_zip`, `verify_zip` and `run_cell`'s
dry-run all run unmodified. The fixture is a miniature of the experiment: a
two-repository tier A cluster with colliding README names (RQ), a planted pilot
with a primer (RS), a single-repository tier A cluster (BP), and two rung
neighbours (LD2, LD3).
"""

import contextlib
import copy
import hashlib
import io
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import build_inputs as bi  # noqa: E402
import gen_bundles as g  # noqa: E402
import layout  # noqa: E402
import planted  # noqa: E402
import run_cell as rc  # noqa: E402

FAKE_AH = f"""#!{sys.executable}
import os, sys, tomllib
from pathlib import Path
# A fake `ah bundle` (see the test file header): local files only, no network.
argv = sys.argv[1:]
if argv == ["--version"]:
    print("ah 0.0.0-fake")
    sys.exit(0)
assert argv[0] == "--config" and argv[2] == "bundle" and argv[4] == "--out", argv
cfg = tomllib.loads(Path(argv[1]).read_text())["bundles"][argv[3]]
def section(p):
    return f"## `{{p}}`\\n\\n" + Path(p).read_text().rstrip("\\n") + "\\n\\n"
out = f"<!-- {{cfg['header']}} \\u2014 primer -->\\n\\n"
out += "".join(section(p) for p in cfg.get("primer", []))
out += f"\\n<!-- {{cfg['header']}} -->\\n\\n" + "".join(section(p) for p in cfg["include"])
Path(argv[5]).write_text(out)
"""


def git(root: Path, *args: str) -> str:
    return subprocess.run(["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@example.invalid",
                           "-c", "commit.gpgsign=false", *args], check=True, capture_output=True,
                          text=True).stdout.strip()


def make_repo(root: Path, files: dict[str, str]) -> str:
    root.mkdir(parents=True)
    git(root, "init", "-q")
    for rel, text in files.items():
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
    git(root, "add", "-A")
    git(root, "commit", "-q", "-m", "init")
    return git(root, "rev-parse", "HEAD")


def sha(b: bytes) -> str:
    return hashlib.sha256(b).hexdigest()


P1 = "# One\n\n## Limits\n\nThe grace period is 5 minutes.\n\n## Open\n\nDefault grace is five minutes.\n"
P2 = "# Two\n\n## Roots\n\nKinds: profile, workspace.\n"
DEFECTS = (
    planted.Defect("T1", "within", "spec/P1.md", "The grace period is 5 minutes.",
                   "The grace period is 30 seconds.", "spec/P1.md", "Default grace is five minutes",
                   "one setting, two values in the same file"),
    planted.Defect("T2", "cross", "spec/P2.md", "Kinds: profile, workspace.", "Kinds: profile, project.",
                   "spec/P1.md", "# One", "a name the other file does not use"),
)
RS_FILES = ("spec/P1.md", "spec/P2.md")
# Each file is padded to ~120 KB so the manifest and provenance block are a small share of a packed
# file, as they are in the experiment (the 5 percent shape check of protocol 3.3 needs that).
PAD = "filler line of text for the size check\n" * 3000
SPECS = {"spec/Gloss.md": "# Glossary\n\nTerms.\n", "spec/P1.md": P1, "spec/P2.md": P2,
         "spec/H.md": "# H\n\nhcr text\n", "spec/E.md": "# E\n\nengine text\n",
         "README.md": "# specs readme\n", "spec/Store.md": "# Store\n\nbody\n",
         "spec/Fin.md": "# Fin\n\nfinance\n"}
CODE = {"README.md": "# code readme\n", "libs/ipc/README.md": "# ipc\n", "libs/db/README.md": "# db\n"}
SPECS = {k: v + PAD for k, v in SPECS.items()}
CODE = {k: v + PAD for k, v in CODE.items()}


def entry(path: str, size: int = 100) -> list:
    return [path, size]


class Fixture(unittest.TestCase):
    """The miniature experiment. The repositories, the `gen_bundles` output, the planted
    copy and the prompts are built once per class (they are read-only for the tests); the
    experiment root and the bulk directory are fresh per test."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.shared = Path(tempfile.mkdtemp(prefix="build-inputs-shared-")).resolve()
        cls.addClassCleanup(shutil.rmtree, cls.shared, True)
        t = cls.shared
        cls.specs_commit = make_repo(t / "specs", SPECS)
        cls.code_commit = make_repo(t / "zcode", CODE)
        cls.fake = t / "bin" / "ah"
        cls.fake.parent.mkdir()
        cls.fake.write_text(FAKE_AH, encoding="utf-8")
        cls.fake.chmod(cls.fake.stat().st_mode | stat.S_IXUSR)
        pin = lambda repo, commit: [{"repo": repo, "ref": "HEAD", "commit": commit, "date": "d"}]  # noqa: E731
        common = {"tier": "B", "wave": "w", "status": "ready", "seams": [], "seams_external": [],
                  "shared_files": [], "unresolved_checkouts": [], "persona": "Persona X",
                  "rationale": "scope text"}
        spec_pin = pin("~/specs", cls.specs_commit)
        cls.table0 = {"schema": "spec-review-master-table/2", "clusters": [
            {**common, "name": "qa", "tier": "A", "persona": "Db expert", "seams": ["qh", "qe"],
             "files": {"~/specs": [entry("README.md"), entry("spec/Store.md")],
                       "~/zcode": [entry("README.md"), entry("libs/ipc/README.md"),
                                   entry("libs/db/README.md")]},
             "primer": {"~/specs": [entry("spec/Gloss.md")]},
             "resolved_at": spec_pin + pin("~/zcode", cls.code_commit)},
            {**common, "name": "qb", "files": {"~/specs": [entry("spec/P1.md"), entry("spec/P2.md"),
                                                           ["milestones/L.org", 5, "L"]]},
             "primer": {"~/specs": [entry("spec/Gloss.md")]}, "resolved_at": spec_pin,
             "seams": ["qh", "qe"]},
            {**common, "name": "qc", "tier": "A", "files": {"~/specs": [entry("spec/Fin.md")]},
             "primer": {}, "resolved_at": spec_pin},
            {**common, "name": "qh", "files": {"~/specs": [entry("spec/H.md")]},
             "primer": {"~/specs": [entry("spec/Gloss.md")]}, "resolved_at": spec_pin},
            {**common, "name": "qe", "files": {"~/specs": [entry("spec/E.md")]},
             "primer": {"~/specs": [entry("spec/Gloss.md")]}, "resolved_at": spec_pin},
        ]}
        cls.refs = {"~/specs": "HEAD", "~/zcode": "HEAD"}
        # gen_bundles output for the tier A clusters and the baseline of the planted pilot
        cls.bundles = t / "bundles-v2"
        for c in cls.table0["clusters"][:3]:
            g.pack_cluster_snapshot(c, cls.bundles, cls.refs, t, ah=str(cls.fake), v2=True)
        cls.planted = t / "planted"
        planted.build(t / "specs", cls.planted, cls.specs_commit, RS_FILES, DEFECTS, cluster="qb")
        cls.prompts = t / "prompts"

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="build-inputs-test-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.table = copy.deepcopy(self.table0)
        real_popen = subprocess.Popen

        def guarded(argv, *a, **kw):  # only git, the fake `ah` and `build_inputs.py --check` may start
            ours = (argv[0] == sys.executable and list(argv[1:3]) == ["-I", str(HERE / "build_inputs.py")]
                    and "--check" in argv)
            if str(argv[0]) not in ("git", str(self.fake)) and not ours:
                raise AssertionError(f"test tried to start {argv[0]!r}")
            return real_popen(argv, *a, **kw)

        p = mock.patch.object(subprocess, "Popen", guarded)
        p.start()
        self.addCleanup(p.stop)
        self.spec = bi.Spec(pilots={"RQ": "qa", "RS": "qb", "BP": "qc"},
                            rungs={"LD2": ("qh",), "LD3": ("qh", "qe")})
        self.write_prompts()
        self.root = self.tmp / "experiment"
        self.bulk = self.tmp / "bulk"
        self.src = self.sources()

    # -- fixtures ------------------------------------------------------------
    def cluster(self, name: str) -> dict:
        return bi.cluster_named(self.table, name)

    def sources(self, **over) -> bi.Sources:
        kw = dict(table=self.table, refs=self.refs, home=self.shared, bundles_dir=self.bundles,
                  prompts_dir=self.prompts_dir, planted_dir=self.planted, ah=str(self.fake))
        kw.update(over)
        return bi.Sources(**kw)

    @property
    def prompts_dir(self) -> Path:
        return self.tmp / "prompts"

    def write_prompts(self, persona_for: dict | None = None) -> None:
        files = []
        for name in ("qa", "qb", "qc"):
            c = self.cluster(name)
            persona = (persona_for or {}).get(name, c["persona"])
            neighbours = ", ".join(c.get("seams") or ["none"])
            for fmt in "PFZ":
                text = (f"**Role.** reviewer.\n\nReview as this kind of expert: {persona}.\n\n"
                        f"**Material.** The {fmt} material. Neighboring clusters, by name only, so that "
                        f"you can name the owning spec when you flag an external dependency: {neighbours}.\n")
                p = self.prompts_dir / name / f"{fmt}.txt"
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(text, encoding="utf-8")
                files.append({"path": f"{name}/{fmt}.txt", "sha256": sha(text.encode())})
        (self.prompts_dir / "manifest.json").write_text(json.dumps(
            {"schema": "spec-review-prompts/1", "role_line": "verbatim", "template_sha256": "t",
             "master_table_sha256": "m", "files": files}), encoding="utf-8")

    def build(self, **over) -> dict:
        return bi.build(self.root, self.bulk, self.sources(**over), self.spec)

    def L(self) -> layout.Layout:
        return layout.Layout.resolve(self.root, environ={})

    def check(self, **kw) -> list[str]:
        return bi.check_inputs(self.root, self.bulk, self.spec, **kw)


class Build(Fixture):
    def test_builds_every_shape_and_check_passes(self) -> None:
        res = self.build()
        self.assertEqual(self.check(), [])
        L = self.L()
        self.assertEqual(L.bulk, self.bulk)  # bulk-root.txt was written
        for code in ("RQ", "RS", "BP"):
            self.assertTrue(L.packed(code).is_file() and L.archive(code).is_file(), code)
            self.assertTrue((L.files_dir(code) / "MANIFEST.md").is_file(), code)
        for rung in ("LD2", "LD3"):
            self.assertTrue(L.packed(rung).is_file() and L.manifest(rung).parent == L.cluster_dir(rung))
            self.assertFalse(L.archive(rung).exists() or L.files_dir(rung).exists())
        self.assertEqual({"RQ", "RS", "BP", "LD2", "LD3", "PR-F13", "PR-Z"}, set(res["infos"]))

    def test_every_one_of_the_43_cells_dry_runs_with_no_approval_file(self) -> None:
        self.build()
        self.assertFalse((self.root / "SUBMISSIONS-APPROVED").exists())
        names = list(rc.cell_index())
        self.assertEqual(len(names), 43)
        for name in names:
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                code = rc.main(["--root", str(self.root), "plan", name, "--dry-run"])
            self.assertEqual(code, 0, f"{name}: {err.getvalue()}")
            plan = json.loads(out.getvalue())
            self.assertEqual([h["status"] for h in plan["hashes"]], ["match"] * len(plan["hashes"]), name)
        with self.assertRaises(rc.RefusedError):  # and `run` still refuses
            rc.run_cell(self.root, "RQ-P-CG-r1", 1, rc.Config(profiles={"chatgpt": {"browser_profile": "p"}}),
                        ah=str(self.fake))

    def test_p_is_manifest_first_then_the_joined_packer_outputs_primer_first(self) -> None:
        self.build()
        L = self.L()
        text = L.packed("RQ").read_text(encoding="utf-8")
        manifest = L.manifest("RQ").read_text(encoding="utf-8")
        self.assertTrue(text.startswith(manifest.rstrip("\n")))
        specs_at = text.index("repository: ~/specs")
        code_at = text.index("repository: ~/zcode")
        self.assertLess(specs_at, code_at)
        self.assertLess(text.index("## `spec/Gloss.md`"), text.index("## `spec/Store.md`"))
        self.assertEqual(text.count("## `README.md`"), 2)  # one per repository, same heading text
        rows = bi.manifest_rows(manifest)
        self.assertEqual(len(rows), 6)
        self.assertEqual(len({r["flat"] for r in rows}), 6)  # flat names unique
        self.assertEqual(sorted(r["flat"] for r in rows if r["path"] == "README.md"),
                         ["specs__README.md", "zcode__README.md"])

    def test_the_planted_copy_is_in_every_input_that_holds_the_rs_files(self) -> None:
        self.build()
        L = self.L()
        for code in ("RS", "LD2", "LD3"):
            text = L.packed(code).read_text(encoding="utf-8")
            self.assertIn("The grace period is 30 seconds.", text, code)
            self.assertNotIn("The grace period is 5 minutes.", text, code)
            self.assertIn("Kinds: profile, project.", text, code)
        self.assertIn("30 seconds", (L.files_dir("RS") / "spec__P1.md").read_text())
        with zipfile.ZipFile(L.archive("RS")) as z:
            self.assertIn("Kinds: profile, project.", z.read("spec__P2.md").decode())
        for code in ("RQ", "BP"):  # unplanted clusters are untouched
            self.assertNotIn("30 seconds", L.packed(code).read_text())
        self.assertIn("Fin.md", "".join(p.name for p in L.files_dir("BP").iterdir()))

    def test_the_provenance_block_names_the_planted_blobs(self) -> None:
        self.build()
        key = planted.load_key(self.planted)
        blobs = bi.provenance_blobs(self.L().packed("RS").read_text(encoding="utf-8"))
        want = {f["name"]: f["copy_blob"][:12] for f in key["files"]}
        for path, blob in want.items():
            self.assertEqual(blobs[("specs", path)], blob)
        self.assertNotEqual(blobs[("specs", "spec/P1.md")], key["files"][0]["source_blob"][:12])

    def test_without_the_planted_edits_the_packed_file_reproduces_gen_bundles_output(self) -> None:
        res = self.build()
        self.assertIs(res["infos"]["RS"]["baseline_reproduced"], True)

    def test_rungs_are_the_pilot_plus_their_neighbours_primer_once(self) -> None:
        self.build()
        L = self.L()
        paths = lambda c: [r["path"] for r in bi.manifest_rows(L.manifest(c).read_text())]  # noqa: E731
        self.assertEqual(paths("RS"), ["spec/Gloss.md", "spec/P1.md", "spec/P2.md"])
        self.assertEqual(paths("LD2"), ["spec/Gloss.md", "spec/P1.md", "spec/P2.md", "spec/H.md"])
        self.assertEqual(paths("LD3"), paths("LD2") + ["spec/E.md"])
        self.assertEqual(L.packed("LD3").read_text().count("## `spec/Gloss.md`"), 1)

    def test_the_repositories_are_never_modified(self) -> None:
        for r in ("specs", "zcode"):  # private copies: this test dirties one
            shutil.copytree(self.shared / r, self.tmp / r)
        before = {r: (git(self.tmp / r, "rev-parse", "HEAD"), git(self.tmp / r, "stash", "list"),
                      git(self.tmp / r, "for-each-ref")) for r in ("specs", "zcode")}
        (self.tmp / "specs" / "README.md").write_text("DIRTY working tree\n")  # never read
        self.build(home=self.tmp)
        self.assertNotIn("DIRTY", self.L().packed("RQ").read_text())
        for r in ("specs", "zcode"):
            self.assertEqual((git(self.tmp / r, "rev-parse", "HEAD"), git(self.tmp / r, "stash", "list"),
                              git(self.tmp / r, "for-each-ref")), before[r])
        # only the edit made here is there: the build left the working tree and the index alone
        self.assertEqual(git(self.tmp / "specs", "status", "--porcelain"), "M README.md")  # stripped

    def test_build_is_deterministic(self) -> None:
        self.build()
        first = {p.relative_to(self.tmp).as_posix(): sha(p.read_bytes())
                 for d in (self.root, self.bulk) for p in d.rglob("*") if p.is_file()}
        self.build()
        again = {p.relative_to(self.tmp).as_posix(): sha(p.read_bytes())
                 for d in (self.root, self.bulk) for p in d.rglob("*") if p.is_file()}
        self.assertEqual(first, again)

    def test_prompts_are_per_cell_copies_and_rungs_use_the_pilot_prompt(self) -> None:
        self.build()
        L = self.L()
        want = {"RQ-P-CG-r1": "qa/P.txt", "RQ-Z-GM-r2": "qa/Z.txt", "RS-F-CG-r1": "qb/F.txt",
                "BP-P-GM-r1": "qc/P.txt", "LD2-P-CG-r1": "qb/P.txt", "LD3-P-GM-r2": "qb/P.txt"}
        for cell, rel in want.items():
            self.assertEqual(L.prompt(cell).read_bytes(), (self.prompts_dir / rel).read_bytes(), cell)
        self.assertEqual(len(list(self.root.joinpath("inputs").glob("*/prompt.txt"))), 43)
        self.assertIn("earlier chats", L.prompt("PR-M-GM").read_text())
        pz, pf = L.prompt("PR-Z-CG").read_text(), L.prompt("PR-F13-CG").read_text()
        self.assertIn("unpack it first", pz)
        self.assertNotIn("unpack", pf)
        self.assertEqual(pz.replace("the attached archive; unpack it first", "the attached files"), pf)

    def test_probe_material(self) -> None:
        self.build()
        L = self.L()
        names = sorted(p.name for p in L.files_dir("PR-F13").iterdir())
        self.assertEqual(names, ["MANIFEST.md"] + [f"f{i:02d}.md" for i in range(1, 14)])
        tokens = dict(ln.split("\t") for ln in L.canaries("PR-F13").read_text().splitlines())
        for n, t in tokens.items():
            first = (L.files_dir("PR-F13") / n).read_text().splitlines()[0]
            self.assertEqual(first, f"CANARY-{t}")
            self.assertRegex(t, r"^[0-9a-f]{8}$")
        z = dict(ln.split("\t") for ln in L.canaries("PR-Z").read_text().splitlines())
        self.assertFalse(set(z.values()) & set(tokens.values()))  # fresh per probe
        with zipfile.ZipFile(L.archive("PR-Z")) as zf:
            self.assertEqual(zf.namelist()[0], "MANIFEST.md")
            self.assertEqual(len(zf.namelist()), 14)
        body = (L.files_dir("PR-F13") / "f03.md").read_text()
        self.assertGreater(len(body), 1500)
        self.assertEqual(body.upper().count("CANARY"), 1)
        # a different seed gives different canaries, the same seed the same ones
        self.assertEqual(bi.probe_files("s", "PR-Z"), bi.probe_files("s", "PR-Z"))
        self.assertNotEqual(bi.probe_files("s", "PR-Z")["f01.md"], bi.probe_files("t", "PR-Z")["f01.md"])

    def test_manifest_records_commits_hashes_versions_and_warnings(self) -> None:
        self.build(probe_seed="seed-1")
        text = (self.root / "inputs-manifest.md").read_text(encoding="utf-8")
        for commit in (self.specs_commit, self.code_commit):
            self.assertIn(commit, text)
        self.assertIn(bi.VERSION, text)
        self.assertIn(g.GENERATOR_VERSION, text)
        self.assertIn("ah 0.0.0-fake", text)
        recorded = layout.parse_recorded_hashes(text)
        self.assertIn("RQ/packed.md", recorded)
        self.assertIn("RS/files/MANIFEST.md", recorded)
        self.assertIn("LD2/MANIFEST.md", recorded)
        self.assertIn("RQ-P-CG-r1/prompt.txt", recorded)
        self.assertNotIn("RQ/canaries.tsv", recorded)
        for key, digest in recorded.items():
            self.assertEqual(sha(self.L().path_of_key(key).read_bytes()), digest, key)
        # no defect text in the committable files
        for f in (self.root / "inputs-manifest.md", self.L().planted_manifest):
            for d in DEFECTS:
                self.assertNotIn(d.replacement, f.read_text())
        self.assertEqual(json.loads(self.L().planted_manifest.read_text())["hunks"], 2)


class Check(Fixture):
    def setUp(self) -> None:
        super().setUp()
        self.build()

    def problems(self, *needles: str) -> list[str]:
        got = self.check()
        for n in needles:
            self.assertTrue(any(n in p for p in got), (n, got))
        return got

    def test_a_clean_tree_has_no_problems_and_the_cli_exits_0(self) -> None:
        self.assertEqual(self.check(), [])
        run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "build_inputs.py"), *a],  # noqa: E731
                                        capture_output=True, text=True)
        r = run("--check", "--root", str(self.root), "--inputs-dir", str(self.bulk))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("inputs ok", r.stdout)

    def test_cli_check_uses_the_bulk_pointer_and_fails_on_a_change(self) -> None:
        (self.bulk / "BP" / "packed.md").write_text("changed\n")
        r = subprocess.run([sys.executable, "-I", str(HERE / "build_inputs.py"), "--check", "--root",
                            str(self.root)], capture_output=True, text=True)
        self.assertEqual(r.returncode, 1)
        self.assertIn("BP/packed.md", r.stdout)
        self.assertIn("MISMATCH", r.stdout)

    def test_a_changed_shape_file_is_named(self) -> None:
        (self.bulk / "RQ/files/specs__spec__Store.md").write_text("edited\n")
        self.problems("RQ/files/specs__spec__Store.md: sha256 differs", "differs between files/ and packed.md")

    def test_a_changed_prompt_is_named(self) -> None:
        self.L().prompt("BP-Z-GM-r2").write_text("other\n")
        self.problems("BP-Z-GM-r2/prompt.txt")

    def test_a_missing_record_and_a_missing_file(self) -> None:
        mp = self.root / "inputs-manifest.md"
        mp.write_text("\n".join(ln for ln in mp.read_text().splitlines() if not ln.endswith("RS/archive.zip")))
        self.problems("RS/archive.zip: unrecorded")
        self.build()
        (self.bulk / "LD3" / "MANIFEST.md").unlink()
        self.problems("LD3/MANIFEST.md")

    def test_the_source_text_instead_of_the_planted_copy_is_caught_everywhere(self) -> None:
        L = self.L()
        src = (self.shared / "specs" / "spec" / "P1.md").read_text()  # the unplanted text
        f = L.files_dir("RS") / "spec__P1.md"
        f.write_text(src)
        self.problems("files/spec__P1.md is not the planted copy")
        # P shape of a rung, even when the manifest hash is re-recorded by an unwary rebuild
        text = L.packed("LD2").read_text().replace("The grace period is 30 seconds.", "The grace period is 5 minutes.")
        L.packed("LD2").write_text(text)
        self.problems("LD2: packed.md section spec/P1.md is not the planted copy")

    def test_shape_disagreements(self) -> None:
        L = self.L()
        (L.files_dir("RQ") / "extra.md").write_text("x")
        self.problems("RQ: files/ holds")
        (L.files_dir("RQ") / "extra.md").unlink()
        self.assertEqual(self.check(), [])
        with zipfile.ZipFile(L.archive("BP"), "w") as z:  # an archive with a missing member
            z.writestr("MANIFEST.md", "x")
        self.problems("BP: archive.zip holds")

    def test_packed_token_count_must_match_the_files_within_5_percent(self) -> None:
        L = self.L()
        p = L.packed("BP")
        p.write_text(p.read_text() + "\n<!-- " + "x" * 40000 + " -->\n")
        self.problems("BP: packed.md is")

    def test_probe_canaries_must_match_the_files(self) -> None:
        L = self.L()
        text = L.canaries("PR-F13").read_text().replace("f01.md\t", "f01.md\tdead", 1)
        L.canaries("PR-F13").write_text(text)
        self.problems("PR-F13: canaries.tsv does not match")

    def test_check_against_the_source_repository_reverifies_the_planted_copy(self) -> None:
        mine = self.tmp / "planted-copy"
        shutil.copytree(self.planted, mine)  # the shared copy is read-only for the tests
        self.assertEqual(self.check(source=self.shared / "specs", planted_dir=mine), [])
        (mine / "files/spec/P1.md").write_text("tampered\n")
        self.assertTrue(any("P1.md" in p for p in self.check(source=self.shared / "specs", planted_dir=mine)))

    def test_a_tree_with_nothing_recorded_fails_cleanly(self) -> None:
        (self.root / "inputs-manifest.md").unlink()
        got = self.check()
        self.assertEqual(len(got), 1)
        self.assertIn("cannot read the recorded hashes", got[0])


class Refusals(Fixture):
    def test_a_snapshot_at_another_commit_than_the_table_pins_is_refused(self) -> None:
        self.cluster("qa")["resolved_at"][0]["commit"] = "0" * 40
        with self.assertRaises(bi.BuildError) as e:
            self.build()
        self.assertIn("pins", str(e.exception))

    def test_a_planted_copy_built_at_another_commit_is_refused(self) -> None:
        make = self.tmp / "specs2"
        shutil.copytree(self.shared / "specs", make)
        (make / "README.md").write_text("second\n")
        git(make, "commit", "-qam", "second")
        planted.build(make, self.tmp / "planted2", git(make, "rev-parse", "HEAD"), RS_FILES, DEFECTS,
                      cluster="qb")
        with self.assertRaises(bi.BuildError) as e:
            self.build(planted_dir=self.tmp / "planted2")
        self.assertIn("planted copy was built at", str(e.exception))

    def test_every_rung_must_hold_all_planted_files(self) -> None:
        keyed = self.tmp / "planted3"
        planted.build(self.shared / "specs", keyed, self.specs_commit, RS_FILES + ("spec/Fin.md",),
                      (*DEFECTS, planted.Defect("T3", "within", "spec/Fin.md", "finance", "finances",
                                                "spec/Fin.md", "# Fin", "x")), cluster="qb")
        with self.assertRaises(bi.BuildError) as e:
            self.build(planted_dir=keyed)
        self.assertIn("planted files", str(e.exception))

    def test_a_missing_planted_dir_is_an_error_not_an_unplanted_build(self) -> None:
        with self.assertRaises(bi.BuildError):
            self.build(planted_dir=None)

    def test_a_prompt_that_differs_from_the_prompts_manifest_is_refused(self) -> None:
        (self.prompts_dir / "qa" / "P.txt").write_text("tampered\n")
        with self.assertRaises(bi.BuildError) as e:
            self.build()
        self.assertIn("manifest.json", str(e.exception))

    def test_a_stale_persona_or_neighbour_list_is_reported_not_edited(self) -> None:
        self.write_prompts({"qa": "An older persona"})
        res = self.build()
        self.assertTrue(any("RQ-P-CG-r1: persona 'An older persona'" in w for w in res["warnings"]))
        self.assertIn("An older persona", self.L().prompt("RQ-P-CG-r1").read_text())  # verbatim

    def test_a_cluster_with_a_missing_file_at_the_pin_is_refused(self) -> None:
        self.cluster("qh")["files"]["~/specs"].append(entry("spec/Nope.md"))
        with self.assertRaises(bi.BuildError) as e:
            self.build()
        self.assertIn("missing at the pinned commit", str(e.exception))


class Helpers(unittest.TestCase):
    def test_assemble_packed(self) -> None:
        self.assertEqual(bi.assemble_packed("M\n\n", ["a\n", "b"]), "M\n\na\n\nb\n")

    def test_strip_markers_and_section_holds(self) -> None:
        self.assertEqual(bi.strip_markers("text\n\n<!-- one -->\n<!-- two\nlines -->\n"), "text")
        self.assertEqual(bi.strip_markers("text <!-- inline --> more\n"), "text <!-- inline --> more")
        self.assertTrue(bi.section_holds("\nbody\n\n<!-- h -->\n\n", "body\n"))
        self.assertFalse(bi.section_holds("\nbody and more\n", "body\n"))
        self.assertFalse(bi.section_holds("\nbod\n", "body\n"))

    def test_sections_follow_manifest_order_and_report_gaps(self) -> None:
        rows = [{"path": "a.md"}, {"path": "b.md"}]
        self.assertEqual(bi.sections("x\n## `a.md`\n\nA\n## `b.md`\n\nB\n", rows),
                         ["\nA\n", "\nB\n"])
        with self.assertRaises(bi.BuildError):
            bi.sections("## `b.md`\n## `a.md`\n", rows)

    def test_manifest_rows_parse_gen_bundles_manifest(self) -> None:
        with self.assertRaises(bi.BuildError):
            bi.manifest_rows("# nothing\n")
        row = "| review | `n.md` | `d/n.md` | repo | `abcdef0123` | 12 | 3 |"
        (r,) = bi.manifest_rows(row)
        self.assertEqual((r["flat"], r["path"], r["repo"], r["bytes"], r["tokens"]),
                         ("n.md", "d/n.md", "repo", 12, 3))

    def test_md_table_is_padded_like_prettier(self) -> None:
        self.assertEqual(bi.md_table(["A", "Count"], [["xx", "5"], ["y", "12"]], right=(1,)),
                         ["| A   | Count |", "| --- | ----: |", "| xx  |     5 |", "| y   |    12 |"])

    def test_table_tokens_skip_ledgers_and_repeats(self) -> None:
        c = {"files": {"r": [["a.md", 400], ["l.org", 4000, "L"]]}, "primer": {"r": [["a.md", 400], ["p.md", 800]]}}
        self.assertEqual(bi.table_tokens(c), (400 + 800) // 4)

    def test_hash_line_is_sha256sum_form(self) -> None:
        h = "a" * 64
        self.assertEqual(layout.hash_line(h, "RQ/packed.md"), f"{h}  RQ/packed.md")
        with self.assertRaises(layout.LayoutError):
            layout.hash_line("short", "k")
        self.assertEqual(layout.parse_recorded_hashes(layout.hash_line(h, "RQ-P-CG-r1/prompt.txt")),
                         {"RQ-P-CG-r1/prompt.txt": h})

    def test_rung_cluster_keeps_a_shared_path_once_and_rejects_conflicting_pins(self) -> None:
        a = {"name": "a", "files": {"r": [["x.md", 1], ["y.md", 1]]}, "primer": {"r": [["p.md", 1]]},
             "resolved_at": [{"repo": "r", "commit": "1" * 40}], "persona": "P", "tier": "B", "wave": "w"}
        b = {"name": "b", "files": {"r": [["y.md", 1], ["z.md", 1]]}, "primer": {"r": [["p.md", 1]]},
             "resolved_at": [{"repo": "r", "commit": "1" * 40}]}
        rung = bi.rung_cluster("LDx", [a, b])
        self.assertEqual([e[0] for e in rung["files"]["r"]], ["x.md", "y.md", "z.md"])
        self.assertEqual(rung["primer"], a["primer"])
        b["resolved_at"][0]["commit"] = "2" * 40
        with self.assertRaises(bi.BuildError):
            bi.rung_cluster("LDx", [a, b])

    def test_prompt_warnings_compare_persona_and_neighbours(self) -> None:
        cell = rc.get_cell("RQ-P-CG-r1")
        text = ("Review as this kind of expert: Db expert.\n\nMaterial. flag an external dependency: "
                "x, y.\n")
        ok = {"persona": "Db expert", "seams": ["y", "x"]}
        self.assertEqual(bi.prompt_warnings(cell, text, ok), [])
        self.assertEqual(len(bi.prompt_warnings(cell, text, {"persona": "Other", "seams": ["x"]})), 2)
        self.assertEqual(bi.prompt_warnings(cell, text, None), [])


if __name__ == "__main__":
    unittest.main()
