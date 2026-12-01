<!-- cspell:disable -->

# Friction notes: batch x2bah6

## 2026-11-29 The unconfirmed bound was already full before the batch started

- Where: task brief Stage C ("no more than 10 unconfirmed issues for this project in total"); guides/Provisional-Issues.md § "Keep filing behind confirmation".
- What happened: agent-harbor `issues/` held 11 `provisional` records at `0949f7841e` (10 waiting for a test, 1 `awaiting decision`), and platform `issues/` held 10. No finding of this batch could be filed `provisional`. Only findings that a document comparison demonstrates could be filed, straight to `open`. F09 (needs a run) and the platform code half of F01 wait in `ledger-waiting.json`.
- Expected: the manager to know before dispatching a batch that its trackers are at the bound, or a confirmation pass to run first.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: run `confirmation-pass.md` over agent-harbor's and platform's provisional records before the next agent-harbor batch.

## 2026-11-29 Two findings of the batch were already filed by sibling batches the same day

- Where: guides/campaign.md (dispatch); candidates.json `file_first` F07 (session-events schema) and F10 (organizational escrow).
- What happened: F07 was filed by batch r2bah-b10 and fixed in the spec (`23d47e35ec`) hours before this batch ran. F10 was filed by r2bap-b5 (`2b294bcae4`) from a different cluster. Both took a full archive search to find. The manager's dedup of candidates across batches does not see records that sibling batches filed earlier.
- Expected: candidates are deduplicated against the live tracker (or the other batches' `checks.json`) before they are handed out.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none here. The F10 record gained a dated second-sighting entry.

## 2026-11-29 Two findings in one batch are one defect

- Where: candidates.json F06 (sensitive-data-protection) and F08 (session-import-search-archive).
- What happened: both describe the session `/events`, `/conversation`, `/recording` routes that keep the tenant-zero path. Each was checked independently (both held in part) and they were filed as one record.
- Expected: cross-cluster near-duplicates flagged in `candidates.json`.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: counted as one duplicate in the report.

## 2026-11-29 zsh expands `$VAR:c` in `git show $C:crates/...`

- Where: shell commands of the form `git show $COMMIT:path` in the Bash tool (zsh).
- What happened: `git show $C:crates/ah-rest-server/src/server.rs` failed with "ambiguous argument '0949f7841erates/…'". zsh read `:c` as a history modifier. Records use literal commits, so nothing published is affected.
- Expected: guides that show `git show <sha>:<path>` with a variable say to use `${C}:path`.
- Category: environment
- Project-agnostic? yes
- Follow-up: use `${VAR}:` in any template command.

## 2026-11-29 `repro check` is still a no-op in a campaign clone

- Where: task brief Stage C ("`repro check` as the pre-push gate").
- What happened: `repro check --mode pre-push --workspace-root . --current-repo .` printed "not a workspace; nothing to enforce … pre-push gate is a no-op". No hook was installed in the clone. Nothing was bypassed, and nothing beyond `ah lint` checked the two docs-only pushes. This is the same as batch ah-b4's note.
- Expected: a docs gate that runs in a plain clone.
- Category: environment
- Project-agnostic? no
- Follow-up: none beyond ah-b4's.

## 2026-11-29 The brief's verdict set has no slot for "a recorded decision accepts it"

- Where: task brief Stage B verdicts; Stage E `already specified: reviewer miss`.
- What happened: F02, F03 and F05 restate risks the specs record as accepted operator decisions or non-goals (Vault-Account-Registry Q75/OQ4, Database-Promotion-Gates open question 3, Remote-LLM-Proxy Non-goals). I recorded F02 (the risk is stated in the cited section) as `already specified: reviewer miss`, and F03 and F05 (out of scope by decision or non-goal) as `does not hold`. The line between the two is a judgment call.
- Expected: a verdict such as `does not hold: recorded decision`, so the campaign can count reviewer disagreements with decisions separately.
- Category: prompt-gap
- Project-agnostic? yes
- Follow-up: none.
