<!-- cspell:disable -->

# Filing report: IR-03..IR-07 (metacraft-dev-guidelines, metacraft-specs)

Date: 2026-11-26. All five records are pushed to `metacraft-labs/metacraft-pm`, branch `latest`, by fast-forward (no merge needed; tip was `dcaef79` before and after my five commits). Nothing was committed in the campaign worktree.

## Which tracker owns each repository (evidence)

- `metacraft-specs` was renamed `metacraft-pm`. `git ls-remote` of both URLs returns the same HEAD `dcaef79c`. The operator's `~/m/dev/metacraft-specs` is a stale checkout (branch `research/cloud-credits`, 275 issue files, last commit 2026-11-17) and `~/m/dev/metacraft-pm` is 355 commits behind; the fresh clone of `latest` has 350 files in `issues/`. I filed in the fresh `metacraft-pm` clone, not the stale one. `~/m/dev/repos/metacraft-pm.toml` declares `previously = [{ name = "metacraft-specs" ... }]`.
- `metacraft-dev-guidelines` has no `issues/` folder (local checkout and fresh clone), its `AGENTS.md` and `README.md` name no tracker, and its fragment `repos/metacraft-dev-guidelines.md` is one line ("Metacraft Labs development policies and guidelines.") and names no governor. Policy "Finding the governing pm repository" step 3 therefore applies, whose outcome is `metacraft-pm/issues/`. Supporting precedent in `metacraft-pm/issues/`: `2026-09-24-ci-runner-mode-policy-conflicts-with-hosted-runner-ban.md` has `Observed in = metacraft-dev-guidelines@94481d88...` and area `policies/ci-workflow-standards.md`. Also `2026-10-07-manifest-sidecars-name-no-governing-pm-repository.md` lists `metacraft-dev-guidelines` among the 183 sidecars that name no governor.
- Step 3 also says to record the sidecar defect in `metacraft-pm/issues/`. I did not, because that record already exists (the 2026-10-07 file above, status blocked) and lists this repository: "add to the existing record rather than open a rival". I did not edit it either; that is a question for the manager (see Questions).
- Format read before writing: three records (`2026-09-24-ci-runner-mode-policy-...`, `2026-11-25-the-pm-repos-were-renamed-...`, `2026-11-26-the-reprobuild-ci-lane-fails-...`). They are `issues/YYYY-MM-DD-slug.md`, an H1 statement of the defect, a `| | |` header table (Status, Recorded, Observed in, Area, optionally Found by), then Observed / Expected / Suggested direction / Related. Note this is the Markdown format of metacraft's policy, not the org format of the agent-harbor guide; I followed the tracker's own, per rule 4.

## Records

| Record | Tracker      | File (under `issues/` in metacraft-pm)                                                               | Commit  | Pushed |
| ------ | ------------ | ---------------------------------------------------------------------------------------------------- | ------- | ------ |
| IR-03  | metacraft-pm | `2026-11-26-ci-workflow-standards-has-two-forbidden-patterns-headings-so-its-anchor-is-ambiguous.md` | f3deef6 | yes    |
| IR-04  | metacraft-pm | `2026-11-26-how-to-promote-agents-to-dev-links-an-infra-issue-file-that-is-not-in-infra.md`          | 20f70f5 | yes    |
| IR-05  | metacraft-pm | `2026-11-26-policies-link-reprobuild-specs-files-by-their-pre-restructure-paths.md`                  | 3695fe9 | yes    |
| IR-06  | metacraft-pm | `2026-11-26-two-links-in-metacraft-pm-specs-point-at-the-policies-by-the-wrong-path.md`              | 890415f | yes    |
| IR-07  | metacraft-pm | `2026-11-26-twelve-table-rows-in-two-specs-have-fewer-or-more-cells-than-their-header.md`            | 4495780 | yes    |

All filed `open`. There is no managed hook in the plain clone; no `--no-verify`; no trailer in any message; docs-only Conventional Commits with a body.

## Re-runs and hand checks

All five reproducing commands were re-run in the campaign worktree and produced the same lines as the report (IR-03 2 lines, IR-04 1, IR-05 9, IR-06 2, IR-07 12). The tool labels every one `[candidate]`, not "measured" (see friction).

