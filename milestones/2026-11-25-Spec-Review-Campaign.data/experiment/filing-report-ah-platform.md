<!-- cspell:disable -->

# Filing report: IR-01, IR-02 (agent-harbor) and IR-08, IR-09, IR-10 (platform)

Filed 2026-11-26 from fresh shallow clones (deleted after the push). All five records are `open` (measured). Each finding was re-run through `tools/spec_lint.py` (the five commands of the report reproduced exactly the listed findings: 12, 3, 1, 12, 5) and re-verified at the current tip of `agents`.

| IR    | Tracker      | File                                                                                                                                   | Commit                                      | Pushed |
| ----- | ------------ | -------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------- | ------ |
| IR-01 | agent-harbor | `issues/2026-11-26-twelve-spec-links-into-credentials-management-and-the-editor-prds-use-heading-anchors-github-does-not-generate.org` | `13df7848` (on `agents`, base `b181cd3352`) | yes    |
| IR-02 | agent-harbor | `issues/2026-11-26-three-relative-links-in-agent-harbor-specs-point-at-files-that-do-not-exist-at-the-stated-path.org`                 | `13df7848` (same commit)                    | yes    |
| IR-08 | platform     | `issues/2026-11-26-a-partner-program-handoff-link-uses-the-anchor-f4-detail-spec-which-no-heading-of-the-todo-file-produces.md`        | `899c8e7` (on `agents`, base `703a472`)     | yes    |
| IR-09 | platform     | `issues/2026-11-26-twelve-relative-links-in-platform-specs-point-at-files-that-exist-only-in-agent-harbor-or-nowhere.md`               | `899c8e7`                                   | yes    |
| IR-10 | platform     | `issues/2026-11-26-five-links-in-platform-specs-point-at-agent-harbor-specs-public-files-that-moved-to-milestones.md`                  | `899c8e7`                                   | yes    |

`ah lint` (0.6.17-dev) passed on both agent-harbor records. Pushes were plain fast-forwards; no hook existed in either clone; nothing was bypassed. Both pushes needed one attempt.

## Findings dropped

None. All 33 findings (12+3+1+12+5) still hold at the tip. Differences found by the tip re-check:

- Line numbers moved for most agent-harbor findings (the files grew: for example `Session-Lifecycle.md` 173/174 became 230/231, `task.md` 787/788 became 805/806) and for the two `Third-Party-Web-Integration.md` links (2425/3537 became 2666/3939). The records give the tip lines and say the snapshot lines were different. Platform findings in IR-08 and IR-09 had the same lines at tip and snapshot.
- IR-01 as proposed was mixed. Six of the 12 anchors are a real text mismatch (3 `#authoritative-requirements` targets, 2 editor PRD anchors; the heading carries `(RAR-AREQ1..RAR-AREQ8)` or `[status:implemented]`). The other six differ only by the trailing decorative `✓` of the heading (GitHub slug ends in `-`), and the repository itself has other links that include the trailing hyphen. The record says so and carries `:severity:` low for those six, medium for the rest.

## Hand checks (3 or more per record, at the pinned commit with `git show <commit>:<path>`)

- IR-01: `Credentials-Management.md` headings at `d99fdcbdc6` (lines 4834, 5144, 4861, 1133, 1444 matched the claimed texts); `Vim-` and `Emacs-Extension-PRD.md` heading `## External-Editor Task Prompt Mode [status:implemented]`; the twelve link lines at tip with `grep -rn`. No explicit `<a id>` for the four anchors.
- IR-02: `git show d99fdcbdc6:specs/Long-Horizon-Task-Execution.md` line 1562, `Workspace-Templates.md` lines 111 and 113; `git ls-tree` shows only `specs/ACP.extensions.md`; `git log --all` over the two `Architecture.md` paths prints nothing, so they never existed.
- IR-08: `git show f505866c80:` link line 35 and the `### F4 ...` heading at line 1383.
- IR-09: lines 13-15 of `Platform-Commercial.md`, line 6 of `Website-IA.md`; `git ls-tree` at `f505866c80` lists no `WebUI-PRD.md`, `Executor-Enrollment.md`, `Design-System/` or `specs/Public/`.
- IR-10: the `Third-Party-Web-Integration.md` lines 2425/3537 and the `Platform-Analytics.milestones.org` line 14 at `f505866c80`; the three targets under `milestones/` at `d99fdcbdc6`; the renames (`401c94800c`, R098/R088/R095).

## Duplicates

None. Searched `grep -il` over `issues/` at the tip of each clone and `git log origin/agents -i -S` over `issues/` in the full-history local clones (live and deleted). Related, not duplicate, existing records, named in the new ones: agent-harbor `2026-10-14-spec-link-check-recurses-through-the-public-symlink.org`; platform `2026-11-26-eight-of-the-twelve-repomix-pattern-lists-...md` (same 2026-09-19 move `401c94800c`, different defect).

## Other observations for the manager

- Within IR-09's source files, links of the form `../../specs/Executor-Enrollment.md` resolve; the twelve findings are the ones written without the prefix or at the wrong depth. The record says so, so the fix is not "everything".
- The checker (`tools/spec_lint.py`) is on the campaign branch, not on `agents`. The records cite it as a command that runs there, and add a by-hand check that runs from a plain clone.
- Local `origin/agents` refs used for the deleted-issue search were at agent-harbor `1f6ce30800` and platform `ff3ae0f`, behind the tips (`b181cd3352`, `703a472`); the live-file search ran on the tips. A record deleted in the gap would not be found (risk judged very small, stated in the records).
- Disk was 99% full (15 GB free); a shallow clone of agent-harbor is 524 MB. Both clones are deleted.
