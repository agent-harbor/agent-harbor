<!-- cspell:disable -->

# Friction notes, batch ah-b2

## 2026-11-29 Three file_first findings have an empty `fields` object

- Where: `candidates.json`, `file_first` entries n=1, 2, 3 of cluster `sensitive-data-protection`.
- What happened: `fields` is `{}` for these three; the Problem/Scenario/Fix text exists only in `answers/sensitive-data-protection.md` as one paragraph per finding (no bold field labels, so the extractor found none). The brief forbids handing the answers to checkers.
- Expected: every `file_first` entry carries its own problem/trigger/fix text.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: I copied only that finding's own paragraph (regex on its numbered item) into the checker's claim, nothing else from the answer. The candidate extractor should fall back to the whole paragraph when no labelled fields are found.

## 2026-11-29 The bound on unconfirmed issues was already reached when the batch started

- Where: brief § C ("no more than 10 unconfirmed issues for this project in total"); `agent-harbor/issues/` at `agents` 0204ff72a.
- What happened: the tracker already held 10 `provisional` records (9 waiting for a test, 1 `provisional (awaiting decision)`), 6 of them filed by the sibling batch ah-b1 on 2026-11-28. So the batch had no place for a new provisional record before it started. The guide (`Provisional-Issues.md` § "Keep filing behind confirmation", `campaign.md` parameters) has two bounds (waiting for a test; awaiting a decision), the brief has one; neither says whether sibling batches share it.
- Expected: the brief states the bound per kind and how many places are free when the batch is dispatched.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: I counted all 10 as unconfirmed (the brief's wording), so a held finding is filed only if stage D demonstrates it in the same push (record lands `open`, never adding a provisional); the others go to `ledger-waiting.json`.

## 2026-11-29 Two sub-agents for ten claims conflicts with "a check is of one claim"

- Where: brief § B (at most two sub-agents) vs `check.md` (one claim per checker, fresh context).
- What happened: with ten claims and a cap of two checkers, each checker had to take 4 to 6 claims in one context, so its later answers can be anchored on its earlier ones.
- Expected: either the cap counts concurrent checkers (sequential fresh ones allowed), or the guide accepts batched checks and says how to keep them independent.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: grouped claims by cluster (checker A: the four remote-llm-proxy claims; checker B: three session-core and three sensitive-data claims) and told each checker to judge every claim on its own merits.

## 2026-11-29 Stage C files `provisional`, stage D moves to `open`, but the guides file a measured finding `open` directly

- Where: brief §§ C and D; `Provisional-Issues.md` § "Check it before you file it" step 1 and 5; `campaign.md` step 4.5.
- What happened: a finding settled by a comparison over the documents is measured, and the guides say it "was never provisional" and is filed `open`. The brief asks for provisional first, then open.
- Expected: one rule.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: where a comparison settled a finding, I ran it before pushing and landed the record `open` (with the command and output), the provisional state existing only in a local commit if at all.

## 2026-11-29 A spec fix that leaves the code wrong: "continues as provisional" vs "no transition back to provisional"

- Where: `Provisional-Issues.md` § "Findings with no behaviour behind them" ("Where the decision makes the code wrong, the record continues as an ordinary provisional issue with a test to write"); `Issue-Files.md` § Transitions ("There is no transition back to `filed` or to `provisional`").
- What happened: the Google-login record was filed `open` on a document comparison. Fixing the spec in stage E left the code implementing the old rule. One guide says the record goes on as provisional, the other forbids moving an `open` record back, and the brief's bound left no room for a new provisional record.
- Expected: one rule for a record whose spec half is fixed and whose code half remains.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: kept the record `open` with the qualifier "spec revised 00dd98f8e; the code still passes the 401 on", rewritten as a `divergence` with the test change that demonstrates it.

## 2026-11-29 Pickaxe over issues/ in a blob-less clone fetches one blob at a time

- Where: `Recording-Issues.md` § "Searching the archive"; brief § A ("Clone with FULL history, for example `git clone --filter=blob:none`").
- What happened: `git log -i -S<term> -- issues/` in a `--filter=blob:none` clone fetched each missing blob lazily; after several minutes it was still on the second of 18 terms.
- Expected: the guide names the prefetch.
- Category: environment
- Project-agnostic? yes
- Follow-up: `git rev-list --objects --missing=print origin/agents -- issues/ | sed -n 's/^?//p' | xargs -n 500 git fetch -q --no-tags --no-write-fetch-head origin` fetched all 911 missing blobs in one pass; after that each pickaxe took seconds.

## 2026-11-29 `git commit --only -- <path>` does not commit a deletion while the file is still on disk

- Where: brief § Rules ("Path-limited commits (`git commit --only -- <paths>`)").
- What happened: `git rm --cached <record>` and then `git commit --only -- <spec> <record>` committed only the spec: `--only` takes the paths from the working tree, where the record still existed. I fixed it with a separate `git rm <record>` and an amend of the unpushed commit.
- Expected: the rule says how to delete a file path-limited (`git rm <path>` first, in its own call, then `--only`).
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: none needed beyond the note.

## 2026-11-29 The product pre-push gate needs a sibling checkout a fresh clone lacks

- Where: brief § C (land through `repro check`); agent-harbor `AGENTS.md` § "Landing on `agents`".
- What happened: the first push was refused by `repro check`: the tree was dirty (my uncommitted spec edits, my error) and `repro.nim` could not be read without `../reprobuild-llm-agent-packages`. `AGENTS.md` documents both (`repro hooks ensure --vcs .`, the sibling). After cloning the sibling the gate printed `repro check: OK` and the push went through; nothing was bypassed.
- Expected: the brief's preflight lists the sibling checkout and `repro hooks ensure` for product repositories.
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: none.

## 2026-11-29 A checker omitted a requested field in some answers

- Where: checker B's output (`campaign_verdict` missing on at least one of the six objects; my parser failed on it).
- What happened: the template's own `verdict` was present everywhere, so I mapped UPHELD to holds, CORRECTED to holds in part and NOT_UPHELD to does not hold, which matches the entries that did carry the field.
- Expected: the campaign reads only fields the template defines, or asks for one verdict vocabulary.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: use `check.md`'s `verdict` as the only verdict and map it in the campaign.
