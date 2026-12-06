<!-- cspell:disable -->

# Friction notes: mc-b1 (metacraft-specs)

## 2026-11-28 Three file_first findings arrived with empty fields

- Where: `candidates.json`, `file_first[6]`, `[8]`, `[9]` (bod-core-design, bod-privacy-reliability-integration, bod-schema).
- What happened: `fields` is `{}` for these three; only `heading` and `title` survive. The answers use `**Problem.**` / `**Scenario.**` / `**Fix.**` bold run-in labels, which the extractor apparently did not parse (the other clusters use `Problem:` lines).
- Expected: the same Problem/Trigger/Fix fields for every finding, so a checker can be given "only the finding's text" without the filer opening the answers.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: I copied the single finding block (Problem, Scenario, Fix) for each of the three from `answers/<cluster>.md` and gave checkers that block only, without the rest of the answer. Fix the extractor to accept `**Label.**` run-ins.

## 2026-11-28 The "metacraft-specs" project is the renamed metacraft-pm, and its record format is not Issue-Files

- Where: task statement step C ("in its record format (`Issue-Files.md`; run `ah lint` on `.org` records)"), `guides/Provisional-Issues.md` § "Trackers and filing guides with their own shape".
- What happened: every document in the batch lives in `metacraft-labs/metacraft-pm` (private; `metacraft-specs` redirects to it, `~/m/dev/metacraft-specs` no longer exists). Its `issues/` records are Markdown with a `| | |` header table (Status, Recorded, Observed in, Area, Kind, Severity, Source) and `## Observed / Expected / Evidence / Related / Confirmation / Decision needed` sections, as the precedent report found. Four existing records already use `provisional` / `provisional (awaiting decision)` in that table. No `.org` record, so `ah lint` has nothing to lint.
- Expected: the task text could say "the tracker's own shape wins" up front instead of naming Issue-Files.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: followed the tracker's own Markdown shape (guide rule: the project's own filing guide wins).

## 2026-11-28 Pickaxe search of resolved issues is very slow in a blob-less clone

- Where: Recording-Issues "Searching the archive"; task step A ("clone with FULL history, for example `git clone --filter=blob:none`").
- What happened: `git log -S<term> -- issues/` in a `--filter=blob:none` clone fetches every historical blob lazily, one round-trip at a time; the first term did not finish in 120 s.
- Expected: either a full clone (no filter) for the archive search, or a hint to prefetch the blobs under `issues/` once (e.g. `git rev-list --objects --all -- issues/ | git cat-file --batch-check` triggers one fetch per blob as well; a non-filtered clone is the practical answer).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: see the report for how the archive search was finally done.
  Done as a bare full clone (`git clone --bare`, no filter) in `work/archive.git`; every pickaxe term then returned in well under a second.

## 2026-11-28 Step D says "move the record to open", the guide says file a measured finding open

- Where: task step D vs `guides/Provisional-Issues.md` § "Check it before you file it", step 1 ("A finding you measured ... is filed `open`").
- What happened: four findings (F0, F3, F5, F9) were measured (a comparison over the documents, and a PostgreSQL probe) before any record existed, because the measurement was cheap and also shaped the record. The guide then files them `open` directly; the task's order (file provisional in C, confirm and move in D) would have meant a provisional commit immediately followed by an open commit with no information between them.
- Expected: one sentence saying a finding confirmed before filing is filed `open`, and still counts as "moved to open" in the report.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: filed the four as `open`, and the report counts them as "moved to open (measured before filing)".

## 2026-11-28 "Run it, when cheap" was cheap because the repository pins a PostgreSQL

- Where: `guides/check.md` step 3; task step D ("A finding that needs running software is left provisional").
- What happened: three "spec-only" findings were about SQL printed in a specification. `nix build .#back-office-postgres` (cached) gave the pinned PostgreSQL 18.3, the spec's own SQL blocks loaded in about a second, and a 40-line probe demonstrated F3 and F5 on both the spec's DDL and the implementation. That moved two CRITICAL findings from "inferred" to "measured" for about five minutes of work.
- Expected: the guide could say that SQL, schemas and config printed in a spec are "software" a probe can run, and that a repository's pinned toolchain is the first place to look.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none needed; noted for the guide's authors.

## 2026-11-28 Postgres socket path exceeds 107 bytes under the session scratchpad

- Where: running a throwaway PostgreSQL with `-k <scratchpad>/sock`.
- What happened: the scratchpad path (`/tmp/claude-1013/-home-...-mc-b1/<uuid>/scratchpad/...`) makes the Unix socket path longer than the 107-byte limit; `pg_ctl` fails with "Unix-domain socket path ... is too long".
- Expected: nothing in the guides; worth a line in any harness doc that suggests the scratchpad for test servers.
- Category: environment
- Project-agnostic? yes
- Follow-up: used `mktemp -d /tmp/pgs-XXXX` for the socket only.

## 2026-11-28 An agent's spec edit inside a document whose header says "Approved"

- Where: task step E ("if the text carries a status, it says Proposed, never Approved"); `infrastructure/shared-database-and-schema-evolution.md` line 3, "**Status:** Approved Architecture".
- What happened: the document-level status claims approval and names no approver. My change added a section to it. Relabelling the whole document Proposed would assert something about text I did not write; leaving it would let "Approved" cover my text.
- Expected: a rule for a section added to an approved document.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: the new §7.4 carries its own "> **Status:** Proposed, awaiting the owner's review." line; the document header is unchanged. The unnamed-approver header itself is the class `issues/2026-11-15-thirteen-specifications-claim-an-approval-that-names-no-human-approver.md` records for `spec/`; this document is outside that record's scope (not filed, mentioned in the report).

## 2026-11-28 One checker miscount propagated into a filed record

- Where: my F0 record, first version (`847ca95`).
- What happened: I wrote "twenty" tables from a quick reading of the comparison output; the output itself lists twenty-one (ci.traces included). Caught while preparing the spec change, corrected in `ff46120` (title, slug, two inbound links).
- Expected: count from the command (`| wc -l`), never by eye, before a number goes into a title.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: corrected; noted so the next filer counts with a command.
