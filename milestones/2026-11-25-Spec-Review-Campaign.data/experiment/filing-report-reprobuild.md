<!-- cspell:disable -->

# Filing report: IR-11 .. IR-16 (reprobuild, reprobuild-specs)

> **Manager-only document. It names private paths. Do not paste it into any public tracker, commit message or document.**

Filed 2026-11-26. All six records are in one tracker and one push.

## Where the records belong (evidence)

- `reprobuild` (public, mainline `dev`, agents land on `agents`) has **no `issues/` directory** and is not in any deviation-register row of `reprobuild-pm/README.md`.
- `~/m/dev/repos/reprobuild-pm.md` says "Governs Reprobuild, RunQuota and ReproOS"; `reprobuild-pm/AGENTS.md` lists `reprobuild` in its table and says "Our own software, including every repository in the table above, goes in `issues/` here". `policies/recording-issues.md` "Which repo": reprobuild, its CLI, stdlib, scripts, docs -> `reprobuild-pm/issues/`.
- `reprobuild-specs` was **renamed to `reprobuild-pm` on 2026-10-02** (`repos/reprobuild-pm.toml`, `[extensions] previously`). There is no `repos/reprobuild-specs.*` fragment. `~/m/dev/reprobuild-specs` is the old-name checkout of the same repository (`origin/latest` at `c40c09c3` is an ancestor of `reprobuild-pm` `latest`). So IR-14, IR-15, IR-16 belong in the same tracker as IR-11..13.
- Consequence for the CRITICAL publication rule: **the tracker for the public repository is the private `reprobuild-pm`**, so the records (IR-12, IR-13 especially) name the private target paths and the existing private decision issue. Nothing was written to any public repository: no clone of `reprobuild` was modified, nothing pushed to it. If the manager wants a sanitized public stub in `reprobuild` itself, none exists and none is allowed by the register.
- Mainline of the tracker: `latest`, direct push (`reprobuild-pm/AGENTS.md` "Landing a change"; fragment `mainline = "latest"`). No managed hooks in the fresh clone (`.git/hooks` held only samples). No gate or queue refused the push; one attempt after a rebase over 3 new upstream commits.

## Records

All in `reprobuild-pm`, branch `latest`, pushed yes, tip after push `69ce1f8f`. Commits (after the rebase, hashes as on `latest`):

| IR    | File under `issues/`                                                                                             | Commit    | Pushed |
| ----- | ---------------------------------------------------------------------------------------------------------------- | --------- | ------ |
| IR-11 | `2026-11-26-ten-user-guide-links-to-the-mode-1-section-use-an-anchor-its-heading-does-not-produce.md`            | `cb91261` | yes    |
| IR-12 | `2026-11-26-relative-links-in-public-reprobuild-docs-name-spec-files-that-are-not-in-the-repository.md`          | `1664e47` | yes    |
| IR-13 | `2026-11-26-public-reprobuild-docs-link-into-the-old-specs-repository-at-paths-that-no-longer-exist.md`          | `9bb795a` | yes    |
| IR-14 | `2026-11-26-two-specs-link-to-issue-files-deleted-when-the-issues-were-closed.md`                                | `a8c63da` | yes    |
| IR-15 | `2026-11-26-35-property-drawers-in-three-plans-sit-under-indented-or-wrapped-headings-that-org-does-not-read.md` | `7455707` | yes    |
| IR-16 | `2026-11-26-four-table-rows-contain-an-unescaped-pipe-inside-a-code-span-and-split-into-extra-cells.md`          | `69ce1f8` | yes    |

Format: the tracker's own (Markdown, header table, `Status | open`), not the `.org` shape of the agent-harbor guide. The statuses `provisional`/`confirmed` of `Provisional-Issue-Lifecycle.md` were not used: every finding is measured by a program, so `open`.

## Re-run and verification

