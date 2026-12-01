<!-- cspell:disable -->

## 2026-11-29 The bound of ten unconfirmed issues is already exceeded by the tracker before the batch starts

- Where: operator brief step C ("no more than 10 unconfirmed issues for this project in total"); guides/campaign.md §1 step 7 ("They count against your bounds"); guides/Provisional-Issues.md "Bound the backlog".
- What happened: `reprobuild-pm/issues/` at `de30b2f1` holds 190 records whose Status row begins `provisional`. Counted literally, the bound is reached before the first finding, so no finding of this batch can be filed `provisional`; every upheld finding that a document comparison cannot demonstrate goes to `ledger-waiting.json`. The `file_first` list has exactly ten entries, which suggests the manager may have meant "ten from this batch".
- Expected: the brief or the campaign guide says whether the bound counts the tracker's pre-existing provisional records (campaign.md says yes) and what a session does when the backlog is already far over it (confirm old records first? file nothing?).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager to state the counting rule per project; for reprobuild a triage of the 190 existing provisional records would be needed before any reading-only finding can be filed.

## 2026-11-29 "Move the record to open" presumes a provisional record first

- Where: brief step D ("move the record to `open`"); guides/Provisional-Issues.md lifecycle table; `reprobuild-pm/Provisional-Issue-Lifecycle.md` §2.
- What happened: reprobuild-pm's own lifecycle uses `provisional` → `confirmed` → `in-progress`, Markdown header tables and a `## Confirmation` section, and reserves `confirmed` for a record whose adversarial test has failed. A record demonstrated by a comparison over the documents was never provisional: Recording-Issues/Provisional-Issues ("An issue that was measured ... file it `open`") and the precedent IR-11..16 filing both use `Status | open`. The two records of this batch are filed `open`; neither is `confirmed`, because no test exists.
- Expected: the brief says "file a measured finding `open` in the tracker's spelling" instead of "move the record to `open`", which presumes it was filed provisional first.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 Candidates carry no verbatim quotes

- Where: candidates.json `file_first[].fields` (Problem/Trigger/Fix only); guides/check.md "Find every quote".
- What happened: check.md asks the checker to verify each quote word for word, but the candidates give only paraphrase and a section locator in `heading`. The checker prompt had to tell the checker to find the passages the claim describes and quote them itself.
- Expected: the candidate extractor copies the finder's quoted passages into `fields` (they are in answers/<cluster>.md, which checkers may not see), or check.md says what to do when a claim has no quotes.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: extend the candidate extractor to carry quotes.

## 2026-11-29 "At most two sub-agents" versus "never other findings"

- Where: brief step B.
- What happened: with ten findings, two checkers that see only one finding each cannot cover the batch unless "two" means "two at a time". Read it that way: a fresh checker per finding, at most two running, each reusing one of two read-only working copies.
- Expected: the brief says "two concurrently".
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.

## 2026-11-29 Pickaxe search of the archive is very slow in a blob:none clone

- Where: brief step A ("clone with FULL history, for example `git clone --filter=blob:none`"); Recording-Issues "Searching the archive" (`git log -S`).
- What happened: in a `--filter=blob:none` clone of reprobuild-pm (1085 open issues, 1843 resolved), `git log --diff-filter=D --name-only -- issues/` took about 6 minutes, and `git log -i -G<regex> -- issues/` had to fetch every historical blob lazily and ran past 15 minutes. File-name searches over the deletion ledger and greps of the open records were done instead, plus `git show <sha>^:<path>` for the candidates found.
- Expected: the guide notes that a pickaxe needs blobs, and suggests `git clone` without a blob filter (or `git fetch --refetch`) for the tracker, which is small compared to product repositories.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: say in Recording-Issues which clone shape the archive search needs.

## 2026-11-29 Stale user documentation in a public product repository has no "edit the spec" path in step E

- Where: brief step E; Provisional-Issues "Stale text that needs no decision ... is corrected directly".
- What happened: both findings that ended `open` are about public user docs in `reprobuild` (`docs/user-manual.md`, `docs/user-guide/workspace-locking.md`), not about a specification in reprobuild-pm. Correcting them means a commit on the public `agents` branch behind `repro check`. For each, the ideal design is also undecided: the manual may be retired (proposed restructure, not approved), and the restore may be fixed by a doc step or by a route `url` that lets sync clone the backend. So no doc was edited, and the amendments are proposed in the report.
- Expected: step E says whether "the owning specification" includes public user documentation, and what to do when the stale side is a page a proposed plan would delete.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager decision.
