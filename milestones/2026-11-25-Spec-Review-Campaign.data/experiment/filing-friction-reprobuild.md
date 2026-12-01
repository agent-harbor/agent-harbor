<!-- cspell:disable -->

## 2026-11-26 The issue-recording guides disagree on the file format and the status vocabulary

- Where: `agent-harbor/ah-lib/guides/Recording-Issues.md` and `Provisional-Issues.md` (org file, `:status:` drawer, `open`/`filed`/`in_progress`/`provisional`) versus `reprobuild-pm/Provisional-Issue-Lifecycle.md` and `metacraft-dev-guidelines/policies/recording-issues.md` (Markdown header table, `open`/`in-progress`, `provisional`/`confirmed`).
- What happened: the task named both families. The tracker that owns the software uses the second; the first would have produced `.org` files that `reprobuild-pm/issues/` has never held. I followed the tracker's own format and wrote `open` for measured findings.
- Expected: one sentence in the project-agnostic guide saying "where the tracker has its own shape, use it" (the provisional guide has the heading "Trackers and filing guides with their own shape", but the Recording-Issues guide does not point at it).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the pointer in `Recording-Issues.md` § "Where the file goes".

## 2026-11-26 The shallow-clone instruction defeats the archive search the guides require

- Where: the task's "fresh SHALLOW clones" versus `Recording-Issues.md` § "Before filing" step 2 and `Provisional-Issues.md` § "Before a review starts" ("in a shallow clone that search comes back empty and looks clean").
- What happened: a depth-1 clone has no history, so `git log -S` and `--diff-filter=D` over `issues/` return nothing. I searched the old-name full checkout (read-only, stops at `c40c09c3`) and `git fetch --deepen=80` in the clone for the newer commits. The deleted-issue commits for IR-14 were only findable that way.
- Expected: the prompt or the guide gives a cheap way to get the archive without a full clone (a partial clone `--filter=blob:none` plus the pickaxe).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: say in the guide that a treeless/partial clone keeps the archive search and costs little disk.

## 2026-11-26 Which tracker owns a public repository's issues is private, and the prompt assumed otherwise

- Where: the task's CRITICAL PUBLICATION RULE ("a record in a PUBLIC tracker must ... not name private paths") versus `reprobuild-pm/AGENTS.md`, `recording-issues.md` "Which repo".
- What happened: the tracker for the public `reprobuild` is the private `reprobuild-pm`, so the records can and must name the private targets. I kept to the sanitized style only where it cost nothing and said so. No guide states "a public repo's issues live in its private pm repo, so the sanitization rule does not apply to them".
- Expected: the publication policy or the recording policy says where the boundary actually bites (a record placed in a public `issues/` directory, or a public commit message), so a filer does not weaken a private record.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: one sentence in `recording-issues.md` "Which repo".

## 2026-11-26 Renamed repositories leave a stale, differently named checkout that the checker reads

- Where: `~/m/dev/reprobuild-specs` (old name) versus `repos/reprobuild-pm.toml` `previously`; the checker's `--repo ~/m/dev/reprobuild-specs`; the campaign report calls the tracker "the repository now named reprobuild-pm".
- What happened: nothing at `~/m/dev/reprobuild-pm`; the repository exists only under the retired name locally, and its `origin/latest` lags the real `latest` by about ten commits. The report's "File in: reprobuild-pm/issues/" has to be translated to a clone URL by the filer.
- Expected: the report says the clone URL; the workspace has the renamed checkout.
- Category: environment
- Project-agnostic? no
- Follow-up: `repro sync` should have moved the checkout (`previously` is declared); not investigated.

## 2026-11-26 No rule for a finding already fixed on the agent branch but not yet on the mainline

- Where: `recording-issues.md` step 2 ("sync the repo the defect is in to the branch agents land on") and the task's "re-verify against the CURRENT tip of each target branch".
- What happened: IR-12's 8 Direnv-doc findings are fixed on `reprobuild` `agents` and still present on `dev`. The pinned commit equals `dev`. Dropping them is what the guide implies; keeping them would file a defect that is already fixed. I dropped them from the record's scope and mentioned them as "fixed, awaiting promotion".
- Expected: a sentence in the guide that says what to do when two target branches disagree.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-26 The reproducing commands in the report cannot be pasted

- Where: `spec-lint-report-v2.md`, "Reproduce:" lines.
- What happened: they begin `python3 -I tools/spec_lint.py ...` and `--master master-table-v2.json`, which only work with `milestones/2026-11-25-Spec-Review-Campaign.data/` as cwd; the task text says "in the worktree above", which is the worktree root. My first run failed with `FileNotFoundError` after I guessed an `experiment/inputs/` path. They also name checkouts under `~/m/dev` and `--repo` tilde paths with no note that the tool reads commits, not the checkout's state.
- Expected: the report states the cwd once.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: add "run from `<data dir>`" to the report header.

## 2026-11-26 Deduplication against a broader open record has no rule: addendum or separate record

- Where: `Recording-Issues.md` step 2 ("add to an existing record rather than opening a rival") and the manager's rule 3.
- What happened: IR-12/13 are the Markdown-link subset of an open record on public-to-private citations; IR-15 is a neighbour of an open drawer record. Neither is the same defect, but each is closely related. I filed separately and cross-referenced, giving my reason in the record. The guide does not say when a subset or neighbour is a rival.
- Expected: a test such as "same fix, same measurement: addendum; different measurement or different fix: separate, cross-referenced".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-26 The tracker's template has no severity or kind row for an `open` record

- Where: `recording-issues.md` "One file per issue" (four rows) and `Provisional-Issue-Lifecycle.md` §3 (Kind and Severity only for provisional).
- What happened: the manager asked for IR-15 as LOW. I added a `Severity` row and a `Found by` row, as other issues in the folder add `Found by`. Nothing says extra rows are allowed on a measured record (the ah guide says the drawer is extensible; the pm policy is silent).
- Expected: say that extra rows are permitted after the four.
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: none.
