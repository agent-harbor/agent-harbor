<!-- cspell:disable -->

# Friction notes, batch r2bah-b1 (agent-harbor)

## 2026-11-29 The provisional bound is already exceeded before the batch files anything

- Where: task brief, Stage C bound ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: agent-harbor `issues/` at `942d34ae9` already holds 11 records with `:status: provisional` (earlier batches of this campaign and others). Read literally, no finding of this batch may be filed provisional at all; every passing finding goes to `ledger-waiting.json`. Neither the brief nor the guide says whether a finding that Stage D can settle by a comparison over documents may be filed (it would leave provisional within minutes, or be filed `open` directly as "measured").
- Expected: the bound states what it counts (all provisional records in the tracker, or this campaign's), and whether a finding confirmed by a document comparison before filing is filed `open` without consuming a place.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: I counted the bound as reached, filed nothing provisional, and filed `open` only what a comparison over documents demonstrated before filing (Provisional-Issues.md: "An issue that was measured rather than read was never provisional").

## 2026-11-29 Archive search stalls in a blob:none clone

- Where: brief Stage A ("Clone with FULL history, for example `git clone --filter=blob:none`"); guides/Recording-Issues.md § "Searching the archive".
- What happened: `git log -i -S<term> -- issues/` in the blob:none clone lazily fetched one blob per round trip and made no visible progress for minutes (moved to background by the anti-halt wrapper). Prefetching the missing blobs under `issues/` in one fetch (`git rev-list --objects --missing=print origin/agents -- issues/ | grep '^?' | cut -c2- | xargs git fetch origin`, 902 objects) made each pickaxe take 0.5 s.
- Expected: the guide that recommends a partial clone says to prefetch the `issues/` blobs before the pickaxe.
- Category: guide-gap
- Project-agnostic? yes
- Follow-up: add the prefetch line to Recording-Issues.md § "Searching the archive".

## 2026-11-29 Two file_first findings have an empty `docs` list

- Where: candidates.json, file_first items 1 (fault-injection, CRITICAL) and 9 (credential-switching strict fallback, HIGH).
- What happened: `docs` is `[]`; the documents are named only inside the `Location` field, by file name without directory (`Fault-Injection-and-Credential-Switching.md`, `Credential-Switching.md`). Item 8's `title` is a fragment of its heading ("Task-Orchestration-SDK.md`—`appendMilestoneEntry`...").
- Expected: the extractor fills `docs` with repository paths for every finding.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: resolved by hand to `specs/3rd-Party-Agents/...`.

## 2026-11-29 The installed `ah lint` rejects `:status: provisional`

- Where: `ah lint` 0.6.17-dev (channel release, `~/.nix-profile/bin/ah`); guides/Issue-Files.md § "The `:status:` vocabulary" and Recording-Issues.md list `provisional`.
- What happened: `ah lint issues/2026-11-28-a-webhook-secret-...org` (an existing provisional record) prints `Invalid :status: 'provisional'; the closed vocabulary is filed, open, in_progress`. Every provisional record in agent-harbor fails the brief's required `ah lint` step with the installed binary.
- Expected: the released linter accepts the vocabulary the guides prescribe, or the brief names the `ah` build to lint with.
- Category: tool-defect
- Project-agnostic? yes
- Follow-up: none of this batch's records is provisional, so all three linted clean; the error on the existing record predates my dated addition.

## 2026-11-29 A fresh clone cannot pass the pre-push gate without an unnamed sibling checkout

- Where: brief Stage C ("`repro check` as the pre-push gate"); agent-harbor AGENTS.md § "A new clone or sibling workspace".
- What happened: the first `git push` was refused by `repro check` because `../reprobuild-llm-agent-packages` was missing (and because uncommitted edits made the tree dirty). AGENTS.md documents the sibling, but the brief and the filing guides do not; I cloned it (`--filter=blob:none`) beside the clone, and the second push passed (`repro check: OK`).
- Expected: the brief's preflight lists the sibling checkouts the landing gate needs, and says to push with a clean tree (commit the spec edits before the first push of the records, or push from a clean worktree).
- Category: prompt-gap
- Project-agnostic? no
- Follow-up: add to the campaign brief's Stage A for agent-harbor.

## 2026-11-29 What a spec fix's gap record is when nothing implements the specified method

- Where: brief Stage E ("Every spec commit must therefore name its gap record").
- What happened: F4's fix corrected the AMPA credential-release rule, but no host implements `credential/fetch_install` at all. Evidence that "the code already matches" does not quite fit (there is no code), and an issue saying "not implemented" would restate the whole unbuilt protocol binding. I closed the record as fixed and gave the empty grep as the gap evidence.
- Expected: the brief says which of the three gap-record forms applies when the specified surface has no implementation at all.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: manager to confirm the choice.
