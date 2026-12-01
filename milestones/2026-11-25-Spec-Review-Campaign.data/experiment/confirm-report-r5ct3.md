<!-- cspell:disable -->

# Report: batch r5ct3, codetracer-specs (cluster cov-codetracer-specs-spec-planned-features-s2)

Date 2026-11-29. Manager-only: names a private repository.

## Where records belong (Stage A)

- `codetracer-specs` was renamed `metacraft-labs/codetracer-pm` on 2026-10-02 (`~/m/repos/codetracer-pm.toml`, `previously = codetracer-specs`). It is **private**, its mainline is `latest`, and the viewer permission is ADMIN, so a push is possible. It keeps its own `issues/`, one Markdown record per defect, in the shape of the 2026-11-29 campaign records already there.
- Both cited documents (`spec/Planned-Features/Noir-Studio.md`, `spec/Planned-Features/Verification-Payload-Contract-v1.md`) are unchanged between the reviewed commit `c6a1135ee5` and the head `265e35ae6e` (`git diff --stat` empty).
- Fresh clone with full history (`--filter=blob:none`, 12,989 commits). The duplicate search covered the open records (grep of 23 terms over the 1,401 live files) and the resolved ones: 1,447 deleted file names, plus `git log -G'inviteToken|current\.json|started_at_unix_ms|solver-oracle|Web Locks|navigator\.locks|verno-report' -- issues` over `origin/latest` in the operator's full local checkout, read-only. The blob-less clone was too slow for this search (friction note). **No duplicates.** The only hit, `2026-11-01-desktop-verification-pane-has-no-host-that-runs-verno.md` (closed), is unrelated.
- **Provisional bound: already full.** At `265e35ae` there are exactly 10 records with Status `provisional` or `provisional (awaiting decision)`, all filed by earlier campaign sessions today. I rechecked after fetching, before writing this report: still 10.

## Checks (Stage B)

Two independent checkers, each in its own clone (`work/checker1`, `work/checker2`), were given only the finding texts. Every verdict is in `checks.json`.

| #   | Finding (reviewer: HIGH)                                                          | Verdict       | Clears bar | Kind / severity after check | Outcome                                                                                                                                                                                           |
| --- | --------------------------------------------------------------------------------- | ------------- | ---------- | --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | Writer lock not atomic (§4.3)                                                     | holds in part | yes        | gap / medium                | ledger-waiting                                                                                                                                                                                    |
| 2   | Invite token in URL path (§1b.0/§1b.2; owner Collaborative-ViewModel-Sessions.md) | holds in part | yes        | gap / medium                | ledger-waiting                                                                                                                                                                                    |
| 3   | No multi-file consistency contract (§4.4)                                         | holds in part | no         | gap / low                   | rejected: below the bar (the trigger is the post-launch checkout)                                                                                                                                 |
| 4   | Project actions vs the web execution model (§3.1/§7.1/§9.3)                       | holds         | yes        | gap / medium                | ledger-waiting                                                                                                                                                                                    |
| 5   | Cross-device `current.json` overwrite (§1b.1/§1b.4)                               | holds         | yes        | gap / medium                | ledger-waiting                                                                                                                                                                                    |
| 6   | Execution isolation and resource budgets                                          | holds in part | no         | gap / low                   | rejected: misreads §3.1 as a security claim; already planned (NS2a, NS0, NS9)                                                                                                                     |
| 7   | Write-surface authz and validation                                                | holds in part | no         | gap / low                   | rejected: authz, size and rate limits planned (NS8a FLOW-1/2/4); the residual bundle-format validation is below the bar                                                                           |
| 8   | Report staleness by timestamp (Verification contract §7)                          | holds in part | no         | design / low                | rejected: needs a re-run within 2 s whose producer writes nothing, on one host; §8 keeps the verdict                                                                                              |
| 9   | Trust classes self-asserted (§4/§8)                                               | does not hold | no         | —                           | rejected: the label is the producer's by design; §8 already treats the payload as untrusted ("An attached payload never changes the run's outcome.")                                              |
| 10  | Shared origin vs untrusted project code (§1a.5)                                   | holds in part | yes        | gap / low                   | not filed: NS2a lists this work ("One boundary section per crossing: the browser origin and its bundle, … the identity token"), so per Provisional-Issues.md step 3 its evidence goes to the plan |