- Tip check (rule 2): `metacraft-dev-guidelines` `latest` is `0709926`, identical to the pinned `070992675f`, so nothing was fixed in between. `metacraft-pm` tip `dcaef79` is one commit after the pin `49cf262`; `git diff --stat 49cf262 dcaef79` over the four files of IR-06/07 is empty.
- IR-03 by hand: `grep -n '^### Forbidden patterns'` gives lines 1856 and 1985; `grep -n '(#forbidden-patterns)'` gives 1618 and 1656.
- IR-04 by hand: `git ls-tree --name-only 73a7a12ee5 -- issues/` in the infra checkout is empty; searched the infra checkout (all 646 branches) and metacraft-pm history for the slug: no trace.
- IR-05 by hand: `git ls-tree -r` of `reprobuild-specs` at `c40c09c3b9` lists all six distinct targets only under `spec/` and `milestones/`, none at the root.
- IR-06 by hand: both lines read with `sed -n`; `policies/` does not exist in metacraft-pm; `documentation-conventions.md` and `continuous-benchmarking.md` exist in dev-guidelines `latest`; of 29 `(../../metacraft-dev-guidelines` links only the one in `reliability.md` sits below `infrastructure/`'s top level.
- IR-07 by hand: an independent Python cell counter (split on unescaped `|`) gave exactly rows 5381..5390 (3 cells) in the register and rows 244 (3) and 245 (5) in the portal; no `|` inside a code span in those rows.

## Findings that did not hold or were weakened

None dropped. Two were narrowed, and the records say so:

- IR-03 holds as a fact (two same-text headings, one slug) but both links currently land on the section their author meant; the defect is latent. Filed LOW with that said in the title block. A decorative-versus-real call is the manager's: if "links work" means it is not an issue, delete `f3deef6`'s file.
- IR-04: the report said the file "was deleted when the issue was closed". I found no evidence it ever existed (no commit in the infra history of this checkout or in metacraft-pm adds or mentions the slug). The record states the link is dead and that the deletion story is not supported.

## Duplicates and overlaps found

- IR-05 overlaps in part with `2026-11-25-the-pm-repos-were-renamed-to-pm-on-github-while-every-checkout-manifest-and-policy-path-still-says-specs.md` (the directory-name half). The sub-path half (`spec/`, `milestones/`) is not in it, so IR-05 was filed and cross-referenced.
- No existing record for any of the other four: searched open files (grep) and `git log -i -S` over `issues/` with 1853 commits of full history, for the terms: forbidden patterns, reprobuild-specs, broken link, dead link, does not exist, table row, cells, documentation-conventions, continuous-benchmarking, link-file, Reseller-Program, partner-program-portal, invariant register, Status column. Hits were unrelated (they mention the files but not these defects); I read the ones for reprobuild-specs and invariant register.
- Not planned elsewhere: no milestone in metacraft-pm or metacraft-dev-guidelines matches (grep of `milestones/`).

## Extra observations written into the records

- `metacraft-dev-guidelines/tools/check-links.sh` states out-of-repo links are "NOT CHECKED" by design, and `metacraft-pm/lychee.toml` excludes `file://.*/metacraft-dev-guidelines/.*`, plus `check-links` globs only `*.md` (IR-06 link 1 is `.org`). These explain why IR-04/05/06 survived green gates. Attributed rather than treated as defects.
- `check-invariant-register.py` exits 0 over the ten Status-less rows.
- Same class, not in the linter output and checked only against `c40c09c3b9` (not live): `project-management-repositories.md` lines 481, 665 and 668 (GitHub URLs with `CLI/workspace.md`, `Workspace-Manifests.md`). Mentioned inside the IR-05 record, not filed separately.

## Questions I could not settle

1. Should the sidecar-silence defect for `metacraft-dev-guidelines` get a line added to `2026-10-07-manifest-sidecars-name-no-governing-pm-repository.md`? The policy's step 2 says "add one if there is none"; one exists (blocked), covers 183 repos, and I left it untouched.
2. IR-06/IR-07 name `metacraft-specs` in the campaign report; I read that as "the repo now named metacraft-pm" (the report itself says so) and used the new name in the records, with the old name in `Observed in` for the pinned commit.

## Deviations from the instructions (disclosure)

- I ran `git ls-remote` (read-only) on `metacraft-specs`, `metacraft-pm` and `infra` to establish the rename and infra's tip; `infra` is not a target repository. No other network use. I attempted `git -C ~/m/dev/reprobuild-pm fetch`, which failed because the directory does not exist; nothing was fetched into any operator checkout.
- I unshallowed my `metacraft-pm` clone (1853 commits, 17 MB) because the archive search needs history; the instruction asked for shallow clones. The `metacraft-dev-guidelines` clone stayed shallow; I used the operator's full local history of it read-only for `git log -S`.
- I did not run `lychee` or `markdownlint-cli2` (not installed); the records say so wherever it matters.
