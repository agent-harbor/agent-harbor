#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore slugs slug dedup setext unpiped gpgsign ünïcode
"""Tests for spec_lint.py.

Justification for the fixture trees: the real inputs are 1000+ files in about
35 checkouts spread over the machine (and moving: other agents write there), so
every test builds a tiny tree in a temporary directory instead. That is the
only stand-in; the checker itself, the file system and (for the one git test)
real ``git`` are used unmocked. The git-date check otherwise takes an injected
date function, because commit dates of a fixture would depend on the clock.

Run: ``python3 -I -m unittest test_spec_lint`` from this directory, or
``python3 -I test_spec_lint.py``.
"""

from __future__ import annotations

import datetime as dt
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import spec_lint as sl  # noqa: E402


class Tree:
    """A throw-away checkout: ``Tree({"a.md": "text"})``."""

    def __init__(self, files: dict, git_date=lambda root, rel: None):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = os.path.join(self._tmp.name, "repo")
        for rel, text in files.items():
            p = os.path.join(self.root, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as fh:
                fh.write(text)
        self.co = sl.Checkout(self.root, git_date)

    def lint(self, rel: str, check: str | None = None) -> list:
        fs = sl.lint_file(self.co, rel).findings
        return [f for f in fs if check is None or f.check == check]

    def close(self) -> None:
        self._tmp.cleanup()


class Base(unittest.TestCase):
    def tree(self, files: dict, **kw) -> Tree:
        t = Tree(files, **kw)
        self.addCleanup(t.close)
        return t


class SlugTests(unittest.TestCase):
    def test_github_rules(self):
        self.assertEqual(sl.github_slug("Hello, World!"), "hello-world")
        self.assertEqual(sl.github_slug("`code` and *em* & more"), "code-and-em--more")
        self.assertEqual(sl.github_slug("[Link text](http://x) here"), "link-text-here")
        self.assertEqual(sl.github_slug("snake_case Name"), "snake_case-name")
        self.assertEqual(sl.github_slug("Trailing mark ✓"), "trailing-mark-")
        self.assertEqual(sl.github_slug("Ünïcode Heading"), "ünïcode-heading")

    def test_html_like_text_in_code_span_survives(self):
        self.assertEqual(sl.github_slug("`repro shell hook <shell>`"), "repro-shell-hook-shell")
        self.assertEqual(sl.github_slug("Plain <b>bold</b> tag"), "plain-bold-tag")

    def test_duplicate_suffixes(self):
        d = sl.Doc("# A\n\n## Same\n\n## Same\n\n## Same\n", "md")
        self.assertEqual([h.slug for h in d.headings], ["a", "same", "same-1", "same-2"])

    def test_heading_numbers(self):
        self.assertEqual(sl.heading_number("3.2 Foo"), "3.2")
        self.assertEqual(sl.heading_number("§4. Bar"), "4")
        self.assertEqual(sl.heading_number("Section 5: Baz"), "5")
        self.assertIsNone(sl.heading_number("2026-11-25 Date heading"))
        self.assertIsNone(sl.heading_number("Overview"))


class LinkFileTests(Base):
    def test_missing_target_is_high(self):
        t = self.tree({"a.md": "# A\n\nSee [b](b.md).\n", "dir/x.md": "# X\n"})
        fs = t.lint("a.md", "link-file")
        self.assertEqual(len(fs), 1)
        self.assertEqual((fs[0].severity, fs[0].line), ("HIGH", 3))
        self.assertIn("b.md", fs[0].detail)

    def test_existing_and_directory_targets_pass(self):
        t = self.tree({"a.md": "[x](dir/x.md) [d](dir/) [e](./dir/x.md?plain=1)\n", "dir/x.md": "# X\n"})
        self.assertEqual(t.lint("a.md"), [])

    def test_wrong_case_is_reported(self):
        t = self.tree({"a.md": "[x](Dir/X.md)\n", "dir/x.md": "# X\n"})
        self.assertEqual(len(t.lint("a.md", "link-file")), 1)

    def test_false_positive_guards(self):
        text = (
            "[web](https://example.com/nope.md) [m](mailto:a@b.c) [t](path/<name>.md) [g](docs/*.md)\n"
            "[abs](/site/route) [h](~/home/x.md) [v](${var}/x.md) [p](path) [u](url)\n"
            "`[code](missing.md)`\n"
            "```\n[fenced](missing.md)\n```\n"
            "<!-- [commented](missing.md) -->\n"
        )
        t = self.tree({"a.md": text})
        self.assertEqual(t.lint("a.md"), [])

    def test_outside_checkout_is_separate_medium(self):
        t = self.tree({"a.md": "[x](../sibling/x.md)\n"})
        fs = t.lint("a.md")
        self.assertEqual([(f.check, f.severity) for f in fs], [("link-file-external", "MEDIUM")])

    def test_angle_bracket_destination_with_space(self):
        t = self.tree({"a.md": "[ok](<my file.md>) [bad](<other file.md>)\n", "my file.md": "x\n"})
        fs = t.lint("a.md", "link-file")
        self.assertEqual(len(fs), 1)
        self.assertIn("other file.md", fs[0].detail)

    def test_reference_definition_and_title(self):
        t = self.tree({"a.md": '[r]: gone.md\n[i](gone2.md "title")\n'})
        self.assertEqual(sorted(f.line for f in t.lint("a.md", "link-file")), [1, 2])

    def test_org_file_link(self):
        t = self.tree({"a.org": "* H\n  see [[file:gone.md][x]] and [[file:a.org][ok]] and [[https://x.y][w]]\n"})
        fs = t.lint("a.org", "link-file")
        self.assertEqual(len(fs), 1)
        self.assertIn("gone.md", fs[0].detail)


class AnchorTests(Base):
    def test_missing_anchor_same_and_other_file(self):
        t = self.tree({
            "a.md": "# Top\n\n## Real Heading\n\n[ok](#real-heading) [bad](#nope) [o](b.md#there) [ob](b.md#absent)\n",
            "b.md": "# B\n\n## There\n",
        })
        fs = t.lint("a.md", "link-anchor")
        self.assertEqual(sorted(f.detail.split("'")[1] for f in fs), ["#absent", "#nope"])

    def test_guards(self):
        t = self.tree({
            "a.md": (
                "# T {#custom-id}\n\n<a id=\"manual\"></a>\n\n"
                "[a](#custom-id) [b](#manual) [c](#L12) [d](#L3-L9) [e](b.org#whatever)\n"
                "[s](#second-1)\n\n## Second\n\n## Second\n"
            ),
            "b.org": "* Anything\n",
        })
        self.assertEqual(t.lint("a.md", "link-anchor"), [])

    def test_case_insensitive_fragment(self):
        t = self.tree({"a.md": "# Heading\n[x](#HEADING)\n"})
        self.assertEqual(t.lint("a.md", "link-anchor"), [])

    def test_setext_heading_anchor(self):
        t = self.tree({"a.md": "Title Here\n==========\n\n[x](#title-here)\n"})
        self.assertEqual(t.lint("a.md", "link-anchor"), [])

    def test_headings_in_fences_are_not_anchors(self):
        t = self.tree({"a.md": "# A\n```\n# Hidden\n```\n[x](#hidden)\n"})
        self.assertEqual(len(t.lint("a.md", "link-anchor")), 1)


class DupHeadingTests(Base):
    def test_link_to_duplicated_heading(self):
        t = self.tree({"a.md": "# A\n\n## Open Questions\n\n## Open Questions\n\n[x](#open-questions) [y](#open-questions-1)\n"})
        fs = t.lint("a.md", "dup-heading-target")
        self.assertEqual(len(fs), 1)
        self.assertEqual(fs[0].line, 7)
        self.assertIn("[3, 5]", fs[0].detail)

    def test_unlinked_duplicates_are_not_findings(self):
        t = self.tree({"a.md": "# A\n\n## Same\n\n## Same\n"})
        self.assertEqual(t.lint("a.md"), [])


class FenceTests(Base):
    def test_unclosed_backtick_fence(self):
        t = self.tree({"a.md": "# A\n\n```nim\ncode\n\nmore text\n"})
        fs = t.lint("a.md", "fence")
        self.assertEqual([f.line for f in fs], [3])

    def test_balanced_variants_pass(self):
        text = "````md\n```\nnested\n```\n````\n\n~~~\ntilde\n~~~\n\n- item\n\n  ```sh\n  x\n  ```\n"
        t = self.tree({"a.md": text})
        self.assertEqual(t.lint("a.md", "fence"), [])

    def test_shorter_close_does_not_close(self):
        t = self.tree({"a.md": "````\ncontent\n```\n"})
        self.assertEqual(len(t.lint("a.md", "fence")), 1)

    def test_inline_triple_backticks_are_not_fences(self):
        t = self.tree({"a.md": "Use ```x``` inline.\n"})
        self.assertEqual(t.lint("a.md", "fence"), [])

    def test_org_blocks(self):
        t = self.tree({"a.org": "* H\n#+begin_src nim\nx\n", "b.org": "* H\n#+BEGIN_SRC nim\nx\n#+END_SRC\n"})
        self.assertEqual([f.line for f in t.lint("a.org", "fence")], [2])
        self.assertEqual(t.lint("b.org", "fence"), [])


class TableTests(Base):
    def test_ragged_rows(self):
        t = self.tree({"a.md": "| a | b | c |\n| - | - | - |\n| 1 | 2 | 3 |\n| 1 | 2 |\n| 1 | 2 | 3 | 4 |\n"})
        self.assertEqual([f.line for f in t.lint("a.md", "table")], [4, 5])

    def test_escaped_pipe_and_unpiped_edges_pass(self):
        t = self.tree({"a.md": "a | b\n- | -\nx \\| y | z\n\ntext after\n"})
        self.assertEqual(t.lint("a.md", "table"), [])

    def test_pipe_in_code_span_splits_like_gfm(self):
        t = self.tree({"a.md": "| a | b |\n|---|---|\n| `x|y` | z |\n"})
        self.assertEqual(len(t.lint("a.md", "table")), 1)

    def test_header_delimiter_mismatch(self):
        t = self.tree({"a.md": "| a | b | c |\n|---|---|\n| 1 | 2 | 3 |\n"})
        fs = t.lint("a.md", "table")
        self.assertEqual([f.line for f in fs], [1])

    def test_table_inside_fence_and_end_at_blank(self):
        t = self.tree({"a.md": "```\n| a | b |\n|---|---|\n| 1 |\n```\n\n| a |\n|---|\n| 1 |\n\n| 1 | 2 |\n"})
        self.assertEqual(t.lint("a.md", "table"), [])


class OrgDrawerTests(Base):
    def test_unclosed_drawer(self):
        t = self.tree({"a.org": "* One\n  :PROPERTIES:\n  :id: 1\n\n* Two\n  :PROPERTIES:\n  :id: 2\n  :END:\n"})
        fs = t.lint("a.org", "org-drawer")
        self.assertEqual([f.line for f in fs], [2])

    def test_unclosed_at_eof_and_stray_end(self):
        t = self.tree({"a.org": "* One\n  :PROPERTIES:\n  :id: 1\n", "b.org": "* One\n  :END:\n"})
        self.assertEqual([f.line for f in t.lint("a.org", "org-drawer")], [2])
        self.assertEqual([f.line for f in t.lint("b.org", "org-drawer")], [2])

    def test_drawer_after_body_is_misplaced(self):
        t = self.tree({"a.org": "* One\n  some text\n  :PROPERTIES:\n  :id: 1\n  :END:\n"})
        fs = t.lint("a.org", "org-drawer")
        self.assertEqual(len(fs), 1)
        self.assertIn("directly follow", fs[0].detail)

    def test_valid_forms_pass(self):
        text = (
            "* TODO One\n  SCHEDULED: <2026-11-26>\n  :PROPERTIES:\n  :id: 1\n  :END:\n"
            "  :LOGBOOK:\n  - note\n  :END:\n"
            "** Child\n:PROPERTIES:\n:CUSTOM_ID: c\n:END:\n"
            "#+begin_src org\n:PROPERTIES:\n#+end_src\n"
        )
        t = self.tree({"a.org": text})
        self.assertEqual(t.lint("a.org", "org-drawer"), [])


class PathRefTests(Base):
    FILES = {
        "specs/Foo.md": "# Foo\n",
        "src/mod/impl.nim": "x\n",
        "specs/a.md": "",
    }

    def test_missing_path_with_existing_first_component(self):
        t = self.tree(dict(self.FILES, **{"specs/a.md": "See `src/mod/impl.nim` and `src/mod/gone.nim`.\n"}))
        fs = t.lint("specs/a.md", "path-ref")
        self.assertEqual(len(fs), 1)
        self.assertIn("gone.nim", fs[0].detail)

    def test_resolution_bases_and_suffix(self):
        t = self.tree(dict(self.FILES, **{"specs/a.md": "`Foo.md` `specs/Foo.md` `./Foo.md` `mod/impl.nim` `src/mod/impl.nim:12`\n"}))
        self.assertEqual(t.lint("specs/a.md", "path-ref"), [])

    def test_skips(self):
        text = (
            "`src/*.nim` `src/<name>.nim` `$HOME/x.md` `~/x.md` `/etc/x.md` `a b/c.md` `src/{a,b}.nim` "
            "`https://x.y/z.md` `Cargo.toml` `src/mod/impl` `other-repo/src/x.nim` `path/to/file.md` `...`\n"
            "```\n`src/mod/missing.nim`\n```\n"
        )
        t = self.tree(dict(self.FILES, **{"specs/a.md": text}))
        self.assertEqual(t.lint("specs/a.md", "path-ref"), [])

    def test_bare_doc_name_and_siblings(self):
        t = self.tree(dict(self.FILES, **{"specs/a.md": "`Missing-Doc.md` and `Elsewhere.md`\n"}))
        other = Tree({"deep/Elsewhere.md": "# E\n"})
        self.addCleanup(other.close)
        t.co.siblings = [other.co]
        fs = t.lint("specs/a.md", "path-ref")
        self.assertEqual([f.detail.split("'")[1] for f in fs], ["Missing-Doc.md"])

    def test_dot_dirs_unknown_dirs_extensions_and_hostnames_are_skipped(self):
        text = "`.repro/workspace.toml` `docs/x/y.md` `.milestones.org` `cache.nixos.org` `snapshot.debian.org` `src/mod/gone.nim`\n"
        t = self.tree(dict(self.FILES, **{"specs/a.md": text, ".repro/keep": "x"}))
        self.assertEqual([f.detail.split("'")[1] for f in t.lint("specs/a.md", "path-ref")], ["src/mod/gone.nim"])

    def test_org_verbatim(self):
        t = self.tree(dict(self.FILES, **{"specs/a.org": "* H\n  see =src/mod/gone.nim= and ~src/mod/impl.nim~\n"}))
        self.assertEqual(len(t.lint("specs/a.org", "path-ref")), 1)


class SectionRefTests(Base):
    DOC = "# Doc\n\n## 1. Intro\n\n## 2. Body\n\n### 2.1 Part\n\n## 3. End\n\n"

    def test_missing_section(self):
        t = self.tree({"a.md": self.DOC + "See §2.2 and §2.1 and Section 3 and section 2 and §1.\n"})
        fs = t.lint("a.md", "section-ref")
        self.assertEqual([f.detail.split("'")[1] for f in fs], ["§2.2"])
        self.assertEqual(fs[0].severity, "HIGH")

    def test_gap_in_top_level_numbers_flagged_beyond_range_skipped(self):
        doc = "# D\n\n## 1. A\n\n## 2. B\n\n## 4. D\n\n"
        t = self.tree({"a.md": doc + "See §1 and §2 and §4. See §3 here. See §9 there.\n"})
        self.assertEqual([f.detail.split("'")[1] for f in t.lint("a.md", "section-ref")], ["§3"])

    def test_qualified_references_are_skipped(self):
        text = self.DOC + (
            "See [Other](other.md) §7.\n"
            "See `Other.md` §7.1.\n"
            "See Section 2.9 of the Other spec.\n"
            "The Foo spec's §2.8 says.\n"
            "Per RFC 9110 Section 2.7.\n"
            "See Durable-State §2.6 and REPORT §2.5 and RunQuota §2.4.\n"
            "See [§2.3](#x) text.\n"
        )
        t = self.tree({"a.md": text})
        self.assertEqual(t.lint("a.md", "section-ref"), [])

    def test_unnumbered_documents_and_code_are_skipped(self):
        t = self.tree({"a.md": "# Doc\n\n## Intro\n\nSee §4.2 and Section 9.\n", "b.md": self.DOC + "`§2.5` and\n```\n§2.6\n```\n"})
        self.assertEqual(t.lint("a.md", "section-ref"), [])
        self.assertEqual(t.lint("b.md", "section-ref"), [])

    def test_documents_that_mostly_cite_elsewhere_are_not_judged(self):
        # 3 refs resolve, 1 does not: judged. 1 resolves, 3 do not: skipped.
        judged = self.DOC + "See §1 and §2 and §2.1 and §2.7.\n"
        skipped = self.DOC + "See §1 and §2.7 and §2.8 and §2.9.\n"
        t = self.tree({"a.md": judged, "b.md": skipped})
        self.assertEqual(len(t.lint("a.md", "section-ref")), 1)
        self.assertEqual(t.lint("b.md", "section-ref"), [])

    def test_bold_numbered_paragraphs_are_sections(self):
        t = self.tree({"a.md": self.DOC + "- **2.4 Resume from a snapshot.** text\n\nSee §2.4 and §2.2 and §1 and §2.\n"})
        self.assertEqual([f.detail.split("'")[1] for f in t.lint("a.md", "section-ref")], ["§2.2"])

    def test_sentence_naming_another_documents_section_is_skipped(self):
        t = self.tree({"a.md": self.DOC + "Use §1 and §2 and §3. Also (§2.8, Durable §4) and see Offering §2.9 there.\n"})
        self.assertEqual(t.lint("a.md", "section-ref"), [])

    def test_headings_are_not_references(self):
        t = self.tree({"a.md": self.DOC + "## See §2.2 heading\n"})
        self.assertEqual(t.lint("a.md", "section-ref"), [])

    def test_milestones_use_companion_spec_numbers(self):
        spec = self.DOC
        org = "* M1\n  Implements §2.1 and §2.2 and §3 and §1 and §2 of this.\n"
        t = self.tree({"X.md": spec, "X.milestones.org": org})
        fs = t.lint("X.milestones.org", "section-ref")
        self.assertEqual([f.detail.split("'")[1] for f in fs], ["§2.2"])


class FrontMatterTests(Base):
    def test_stale_draft_flagged(self):
        d = dt.date(2026, 10, 1)
        t = self.tree({"a.md": "---\nstatus: Draft\nlast_updated: 2026-05-01\n---\n# A\n"}, git_date=lambda r, f: d)
        fs = t.lint("a.md", "front-matter-date")
        self.assertEqual(len(fs), 1)
        self.assertEqual((fs[0].severity, fs[0].line), ("LOW", 3))
        self.assertIn("153 days after", fs[0].detail)

    def test_future_dated_and_within_window(self):
        t = self.tree({"a.md": "---\nstatus: Approved\nlast_updated: 2026-12-01\n---\n", "b.md": "---\nstatus: Draft\nlast_updated: 2026-09-20\n---\n"},
                      git_date=lambda r, f: dt.date(2026, 10, 1))
        self.assertIn("before", t.lint("a.md", "front-matter-date")[0].detail)
        self.assertEqual(t.lint("b.md", "front-matter-date"), [])

    def test_other_statuses_and_missing_data_skipped(self):
        files = {
            "a.md": "---\nstatus: Implemented\nlast_updated: 2020-01-01\n---\n",
            "b.md": "---\nstatus: Draft\n---\n",
            "c.md": "---\nstatus: Draft\nlast_updated: not-a-date\n---\n",
            "d.md": "# no front matter\nstatus: Draft\nlast_updated: 2020-01-01\n",
        }
        t = self.tree(files, git_date=lambda r, f: dt.date(2026, 10, 1))
        for f in files:
            self.assertEqual(t.lint(f, "front-matter-date"), [], f)
        t2 = self.tree({"a.md": "---\nstatus: Draft\nlast_updated: 2020-01-01\n---\n"})  # untracked: no date
        self.assertEqual(t2.lint("a.md", "front-matter-date"), [])

    def test_real_git_date(self):
        t = self.tree({"a.md": "---\nstatus: Draft\nlast_updated: 2020-01-01\n---\n"}, git_date=sl.default_git_date)
        env = dict(os.environ, GIT_AUTHOR_DATE="2021-03-04T10:00:00", GIT_COMMITTER_DATE="2021-03-04T10:00:00",
                   GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")
        def git(*a):
            subprocess.run(["git", "-C", t.root, "-c", "user.name=t", "-c", "user.email=t@x", "-c", "commit.gpgsign=false", *a],
                           check=True, capture_output=True, env=env)
        git("init", "-q")
        git("add", "a.md")
        git("commit", "-q", "-m", "x")
        self.assertEqual(sl.default_git_date(t.co.root, "a.md"), dt.date(2021, 3, 4))
        self.assertEqual(len(t.lint("a.md", "front-matter-date")), 1)


class MarkerTests(Base):
    def test_counts_not_findings(self):
        text = "TODO one, TBD two. FIXME and XXX.\nNOT-TODOS and 0xXXXX stay.\n```\nTODO in code\n```\n"
        t = self.tree({"a.md": text, "b.org": "* TODO Task\n  body TODO later\n* DONE Done TBD\n"})
        r = sl.lint_file(t.co, "a.md")
        self.assertEqual(dict(r.markers), {"TODO": 1, "TBD": 1, "FIXME": 1, "XXX": 1})
        self.assertEqual(r.findings, [])
        rb = sl.lint_file(t.co, "b.org")
        self.assertEqual(dict(rb.markers), {"org-state:TODO": 1, "TODO": 1, "org-state:DONE": 1, "TBD": 1})


class DriverTests(Base):
    def test_unsupported_file_is_skipped(self):
        t = self.tree({"a.json": "{}"})
        self.assertTrue(sl.lint_file(t.co, "a.json").skipped)

    def test_finding_ids_are_stable_and_distinct(self):
        t = self.tree({"a.md": "[a](x.md)\n[b](y.md)\n"})
        a = t.lint("a.md")
        b = Tree({"a.md": "[a](x.md)\n[b](y.md)\n"})
        self.addCleanup(b.close)
        self.assertEqual(len({f.id for f in a}), 2)
        self.assertTrue(all(f.id.startswith("SL-link-file-") for f in a))

    def test_run_master_dedups_files_and_carries_clusters(self):
        t = self.tree({"specs/a.md": "[x](gone.md)\n", "specs/b.md": "# ok\n"})
        master = {"clusters": [
            {"name": "c1", "tier": "A", "files": {t.root: [["specs/a.md", 1], ["specs/b.md", 1]]}},
            {"name": "c2", "tier": "B", "files": {t.root: [["specs/a.md", 1]]}},
            {"name": "c3", "tier": "C", "files": {t.root: [["specs/a.md", 1]]}},
        ]}
        res = sl.run_master(master, "AB")
        self.assertEqual(res["files_linted"], 2)
        self.assertEqual(len(res["findings"]), 1)
        self.assertEqual(res["findings"][0].clusters, ["c1", "c2"])

    def test_stratified_sample_is_seeded_and_spread(self):
        fs = []
        for chk in ("link-file", "table", "fence"):
            for c in ("c1", "c2", "c3"):
                for k in range(5):
                    fs.append(sl.Finding(chk, "MEDIUM", "f.md", k, "q", f"{chk}{c}{k}", clusters=[c]))
        a = sl.stratified_sample(fs, 9, 7)
        b = sl.stratified_sample(fs, 9, 7)
        self.assertEqual([x.id for x in a], [x.id for x in b])
        self.assertEqual({x.check for x in a}, {"link-file", "table", "fence"})
        self.assertEqual(len({x.id for x in a}), 9)
        self.assertEqual(len({(x.check, x.clusters[0]) for x in a}), 9)
        self.assertNotEqual([x.id for x in a], [x.id for x in sl.stratified_sample(fs, 9, 8)])
        self.assertEqual(len(sl.stratified_sample(fs[:2], 10, 1)), 2)


if __name__ == "__main__":
    unittest.main()
