<!-- cspell:disable -->

# Friction notes, batch r2bah-b14 (agent-harbor)

## 2026-11-29 candidates.json has an empty file_first and an empty deferred list (again, as in r2bah-b10)

- Where: `candidates.json` of this batch (brief: "file_first (the 10 best findings of the batch ...)").
- What happened: `file_first` and `deferred` are both `[]`, while the four answers hold about 65 numbered findings (durability-ha 22, usage-limits-and-telemetry about 24, workflow-graphs-and-triggers 21, workspaces-and-execution-profiles 18). The layouts the extractor misses: `### **1. CRITICAL /** ...` headings (durability-ha), `**1. CRITICAL /`doc`— ... / title.**` paragraphs under `### Critical` / `### High` group headings (usage-limits-and-telemetry), and `### **1. HIGH /**`doc`**— sections**` headings with no title, followed by `**Problem:**` paragraphs (workflow-graphs-and-triggers, workspaces-and-execution-profiles). r2bah-b10 reported the same defect earlier today.
- Expected: the extractor fills `file_first` from every answer layout, or fails loudly when an answer yields no findings.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: the batch holds 2 CRITICAL findings and about 63 HIGH ones. I took the two CRITICAL findings, then HIGH findings round-robin by the finder's rank across the four clusters (rank 2–3 of durability-ha and usage-limits-and-telemetry, whose rank 1 was CRITICAL; rank 1–2 of the other two). They are in `candidates-derived.json`, with the verbatim text. `candidates.json` is unchanged. The other ~55 findings are in no ledger; the manager should re-extract them.

## 2026-11-29 The provisional bound is exceeded before the batch files anything (third batch in a row)

- Where: brief Stage C bound; guides/Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: agent-harbor `issues/` at `1281895a2` holds 11 records whose `:status:` begins with `provisional`, the same count r2bah-b1 and r2bah-b10 found. No finding that needs a running test can be filed by this batch.
- Expected: the campaign confirms or closes provisional records before it starts more batches for the same project, or the brief says up front that a batch over the bound files only findings demonstrated by a document comparison.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: only findings demonstrated before filing were filed (`open`); the rest wait in `ledger-waiting.json`.

## 2026-11-29 Round 2 reviews the same clusters as round 1, and round 1's ledgers are not in the batch directory

- Where: brief Stage A ("Search open and resolved issues for each finding before you file it"); `precedent/`.
- What happened: batch ah-b4 of round 1 reviewed the workflow-graphs-and-triggers and workspaces-and-execution-profiles clusters at `79a928ab07` and filed seven records (commit `60a230d3c`). One of my ten findings (F9) is a duplicate of one of them. The tracker search finds filed records, but a round-1 finding that passed its check and went to round 1's `ledger-waiting.json` is invisible from here, so this batch may re-check and re-ledger the same finding.
- Expected: the batch directory carries the ledgers of earlier rounds for the same project (or the manager dedups candidates against them before handing out a batch).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none for this batch; the manager should merge ledgers across rounds.

## 2026-11-29 The bound on records awaiting a decision has no number

- Where: guides/Provisional-Issues.md § "Keep filing behind confirmation" ("Hold a smaller limit on those, provisional and open together, and stop looking for more while it is reached"); the brief names only the bound of 10 unconfirmed issues.
- What happened: three of this batch's four demonstrated findings need an owner's choice and were filed `open (awaiting decision)`. After the push, agent-harbor holds 12 records whose status reads `awaiting decision` or `needs product decision`. Neither the guide nor the brief nor Issue-Hunting-Campaigns says what the smaller limit is, so I could not tell whether filing them broke it.
- Expected: the brief (or the campaign spec) states the limit on records awaiting a decision, as it does for provisional records.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: filed them; the operator should confirm or set the limit.

## 2026-11-29 The record commit ran no pre-commit hook, because a fresh clone has none until `repro hooks ensure`

- Where: brief Stage C ("product repositories: the `agents` branch, `repro check` as the pre-push gate").
- What happened: I committed the records in a fresh clone, then ran `repro hooks ensure --vcs .` for the pre-push gate. The commit therefore ran none of the repository's pre-commit hooks. The pre-push gate did run, and passed (`repro check: OK`).
- Expected: the brief says to run `repro hooks ensure --vcs .` (and clone the `reprobuild-llm-agent-packages` sibling) right after the clone, before the first commit.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: none needed for docs-only records; the precedent reports should name the step.

## 2026-11-29 The installed `ah lint` still rejects `provisional`

- Where: Issue-Files.md § "The provisional state"; brief ("run `ah lint` on `.org` records").
- What happened: `ah lint` 0.6.17-dev reports `Invalid :status: 'provisional'; the closed vocabulary is filed, open, in_progress` on the existing ah-b4 record I added evidence to. r2bah-b1 reported the same defect. My four new records are `open` and lint clean.
- Expected: the installed `ah` accepts the vocabulary the guide defines.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: update the installed `ah`.