I re-read the decisive quotes at `265e35ae` myself (§4.3 lines 1060-1080, §1b.1 line 434, §1b.4 line 647, §1a.5 line 231, contract §7 line 173, NS2a line 933, NS8a line 1978, collab spec lines 580-644). One addition to claim 1, which the checker did not cite: §4.3 says "There is no merge and no last-writer-wins.", and a racing acquire of the lock record is exactly last-writer-wins.

## Counts

- Checked: 10. Holds: 2 (4, 5). Holds in part: 7 (1, 2, 3, 6, 7, 8, 10). Does not hold: 1 (9). Already specified: 0. Duplicates: 0.
- Clears the bar: 5 (1, 2, 4, 5, 10), of which 1 is already planned (10).
- **Precision**: held, in full or in part, / checked = 9/10. Strict (held in full) = 2/10. Findings worth an issue (clear the bar and not planned) = 4/10.
- Severity: the reviewer marked all ten HIGH. After the check none is high (4 medium, the rest low): every finding concerns unlaunched features with nothing public in use.
- Filed as provisional: **0** (bound reached). Moved to open: **0**. Specs changed: **0**. Plans filed: **0**. Waiting in the ledger: **4** (1, 2, 4, 5), in `ledger-waiting.json` with corrected text, kind, severity and a confirmation plan each.
- No commit was made and nothing was pushed. There are no records or spec changes to give commits for, and so no `pending push to agents` list. (The task's HOLD concerns agent-harbor and platform, which this batch does not touch.)

## Stage D and E

No finding was filed, so none could move to `open`, and Stage E edits only `open` findings. None of the four is settled by a comparison over the documents: each is a gap, which the tracker's precedent records (for example `2026-11-29-ct-mcr-ingest-…`) keep `provisional`. Finding 1 is the only one that can be demonstrated today, because the code exists (codetracer `dev` `src/frontend/viewmodel/platform/project_store.nim`): two `StoreSession`s interleaving `readLock` and `claim` should both come out as owner. I did not run it: the finding is not filed, and Stage D leaves software findings provisional.

## Proposed amendments (not made; for the document owner)

- **Verification-Payload-Contract-v1.md §7**: "a small tolerance" has its value only in the code (codetracer `verification_payload.nim:117`, `StalePayloadToleranceMs = 2_000`). A second consumer has no number to match. Proposed: state the tolerance in §7.
- **Noir-Studio.md §1b.0 / §1b.2** restate the invite-URL form owned by Collaborative-ViewModel-Sessions.md "Invite URL and Join Flow" (a DRY point for finding 2). Proposed, if finding 2 is confirmed: state the token's handling once in the collab spec and point to it from Noir-Studio.
- **Noir-Studio.md §1b.0 rule 3** writes `BLAKE3(validated bundle bytes)` while Source-Resolution.md §5 uses a tagged `blake3:` digest. This is a possible drift; the checker noted it in passing and I did not verify it.
- **Plan, milestones/Noir-Studio.milestones.org**: NS2a could name the two concrete crossings that finding 10 and finding 6 point at: in-tab project scripts reaching the forwarded `/api/v1/*` and `/auth/*` on `ide`, and CPU and memory budgets for user code. NS8a could name a canonical studio-bundle format, reusing Source-Resolution.md §4a/§4b extraction rules for user uploads (finding 7's residual).
- **Noir-Studio.md §4.4** (finding 3, below the bar): one sentence on what an interrupted multi-file operation leaves behind would close it. Not needed before NS5.

## What only a live run or an operator decision can settle

- Whether the provisional bound should admit this batch's 4 findings (operator or manager). Otherwise they wait for a slot.
- Finding 1: the two-session interleaving test in codetracer (cheap; the code exists).
- Finding 2: whether the codetracer-ci front door logs the full path of `/collab/join/<token>` and whether tokens are single use or expire in the server code (not specified; the checker did not examine it).
- Findings 4 and 5 need NS3a and NS6 to exist.
- Whether the operator accepts the reviewer's security framing (2, 10) as launch blockers beyond NS2a.

## Housekeeping

- Working clones are in `~/spec-review-filing/r5ct3/work/{main,checker1,checker2}` (codetracer-pm, unmodified). They are left in place for whoever files from the ledger; delete them when done.
- Friction notes: `friction-notes-r5ct3.md` (3 entries).

STAGE A DONE
STAGE B DONE
STAGE C DONE (nothing filed: bound reached)
STAGE D DONE (nothing to confirm)
STAGE E DONE (no spec change)
STAGE F DONE
