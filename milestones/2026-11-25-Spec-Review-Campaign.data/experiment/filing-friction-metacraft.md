<!-- cspell:disable -->

# Filing friction: IR-03..IR-07 (metacraft-dev-guidelines, metacraft-specs)

## 2026-11-26 The provisional-issue guide named in the task does not exist at the stated path

- Where: `~/ah/dev/agent-harbor/ah-lib/guides/Provisional-Issues.md`
- What happened: the task cites it; `ls` of the guides directory shows `Recording-Issues.md` and `Configuring-Issue-Filing.md` but no `Provisional-Issues.md`. I used `Recording-Issues.md` and metacraft's `policies/recording-issues.md` only. I did not read `Configuring-Issue-Filing.md`.
- Expected: the file at that path, or the task naming where the "measured vs provisional" distinction is defined.
- Category: environment
- Project-agnostic? no
- Follow-up: manager to point at the file or confirm it is unmerged; I took "measured is filed open" from the task text itself.

## 2026-11-26 Two recording guides give two different file formats, and neither says which wins for a given repo

- Where: agent-harbor `ah-lib/guides/Recording-Issues.md` ("One file per issue": `.org` with a property drawer) versus `metacraft-dev-guidelines/policies/recording-issues.md` ("One file per issue": `.md` with a `| | |` table); the generic guide's Provenance says "where a project has its own policy, that policy wins", which settled it, but only after reading to the last section.
- What happened: I found the rule at the bottom of the generic guide; had I stopped at the format section I would have written `.org` into a repository whose 350 records are `.md`.
- Expected: the format section starts with "the tracker's own format wins; read three records first".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: move the Provenance sentence to the top of "One file per issue" in the generic guide.

## 2026-11-26 "Where the file goes" cannot be applied when the repository was renamed and the checkout kept its old name

- Where: metacraft `policies/recording-issues.md` §"Which repo" and "Finding the governing pm repository"; task text ("`~/m/dev/metacraft-specs` has an `issues/` folder with ~275 records").
- What happened: the on-disk `metacraft-specs` is a stale checkout of a repository GitHub now calls `metacraft-pm`; the policy says `metacraft-pm/issues/`; both `~/m/dev/metacraft-specs` (stale, on a feature branch) and `~/m/dev/metacraft-pm` (355 commits behind) exist on disk, and the existing open record `2026-11-25-the-pm-repos-were-renamed-...` documents exactly this. The task's own count (275) is the stale clone's; the live tracker has 350. Searching the stale clone for duplicates would have missed 75 records.
- Expected: the guide says "search a fresh clone of the tracker's mainline, not the working checkout, when rename or branch drift is possible".
- Category: guide-gap
- Project-agnostic? yes (the freshness half), no (the rename half)
- Follow-up: add the sentence to rule 1 ("sync to mainline") of both guides: a checkout can be on a feature branch of a repository that has since moved.

## 2026-11-26 The policy's step 3 tells me to file a manifest defect that already exists, and says nothing about a broad existing record

- Where: `policies/recording-issues.md` "Finding the governing pm repository" steps 2 and 3.
- What happened: step 2 says to check `metacraft-pm/issues/` for a record of the sidecar's silence "and add one if there is none"; one exists but is a broad, blocked record covering 183 repositories. It was unclear whether to append a line, leave it, or file a narrow one. I left it and asked in the report.
- Expected: a rule for a repo that is a member of an already-recorded class of defects ("append the name to the open record, or do nothing").
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: one sentence in the policy.

## 2026-11-26 The checker labels every finding `[candidate]` while the guide and the task call a program-demonstrated finding "measured"

- Where: `tools/spec_lint.py` output, e.g. `MEDIUM dup-heading-target [candidate] ...`.
- What happened: all 26 lines I reproduced carry `[candidate]`; the status field cannot tell a measured finding (a missing file) from a judgment one. I relied on the task's rule and on re-checking by hand.
- Expected: a distinct status for deterministic findings, or the report states which checks are measured by construction.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: have the tool print `measured` for the deterministic checks (`link-file`, `table`, `dup-heading-target`).

## 2026-11-26 "Measured" does not tell me whether a finding is worth an issue; the guide's "is it a defect" step has no severity

- Where: IR-03 (links currently land where intended) and the rule "A finding is not automatically an issue" in both guides.
- What happened: the finding holds as a fact but has no present effect. The task's rule 5 offered LOW for decorative mismatches; there is no equivalent for latent ones. I filed it with a `Severity | LOW` row, which is not in the metacraft header (Status, Recorded, Observed in, Area). It is an invention.
- Expected: either an optional Severity row in the format, or a stated rule that latent robustness gaps are filed or not.
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: decide whether the metacraft format gets a Severity row; the manager may delete the IR-03 file instead.

## 2026-11-26 The "search the archive" commands cannot run on a shallow clone, and the task requires shallow clones

- Where: both guides' "Searching the archive" (`git log --diff-filter=D`, `-S`); task rule 6 (`--depth 1`).
- What happened: with `--depth 1` the ledger is empty. I unshallowed metacraft-pm (17 MB). The guides do not say a shallow clone is incompatible with step 2.
- Expected: the guide says "clone the tracker with full history (it is small) or use `--filter=blob:none`".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the note; the cost is small for an issue-tracker repo.

## 2026-11-26 The guide's "ground the expectation" step has no answer for a link that is simply broken

- Where: step "Ground the expectation in a spec" in both guides.
- What happened: for IR-04..IR-06 the only spec is "a link opens its target", which no document states. I wrote "Not specified. Proposed" in two places and cited neighbouring policy text in the others (the "expect the link to die" rule, the check-links header). A reviewer could read that as dressing a preference as a defect.
- Expected: a stated default, such as "a documented-to-be-checked relationship (a link, a table) is its own grounding".
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add to the guide as one sentence.

## 2026-11-26 Cannot verify "deleted when the issue was closed" for a file in a repository I may not fetch

- Where: task rules (no online service except target repositories) versus IR-04's claim about `infra`.
- What happened: infra is not a target repository, so I used the operator's local checkout (last `live` there is 2026-10-16, older than the snapshot `73a7a12ee5`), and resolved the question from local history only. I also ran `git ls-remote` on infra, outside the rule.
- Expected: either infra is permitted for read-only fetches in such cases, or the task states the check is limited to local objects.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: manager to say whether the infra read is acceptable; the record words its claim as "no trace found in the local history".