- Re-ran all six reproducing commands from `milestones/2026-11-25-Spec-Review-Campaign.data/` (the report's commands only work with that as cwd and `--master master-table-v2.json`). Counts: IR-11 10, IR-12 12, IR-13 21, IR-14 2, IR-15 37 lines (35 `does not directly follow` + the 2 `not closed` that I left out, as the report says), IR-16 4. All equal the report.
- The `commit` pinned for reprobuild is `fc789981f2` = **`origin/dev` tip today** (2026-11-22). `origin/agents` is at `d48c3e6` (2026-11-26) and I re-verified there as well. reprobuild-pm: pinned `c40c09c3b9`, re-verified at `13725dd` (`latest` when I cloned).
- Hand checks (beyond the tool): IR-11 all 10 files + the heading + slug derivation (slug derived by GitHub's documented rule, not rendered online); IR-12 every link target against `git ls-tree -r` on both branches; IR-13 line text of 4 links + target lists of all 11 files on both branches + current location of each of the 12 targets in `reprobuild-pm`; IR-14 both lines and both deleting commits (`e7a4a029`, `9ec527e1`, via `git log --all --diff-filter=D` in the old full checkout); IR-15 whole-file scan at tip (same 13/21/1 lines) and context of 3; IR-16 all 4 rows.

## Dropped or narrowed findings

- **IR-12: 8 of 12 findings fixed on `origin/agents`**, all in `docs/agents/Replaces/How-Repro-Replaces-Direnv.md` (that file was rewritten on `agents`, no unresolved link left; same file on `dev` still has the 8). They are not filed as findings; the record states 4 links at `agents` and mentions the 8 as fixed-awaiting-promotion. The title says "Four".
- IR-11, IR-13, IR-14, IR-16: all findings hold at tip. IR-15: all 35 hold.
- Nothing else dropped. The two `org-drawer: not closed` findings are the existing record's (left out per the report).

## Duplicates found (searched: open `issues/` listing by title and by grep for file/target names; `git log -S` in the old full checkout over `issues/`, which stops at `c40c09c3`; a `--deepen=80` of the fresh clone for the 10 later commits; I did not read the pm clone's history beyond that)

- No existing record covers IR-11, IR-14, IR-16, or the broken-link aspect of IR-12/13.
- Related, not duplicate, and cross-referenced from my records:
  - `2026-11-17-public-reprobuild-source-cites-private-pm-issues-specs-and-milestones.md` (open; decision "lint first, then sweep gradually"; counts 879 lines naming `reprobuild-specs` in `reprobuild`): IR-12/IR-13 are the Markdown-link subset. I filed separately and did **not** edit that file, because the defect differs (links that do not resolve even for an insider; Markdown documents, not code comments) and its fix path (a re-point vs the owner decision) is not the same. Judgment call; the manager may prefer an addendum there instead.
  - `2026-10-22-public-examples-cite-a-private-specs-repo-under-a-dead-name.md`: same class, `reprobuild-examples`.
  - `2026-10-16-unterminated-and-orphan-property-drawer-markers-in-six-plans.md`: drawer defects of a different shape. IR-15 filed as ONE separate LOW record, not an addendum (reason in the record).
  - `2026-10-07-reprobuild-pm-lint-gate-has-never-passed-ci-...`: referenced from IR-14 as to why `lint-links` may not have caught the dead links.

## Questions I could not settle

1. Public fix for IR-12/IR-13: rewrite-not-link (policy §5.2) versus re-pointing at `reprobuild-pm/...` depends on the open owner decision in the 2026-11-17 record (option 1, a carve-out, is undecided). The records say so and do not choose.
2. IR-15: is indenting `**` sub-milestones deliberate? No convention found in `documentation-conventions.md`; which in-repo checkers read these plans not checked. Record stays `open` / low.
3. Whether `just lint-links` and `markdownlint` (MD056) already flag IR-14 and IR-16: `lychee` and `markdownlint-cli2` are not installed here; not run.

## Things I noticed beyond the records

- IR-15's neighbours outside the campaign's clusters: a repo-wide scan of `milestones/*.org` at `13725dd` finds a `:PROPERTIES:` after a blank line in `CodeTracer-Test-Runner-And-Reprobuild-Suite-Modernization` (7), `ReproOS-Attestation-Execution` (2), `RunQuota-Observation-Store` (2) and one wrapped heading in `RunQuota-Observation-Store` (line `swap lands.`). Mentioned in the record, not counted, not filed separately.
- The campaign checker lints only 74 clusters; the same defect classes probably exist elsewhere in the same repositories.

## Cleanup

The fresh clones under `scratchpad/filing2/` were removed after the push was confirmed (`git ls-remote` equals the local HEAD, `69ce1f8f`). Nothing was written in the campaign worktree except this file and the friction file.
