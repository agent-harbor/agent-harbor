<!-- cspell:disable -->

# Filing friction: agent-harbor and platform issue records

## 2026-11-26 The guide forbids relying on a shallow clone's archive, the task requires shallow clones

- Where: `ah-lib/guides/Recording-Issues.md` §"Searching the archive" ("A shallow clone has no archive") against the task's rule of shallow clones for disk reasons.
- What happened: `git log -S` and `--diff-filter=D` over `issues/` return nothing in a depth-1 clone. I ran the archive search in the operator's full-history local clones instead (read-only), whose `origin/agents` was a few commits behind the tip, so a record deleted in the gap would be missed.
- Expected: a documented cheap way to search deleted issues without a full clone (a partial clone `--filter=blob:none` with `--no-checkout` of `issues/` history, or a ledger file listing deleted issues).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add to the guide the partial-clone recipe (`git clone --filter=blob:none --no-checkout`, then the same `git log` commands) as the shallow-clone alternative.

## 2026-11-26 Measured link findings have no place for a checker that is not on the mainline

- Where: `Recording-Issues.md` ("Evidence: the command or file that produced the observation, so someone else can reproduce it") and `Provisional-Issues.md`.
- What happened: the reproducing command is `tools/spec_lint.py`, which lives on a campaign branch and not on `agents`. A reader of the mainline cannot run it. I quoted the command and its exact output, added the pinned snapshot commit, and added a by-hand check (grep, `test -e`, slug rule) that runs from a plain clone.
- Expected: the guide says what to do when the measuring tool is not on the branch that carries the record (quote the output, name the branch/commit of the tool, add a tool-free check).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: one sentence in the Evidence rule of the guide.

## 2026-11-26 A measurement at a snapshot is not the tip; the guide's order of steps does not say which wins

- Where: `Recording-Issues.md` §"Before filing" step 1 (sync) versus the findings' `commit` pin.
- What happened: the snapshot was `dev` at 2026-10-14/27; the target branch is `agents` hours old. Line numbers differed for most agent-harbor findings and the headings had changed (for example `[status:proposed]` became `[status:approved]`). I re-verified every finding at the tip and filed the tip lines, citing the snapshot as the first measurement. The guide only says "sync", not "re-run the measurement at the synced tip and record both commits".
- Expected: a rule that `observed_in` names the commit at which the evidence was last reproduced, and that an older measurement is cited as such.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the rule to §"One file per issue" (`:observed_in:`).

## 2026-11-26 The severity of a finding has no defined vocabulary; mixed records have no shape

- Where: `Issue-Files.md` (the `:severity:` property is used in 34 records but is not specified; the guide's four properties do not include it).
- What happened: IR-01 mixes 6 real anchor mismatches with 6 that differ only by a decorative character, and the task says to rate the latter LOW. I put a free-text `:severity:` line that states both ratings. A tool reading `:severity:` as one value would choke on it; `ah lint` accepted it.
- Expected: a closed vocabulary for `:severity:` or advice to split a mixed record into two.
- Category: spec-gap
- Project-agnostic? yes
- Follow-up: either define `:severity:` (low|medium|high) and say a record has one value, or say split mixed findings. I did not split because the task fixed one record per IR item.

## 2026-11-26 Platform has no format specification for issues beyond example files

- Where: platform `AGENTS.md` (no issue-recording section); `issues/*.md`.
- What happened: the format was inferred from three existing records (title, a two-column table with Status/Recorded/Observed in/Area, sections Observed/Expected/Evidence/Suggested direction/Related). There is no linter. The agent-harbor four-property drawer and `open`/`provisional` vocabulary map onto the table rows by convention only. I added a `Severity` row.
- Expected: platform's `AGENTS.md` points at the shared guide and says the Markdown record mirrors it.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: add a pointer in platform `AGENTS.md`.

## 2026-11-26 The same defect class needs a different "where does it belong" answer for a submodule's links

- Where: `Recording-Issues.md` §"Where the file goes".
- What happened: IR-09 and IR-10 are links in platform specs whose targets live in the parent agent-harbor tree. The guide says to file where the software with the defect lives; the broken text is in platform, the moved targets were moved by an agent-harbor commit. Filed in platform (the file that holds the wrong text), cross-referenced to the move commit. No rule says what to do when a submodule's content depends on the parent's layout.
- Expected: a sentence on dependencies that cross a submodule boundary.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the sentence; consider a `:upstream:`-style property for the cause repo.

## 2026-11-26 `ah lint` checks structure only, not the grounding the guide asks for

- Where: `ah lint` 0.6.17-dev against `Recording-Issues.md` step 4.
- What happened: the linter passed my records on structure. It cannot tell whether `Expected` cites a document or whether `Evidence` has a command with its exact output. I did those by reading the guide.
- Expected: not necessarily a tool change; noted so the manager knows the lint pass is not a quality check.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: none required; optional warning for an `open` record whose `* Evidence` has no `#+begin_example` block.

## 2026-11-26 Environment: disk nearly full made a 524 MB clone a real cost

- Where: task rule 7.
- What happened: `df` showed 15 GB free. A depth-1 clone of agent-harbor is 524 MB (18,794 files), needed only to look at the parent tree for the platform findings. I used it, then deleted it.
- Expected: for a check that only needs a few files from the parent, a sparse checkout (`--filter=blob:none --sparse`) would have cost a few MB.
- Category: environment
- Project-agnostic? yes
- Follow-up: say in the task template that a sparse clone is acceptable.
