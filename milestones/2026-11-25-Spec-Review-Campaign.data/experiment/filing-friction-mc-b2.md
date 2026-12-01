<!-- cspell:disable -->

# Friction notes, batch mc-b2 (metacraft-specs)

## 2026-11-28 The candidate extractor dropped the Problem paragraph of the api-spikes findings

- Where: `candidates.json`, cluster `metacraft-api-spikes` (all five `file_first` entries).
- What happened: The partner-program findings carry a `Problem` field. The api-spikes ones carry only `Scenario` and `Specific fix`. In `answers/metacraft-api-spikes.md` the problem statement is an unlabelled paragraph between the heading and `**Scenario:**`, and the extractor skipped it. A checker given only `fields` would have checked a scenario and a fix with no claim. I copied that paragraph (and nothing else of the answer) into each checker prompt as `Problem:`.
- Expected: The extractor keeps the unlabelled first paragraph as `Problem`, or the campaign says how a session fills the gap without handing the checker the answer file.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: Fix the parser for unlabelled problem paragraphs. Check the earlier batches for the same loss.

## 2026-11-28 "No more than 10 unconfirmed issues" was already exceeded before this batch started

- Where: Task bound (stage C), `campaign.md` §1 step 7, `Provisional-Issues.md` § "Keep filing behind confirmation".
- What happened: At `6108989` metacraft-pm already holds 7 `provisional` records and 6 `provisional (awaiting decision)` records, 13 in all. Most were filed today by the earlier batches of this campaign. The task bounds "unconfirmed issues for this project in total". The guide bounds provisional issues waiting for a test (10) and sets a separate, tighter bound for awaiting-decision ones, but the task gives no value for that. Under either reading only 3 or 0 provisional places are free.
- Expected: The manager's brief gives the count it expects the session to find, and says whether awaiting-decision records count against the same 10.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I counted both kinds, so 13 of 10 and no free place. A finding I could demonstrate by a search over the documents (stage D) was filed `open`, which never counts as unconfirmed (campaign.md §3.2.2 and §3.2.5). Every other upheld finding went to `ledger-waiting.json`.

## 2026-11-28 A blob-less clone makes the history search impractically slow

- Where: Task stage A ("Clone with FULL history, for example `git clone --filter=blob:none`"); `Recording-Issues.md` search of resolved issues.
- What happened: `git log -S<term> -- issues/` in a `--filter=blob:none` clone fetches each historical blob lazily over the network. Twenty terms had not finished after more than two minutes. A plain full clone of metacraft-pm is 14 MB and took 4 s, and the same search then finished in seconds.
- Expected: For small repositories the guide recommends a plain full clone for the search, keeping blob-less clones for large repositories with a note that `-S` searches will fetch on demand.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: Reword the clone advice in the task template and in Recording-Issues.md.

## 2026-11-28 "At most two sub-agents" and "each checker sees only one finding" pull against each other

- Where: Task stage B.
- What happened: There are ten findings and at most two checkers, and a checker may not be given other findings. I ran two long-lived checkers, one per cluster, and sent the claims one per message, each told to treat it independently. Each checker therefore had seen earlier claims of its own cluster when it checked the later ones.
- Expected: The brief says whether "two sub-agents" means two at a time (so a fresh checker per claim) or two in all (so sequential claims per checker are accepted).
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: Clarify in the campaign brief.

## 2026-11-28 The repository's spec-writing guide named by the task does not exist

- Where: Task stage E ("the repository's `specs/Spec-Writing.md`").
- What happened: metacraft-pm has no `specs/` folder and no Spec-Writing.md. Its `AGENTS.md` says "Keep the main body of each document describing the _current_ state" and "Put planned changes in separate, clearly marked sections". That conflicts with stage E's "describes the ideal design only", and with Spec-Driven-Development.md rule 2 ("current/intended contract"). The only `Spec-Writing.md` on this host is agent-harbor's, which specifies the `ah spec` command and is not a writing guide.
- Expected: The brief names the guide each project actually has, and says which rule governs when the repository's AGENTS.md asks for current-state text.
- Category: guide-gap
- Project-agnostic? no
- Follow-up: Decide whether metacraft-pm's AGENTS.md should adopt the target-state rule.

## 2026-11-28 Filed open directly instead of filing provisional and then moving to open

- Where: Task stages C and D; campaign.md §3.2.2 and §3.2.5.
- What happened: Every upheld finding could be demonstrated by a search over the documents before filing, and the bound of 10 unconfirmed records was already exceeded. Following stages C then D literally would have pushed seven `provisional` records over the bound, only to move each to `open` in the next commit. I filed each record `open`, with the command and its output in `## Evidence`, in one commit, as campaign.md §3.2.5 allows for a measured finding.
- Expected: The brief says that a finding demonstrated before filing goes straight to `open`, and that stage D applies to records filed provisional.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: Reword stages C and D.

## 2026-11-28 A checker that is "in proportion" missed the defeater that settled a finding

- Where: check.md, "Keep the check in proportion" and step 2 ("Look for what defeats the claim").
- What happened: For pp1 (attribution precedence) the checker read the partner-program documents and answered UPHELD. While running the stage D search I found that `back-office/schema.md` § Attribution, "Conflict resolution" and "Owner decisions ..." (owner, 2026-09-28), already specifies the precedence (last touch, locked at the first paid invoice), the scope, the treatment of existing customers and correction by reversal. The checker had listed the ledger documents under `not_examined`, but not the back-office schema, which is where the business rules are carried out. I overrode the verdict and recorded both verdicts in checks.json.
- Expected: check.md asks the checker to look where a business document's rules are carried out (schema or implementation specs) before declaring a gap, or the dispatching session names those documents in `{{REPOSITORIES}}`.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: Add to check.md step 2: "for a gap in a business or product document, search the documents that implement it (schema, data model, integration specs) for the missing rule."

## 2026-11-28 The specs carry review history inline, which "ideal design only" edits can only partly honour

- Where: Task stage E; Spec-Driven-Development.md rule 2.
- What happened: `metacraft-api-gateway.md` and `partner-program-resellers.md` are full of "☑ Conflict resolved by API-M6 (raised by API-M4)", "_Review: ..._", "An earlier text of this query ...", "☐ ... for the record" blocks. My edits removed only the one block that my change made stale (§5.4's "☐ The ruling is accepted ..."). Rewriting the rest would be a separate, large consolidation and is not mine to do under one finding.
- Expected: The campaign either schedules a consolidation pass per document or accepts finding-scoped edits in documents that are not yet history-free.
- Category: spec-gap
- Project-agnostic? no
- Follow-up: The owner decides whether to run a consolidation of the metacraft-api-gateway and partner-program documents.
