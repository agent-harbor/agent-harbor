#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore slugs slug dedup setext unpiped gpgsign ünïcode symlink symlinked pickaxe tracker's unsnapshotted cacheinfo
"""Tests for spec_lint.py.

Justification for the fixture trees: the real inputs are 1000+ files in about
35 checkouts spread over the machine (and moving: other agents write there), so
every test builds a tiny tree in a temporary directory instead. That is the
only stand-in; the checker itself, the file system and (for the one git test)
real ``git`` are used unmocked. The git-date check otherwise takes an injected
date function, because commit dates of a fixture would depend on the clock.

The snapshot-mode tests (``Snapshot*``) build throw-away git repositories with
``git init`` and ``git commit`` in a temporary directory and run the real
``git ls-tree``/``git show``/``git log`` against them. That is the only stand-in
and it is deliberate: the snapshot mode exists to read a commit and NOT the
working tree, so the tests need a repository whose commit and working tree
differ (hermetic, offline, fixed commit dates through ``GIT_COMMITTER_DATE``),
which no mock of ``git`` could show to behave like git. The real inputs are
about 35 checkouts of other people's repositories at moving commits.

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


# --------------------------------------------------------------------------- #
# snapshot mode
# --------------------------------------------------------------------------- #


class GitRepo:
    """A throw-away git repository: ``commit({"a.md": "text"}, date="2021-03-04")`` returns the sha."""

    def __init__(self, parent: str, name: str):
        self.root = os.path.join(parent, name)
        os.makedirs(self.root)
        self.env = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null")
        self.git("init", "-q", "-b", "main")

    def git(self, *a, date: str = "2021-03-04T10:00:00") -> str:
        env = dict(self.env, GIT_AUTHOR_DATE=date, GIT_COMMITTER_DATE=date)
        r = subprocess.run(["git", "-C", self.root, "-c", "user.name=t", "-c", "user.email=t@x",
                            "-c", "commit.gpgsign=false", *a], check=True, capture_output=True, env=env, text=True)
        return r.stdout.strip()

    def write(self, files: dict) -> None:
        for rel, text in files.items():
            p = os.path.join(self.root, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            with open(p, "w", encoding="utf-8") as fh:
                fh.write(text)

    def commit(self, files: dict, date: str = "2021-03-04T10:00:00", message: str = "c") -> str:
        self.write(files)
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message, date=date)
        return self.git("rev-parse", "HEAD")

    def symlink(self, rel: str, target: str) -> None:
        p = os.path.join(self.root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        os.symlink(target, p)


class SnapBase(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.parent = os.path.join(self._tmp.name, "ws")
        os.makedirs(self.parent)

    def repo(self, name: str) -> GitRepo:
        return GitRepo(self.parent, name)

    def group(self, **commits) -> sl.SnapshotGroup:
        return sl.SnapshotGroup({os.path.join(self.parent, n): c for n, c in commits.items()})

    def lint(self, grp: sl.SnapshotGroup, name: str, rel: str, check: str | None = None) -> list:
        co = grp.checkout(os.path.join(self.parent, name))
        return [f for f in sl.lint_file(co, rel).findings if check is None or f.check == check]


class SnapshotReadsTheCommitTests(SnapBase):
    def test_link_to_file_present_at_commit_but_gone_from_working_tree_is_fine(self):
        r = self.repo("a")
        sha = r.commit({"spec/a.md": "[x](b.md)\n", "spec/b.md": "# B\n"})
        os.remove(os.path.join(r.root, "spec/b.md"))  # working tree no longer has it
        self.assertEqual(self.lint(self.group(a=sha), "a", "spec/a.md", "link-file"), [])
        # the working-tree driver does see the broken link: the two modes really differ
        self.assertEqual(len(sl.lint_file(sl.Checkout(r.root), "spec/a.md").findings), 1)

    def test_link_to_file_only_in_working_tree_is_a_finding(self):
        r = self.repo("a")
        sha = r.commit({"a.md": "[x](new.md)\n"})
        r.write({"new.md": "# untracked\n"})  # exists on disk, not at the commit
        fs = self.lint(self.group(a=sha), "a", "a.md", "link-file")
        self.assertEqual(len(fs), 1)
        self.assertIn("new.md", fs[0].detail)

    def test_text_is_read_from_the_commit_not_the_working_tree(self):
        r = self.repo("a")
        sha = r.commit({"a.md": "[x](gone.md)\n"})
        r.write({"a.md": "no links any more\n"})  # edited after the snapshot commit
        fs = self.lint(self.group(a=sha), "a", "a.md", "link-file")
        self.assertEqual(len(fs), 1)

    def test_anchor_is_resolved_in_the_snapshot_of_the_target(self):
        r = self.repo("a")
        sha = r.commit({"a.md": "[ok](b.md#old-title) [bad](b.md#new-title)\n", "b.md": "# Old title\n"})
        r.write({"b.md": "# New title\n"})
        fs = self.lint(self.group(a=sha), "a", "a.md", "link-anchor")
        self.assertEqual([("new-title" in f.detail) for f in fs], [True])

    def test_exact_case_and_directories(self):
        r = self.repo("a")
        sha = r.commit({"a.md": "[d](docs/) [w](Docs/B.md) [ok](docs/B.md)\n", "docs/B.md": "x\n"})
        fs = self.lint(self.group(a=sha), "a", "a.md", "link-file")
        self.assertEqual(len(fs), 1)
        self.assertIn("Docs/B.md", fs[0].detail)

    def test_link_through_a_symlink_and_to_a_symlink(self):
        r = self.repo("a")
        r.write({"real/b.md": "# B\n", "a.md": "[x](alias/b.md#b) [y](link.md#b) [z](alias/nope.md)\n"})
        r.symlink("alias", "real")
        r.symlink("link.md", "real/b.md")
        sha = r.commit({})
        fs = self.lint(self.group(a=sha), "a", "a.md")
        self.assertEqual([f.detail for f in fs if "nope" not in f.detail], [])
        self.assertEqual(len([f for f in fs if "nope" in f.detail]), 1)

    def test_front_matter_date_comes_from_the_history_of_the_commit(self):
        r = self.repo("a")
        fm = "---\nstatus: Draft\nlast_updated: 2020-01-01\n---\n"
        old = r.commit({"a.md": fm}, date="2021-03-04T10:00:00")
        new = r.commit({"b.md": "x\n"}, date="2022-05-06T10:00:00")  # touches another file
        co = self.group(a=old).checkout(os.path.join(self.parent, "a"))
        self.assertEqual(co.file_date("a.md"), dt.date(2021, 3, 4))
        self.assertEqual(len(self.lint(self.group(a=new), "a", "a.md", "front-matter-date")), 1)
        # a commit before the file existed has no date: no finding
        first = r.git("rev-list", "--max-parents=0", "HEAD")
        self.assertIsNone(self.group(a=first).checkout(os.path.join(self.parent, "a")).file_date("b.md"))

    def test_git_is_only_asked_to_read(self):
        r = self.repo("a")
        r.commit({"a.md": "x\n"})
        for bad in ("checkout", "reset", "stash", "fetch", "commit", "add"):
            with self.assertRaises(sl.GitError):
                sl.run_git(r.root, bad)
        with self.assertRaises(sl.GitError):
            sl.run_git(r.root, "show", "no-such-commit:a.md")
        # reading left the repository exactly as it was
        self.assertEqual(r.git("status", "--porcelain"), "")

    def test_unknown_commit_is_an_error_not_a_crash_of_the_checks(self):
        r = self.repo("a")
        r.commit({"a.md": "x\n"})
        co = self.group(a="0" * 40).checkout(r.root)
        with self.assertRaises(sl.GitError):
            sl.lint_file(co, "a.md")


class SnapshotSiblingTests(SnapBase):
    def test_external_link_is_resolved_in_the_sibling_snapshot(self):
        a, b = self.repo("a"), self.repo("b")
        sa = a.commit({"s/a.md": "[ok](../../b/x.md) [bad](../../b/y.md)\n"})
        sb = b.commit({"x.md": "# X\n"})
        b.write({"y.md": "on disk only\n"})
        fs = self.lint(self.group(a=sa, b=sb), "a", "s/a.md")
        self.assertEqual([(f.check, f.status) for f in fs], [("link-file-external", "candidate")])
        self.assertIn("y.md", fs[0].detail)
        self.assertIn(sb[:10], fs[0].detail)

    def test_sibling_without_snapshot_is_undecidable_not_a_candidate(self):
        a = self.repo("a")
        sa = a.commit({"a.md": "[x](../nobody/x.md)\n"})
        fs = self.lint(self.group(a=sa), "a", "a.md")
        self.assertEqual([(f.check, f.status) for f in fs], [("link-file-external", "undecidable")])
        self.assertIn(sl.UNDECIDABLE, fs[0].detail)

    def test_sibling_found_by_directory_name_in_another_workspace(self):
        a = self.repo("a")
        os.makedirs(os.path.join(self._tmp.name, "other-ws"))
        other = GitRepo(os.path.join(self._tmp.name, "other-ws"), "b")
        sa = a.commit({"a.md": "[ok](../b/x.md) [bad](../b/z.md)\n"})
        so = other.commit({"x.md": "x\n"})
        grp = sl.SnapshotGroup({a.root: sa, other.root: so})
        fs = [f for f in sl.lint_file(grp.checkout(a.root), "a.md").findings]
        self.assertEqual([("z.md" in f.detail, f.status) for f in fs], [(True, "candidate")])

    def test_renamed_pm_repository_is_looked_up_under_its_old_name(self):
        a, spec = self.repo("a"), self.repo("codetracer-specs")
        sa = a.commit({"a.md": "[ok](../codetracer-pm/spec/x.md) [bad](../codetracer-pm/spec/y.md)\n"})
        ss = spec.commit({"spec/x.md": "x\n"})
        fs = self.lint(self.group(a=sa, **{"codetracer-specs": ss}), "a", "a.md")
        self.assertEqual([("y.md" in f.detail, f.status) for f in fs], [(True, "candidate")])

    def test_target_only_on_the_unstable_branch_is_promotion_lag(self):
        a, b = self.repo("a"), self.repo("b")
        sa = a.commit({"a.md": "[x](../b/t.md) [y](../b/never.md)\n"})
        sb = b.commit({"x.md": "x\n"})
        b.git("checkout", "-q", "-b", "agents")
        sb_agents = b.commit({"t.md": "landed on agents only\n"})
        grp = sl.SnapshotGroup({a.root: sa, b.root: sb}, unstable={b.root: sb_agents})
        fs = sorted(sl.lint_file(grp.checkout(a.root), "a.md").findings, key=lambda f: f.line + len(f.detail))
        self.assertEqual(sorted((("t.md" in f.detail), f.status) for f in fs),
                         [(False, "candidate"), (True, "promotion-lag")])

    def test_nested_repository_wins_over_the_enclosing_one(self):
        outer, inner = self.repo("outer"), None
        os.makedirs(os.path.join(outer.root, "sub"), exist_ok=True)
        inner = GitRepo(outer.root, "sub-repo")
        si = inner.commit({"x.md": "x\n"})
        so = outer.commit({"a.md": "[ok](sub-repo/x.md) [bad](sub-repo/y.md)\n"})
        grp = sl.SnapshotGroup({outer.root: so, inner.root: si})
        fs = sl.lint_file(grp.checkout(outer.root), "a.md").findings
        self.assertEqual([("y.md" in f.detail, f.check) for f in fs], [(True, "link-file-external")])

    def test_unsnapshotted_submodule_paths_are_not_judged(self):
        outer = self.repo("outer")
        outer.commit({"a.md": "[x](vendor/lib/x.md)\n", "keep": "k\n"})
        sub = self.repo("elsewhere")
        sub_sha = sub.commit({"x.md": "x\n"})
        outer.git("update-index", "--add", "--cacheinfo", f"160000,{sub_sha},vendor/lib")
        outer.git("commit", "-q", "-m", "gitlink")
        sha = outer.git("rev-parse", "HEAD")
        self.assertEqual(self.lint(self.group(outer=sha), "outer", "a.md"), [])


class SnapshotRunTests(SnapBase):
    def master(self, a_root, **kw):
        cl = {"name": "c1", "tier": "A", "files": {a_root: [["s/a.md", 1], ["s/gone.md", 1], ["s/data.json", 1]]},
              "resolved_at": [{"repo": a_root, "ref": "origin/dev", "commit": kw["sha"], "date": "x"}]}
        return {"refs": {a_root: {"ref": "origin/dev", "commit": kw["sha"], "date": "x"}},
                "clusters": [cl,
                             {"name": "unresolved", "tier": "B", "files": {a_root: [["s/a.md", 1]]}},
                             {"name": "partial", "tier": "B", "needs_attention": True,
                              "attention_reasons": ["1 of 2 listed files have no match"],
                              "missing_at_ref": [{"path": "s/old.md"}],
                              "unresolved_checkouts": ["~/nowhere"],
                              "files": {a_root: [["s/a.md", 1]], "~/nowhere": [["x.md", 1]]},
                              "resolved_at": [{"repo": a_root, "ref": "origin/dev", "commit": kw["sha"], "date": "x"}]},
                             {"name": "tier-c", "tier": "C", "files": {a_root: [["s/a.md", 1]]}, "resolved_at": []}]}

    def test_run_snapshot_lints_resolved_clusters_and_lists_the_rest(self):
        r = self.repo("a")
        sha = r.commit({"s/a.md": "[x](missing.md) `a/none.md`\n", "s/data.json": "{}\n"})
        res = sl.run_snapshot(self.master(r.root, sha=sha), "AB", home=None)
        self.assertEqual(res["files_linted"], 1)
        self.assertEqual({(s["file"].split("/")[-1], s["reason"]) for s in res["files_skipped"]},
                         {("gone.md", "missing at the commit"), ("data.json", "not a .md/.org file")})
        self.assertEqual(res["clusters_skipped"], [{"cluster": "unresolved", "reason": "no resolved_at"}])
        self.assertEqual([c["cluster"] for c in res["clusters_partial"]], ["partial"])
        self.assertEqual(res["clusters_partial"][0]["missing_at_ref"], ["s/old.md"])
        self.assertEqual([f.check for f in res["findings"]], ["link-file", "path-ref"])
        self.assertEqual(res["findings"][0].commit, sha)
        self.assertEqual(res["findings"][0].clusters, ["c1", "partial"])
        self.assertEqual([f.status for f in res["findings"]], ["candidate", "counts-only"])
        self.assertEqual(res["snapshot"], {r.root: sha})

    def test_cluster_filter_and_cli_reproduction_command(self):
        import contextlib
        import io
        import json
        r = self.repo("a")
        sha = r.commit({"s/a.md": "[x](missing.md)\n# H\n\n| a | b |\n| - | - |\n| 1 |\n", "s/data.json": "{}\n"})
        mp = os.path.join(self._tmp.name, "master.json")
        with open(mp, "w", encoding="utf-8") as fh:
            json.dump(self.master(r.root, sha=sha), fh)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            rc = sl.main(["--snapshot", "--master", mp, "--check", "link-file", "--cluster", "c1"])
        self.assertEqual(rc, 0)
        lines = out.getvalue().strip().splitlines()
        self.assertEqual(len(lines), 1)
        self.assertIn("link-file [candidate]", lines[0])
        self.assertIn("s/a.md:1", lines[0])
        self.assertIn("@" + sha[:10], lines[0])
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            sl.main(["--snapshot", "--master", mp, "--repo", os.path.join(self._tmp.name, "elsewhere")])
        self.assertEqual(out.getvalue(), "")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            sl.main(["--snapshot", "--master", mp, "--repo", r.root, "--status", "counts-only"])
        self.assertEqual(len(out.getvalue().splitlines()), 0)
        jp = os.path.join(self._tmp.name, "out.json")
        with contextlib.redirect_stdout(io.StringIO()):
            sl.main(["run", "--snapshot", "--master", mp, "--json", jp, "--cluster", "c1"])
        with open(jp, encoding="utf-8") as fh:
            data = json.load(fh)
        self.assertEqual({f["check"] for f in data["findings"]}, {"link-file", "table"})
        self.assertTrue(all(f["commit"] == sha for f in data["findings"]))

    def test_unknown_commit_in_the_table_is_reported_as_an_error(self):
        import contextlib
        import io
        import json
        r = self.repo("a")
        r.commit({"s/a.md": "x\n"})
        mp = os.path.join(self._tmp.name, "master.json")
        with open(mp, "w", encoding="utf-8") as fh:
            json.dump(self.master(r.root, sha="1" * 40), fh)
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            self.assertEqual(sl.main(["--snapshot", "--master", mp]), 2)
        self.assertIn("error:", err.getvalue())


class StatusTests(Base):
    def test_check_status_table(self):
        self.assertEqual({c for c, s in sl.CHECK_STATUS.items() if s == sl.CANDIDATE},
                         {"link-file", "link-file-external", "link-anchor", "dup-heading-target", "table", "org-drawer"})
        self.assertEqual({c for c, s in sl.CHECK_STATUS.items() if s == sl.COUNTS_ONLY}, {"path-ref", "section-ref"})
        self.assertEqual(set(sl.CHECK_STATUS), set(sl.CHECKS))
        self.assertEqual(sl.Finding("path-ref", "MEDIUM", "a.md", 1, "q", "d").status, "counts-only")
        self.assertEqual(sl.Finding("table", "MEDIUM", "a.md", 1, "q", "d").status, "candidate")

    def test_working_tree_findings_carry_a_status(self):
        t = self.tree({"a.md": "[x](gone.md)\n`docs/none.md`\n", "docs/z.md": "z\n"})
        self.assertEqual({(f.check, f.status) for f in t.lint("a.md")},
                         {("link-file", "candidate"), ("path-ref", "counts-only")})

    def test_sample_takes_candidates_only(self):
        import contextlib
        import io
        import json
        fs = [sl.Finding("link-file", "HIGH", "a.md", 1, "q", "d1", clusters=["c"]),
              sl.Finding("path-ref", "MEDIUM", "a.md", 2, "q", "d2", clusters=["c"]),
              sl.Finding("link-file-external", "MEDIUM", "a.md", 3, "q", "d3", clusters=["c"], status=sl.UNDECIDABLE)]
        p = os.path.join(tempfile.mkdtemp(), "f.json")
        self.addCleanup(lambda: os.remove(p))
        with open(p, "w", encoding="utf-8") as fh:
            json.dump({"findings": [vars(f) for f in fs]}, fh)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            sl.main(["sample", "--json", p, "--n", "10", "--seed", "1"])
        self.assertEqual([json.loads(x)["check"] for x in out.getvalue().splitlines()], ["link-file"])
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            sl.main(["sample", "--json", p, "--n", "10", "--seed", "1", "--all"])
        self.assertEqual(len(out.getvalue().splitlines()), 3)


def _f(check, file, line, quote, detail, root="/r", **kw):
    return {"check": check, "root": root, "file": file, "line": line, "quote": quote, "detail": detail,
            "id": f"{check}-{file}-{line}", "clusters": ["c"], **kw}


class CompareTests(unittest.TestCase):
    def test_key_ignores_line_numbers(self):
        a = _f("link-file", "a.md", 3, "[x](gone.md)", "link target 'gone.md' does not exist")
        b = _f("link-file", "a.md", 99, "[x](gone.md)", "link target 'gone.md' does not exist")
        self.assertEqual(sl.finding_key(a), sl.finding_key(b))
        self.assertNotEqual(sl.finding_key(a), sl.finding_key(_f("link-file", "a.md", 3, "q", "link target 'other.md' does not exist")))

    def test_disappeared_new_and_still_present(self):
        old = [
            _f("link-file", "old.md", 1, "[a](x.md)", "link target 'x.md' does not exist"),  # moved + link fixed
            _f("link-file", "keep.md", 1, "[a](y.md)", "link target 'y.md' does not exist"),  # unchanged
            _f("link-file", "keep.md", 5, "[a](z.md)", "link target 'z.md' does not exist"),  # line still there
            _f("link-file", "dropped.md", 1, "[a](q.md)", "link target 'q.md' does not exist"),  # file left the set
        ]
        new = [
            _f("link-file", "spec/keep.md", 1, "[a](y.md)", "link target 'y.md' does not exist"),
            _f("link-file", "spec/keep.md", 7, "[b](n.md)", "link target 'n.md' does not exist"),  # new text
            _f("link-file", "added.md", 1, "[b](m.md)", "link target 'm.md' does not exist"),  # new file
        ]
        # keep.md moved to spec/keep.md; old.md moved to spec/old.md
        remap = {("/r", "keep.md"): "spec/keep.md", ("/r", "old.md"): "spec/old.md"}
        old_files = {("/r", "old.md"), ("/r", "keep.md"), ("/r", "dropped.md")}
        new_files = {("/r", "spec/old.md"), ("/r", "spec/keep.md"), ("/r", "added.md")}
        texts = {("/r", "spec/old.md"): "[a](moved/x.md)\n", ("/r", "spec/keep.md"): "[a](y.md)\n[a](z.md)\n"}
        res = sl.compare_runs(old, new, remap, old_files, new_files,
                              old_text=lambda r, p: "[b](n.md)\n" if p == "keep.md" else None,
                              new_text=lambda r, p: texts.get((r, p)))
        self.assertEqual(res["still_present"], 1)
        self.assertEqual({(f["file"], f["cause"]) for f in res["disappeared"]}, {
            ("old.md", "line changed or removed"),
            ("keep.md", "resolved differently (same line still present)"),
            ("dropped.md", "file-not-in-new-run")})
        self.assertEqual({(f["file"], f["cause"]) for f in res["new"]}, {
            ("spec/keep.md", "resolved differently (same line existed before)"),
            ("added.md", "file-not-in-old-run")})

    def test_matching_is_one_to_one(self):
        o = _f("link-file", "a.md", 1, "[a](x.md)", "link target 'x.md' does not exist")
        res = sl.compare_runs([o, dict(o, line=2)], [dict(o, line=9)], {}, {("/r", "a.md")}, {("/r", "a.md")})
        self.assertEqual((res["still_present"], len(res["disappeared"]), len(res["new"])), (1, 1, 0))

    def test_remap_table_reads_the_clusters(self):
        m = {"clusters": [{"remapped": [{"checkout": "/r", "from": "a.md", "to": "spec/a.md"}]}, {}]}
        self.assertEqual(sl.remap_table(m), {("/r", "a.md"): "spec/a.md"})


class DedupTests(SnapBase):
    def test_tokens_per_check(self):
        self.assertEqual(sl.finding_tokens(_f("link-file", "a.md", 1, "q", "link target '../x/Foo.md#h' does not exist")), [["foo.md"]])
        self.assertEqual(sl.finding_tokens(_f("link-anchor", "a.md", 1, "q", "anchor '#My-Frag' matches no heading")), [["my-frag"]])
        self.assertIn("cells", sl.finding_tokens(_f("table", "a.md", 1, "q", "row has 3 cells"))[0])
        self.assertIn("drawer", sl.finding_tokens(_f("org-drawer", "a.md", 1, "q", "x"))[0])

    def test_load_tracker_reads_open_issues_at_a_ref_and_dedup_finds_them(self):
        r = self.repo("pm")
        r.commit({"issues/2026-01-01-spec-a-links-to-gone.md": "# `spec/A.md` links to Gone.md\nline 4\n",
                  "issues/2026-01-02-unrelated.md": "Mentions A.md only, nothing about the link\n",
                  "issues/2026-01-03-other.md": "nothing\n", "README.md": "A.md Gone.md\n"})
        r.git("branch", "feature")
        tr = sl.load_tracker("pm", r.root, "main")
        self.assertEqual(len(tr.issues), 3)  # only below issues/
        self.assertEqual(tr.date, "2021-03-04")
        res = sl.dedup_findings(
            [_f("link-file", "spec/A.md", 4, "q", "link target 'Gone.md' does not exist"),
             _f("link-file", "spec/A.md", 5, "q", "link target 'Other.md' does not exist"),
             _f("link-file", "spec/B.md", 5, "q", "link target 'Gone.md' does not exist")],
            lambda f: [tr])
        self.assertEqual(res[0]["strict"], ["pm:issues/2026-01-01-spec-a-links-to-gone.md"])
        self.assertEqual(res[1]["strict"], [])
        self.assertEqual(len(res[1]["loose"]), 2)  # two issues name A.md
        self.assertEqual((res[2]["strict"], res[2]["loose"]), ([], []))

    def test_empty_tracker(self):
        r = self.repo("pm")
        r.commit({"a.md": "x\n"})
        self.assertEqual(sl.load_tracker("pm", r.root, "main").issues, {})


if __name__ == "__main__":
    unittest.main()
