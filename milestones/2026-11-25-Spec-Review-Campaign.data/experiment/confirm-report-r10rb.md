<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r10rb (project reprobuild-specs, cluster `cov-reprobuild-specs-spec-s1`)

> **Manager-only document.** It names a private tracker and private specifications.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where things went

- Every cited document is in `reprobuild-specs`, which is now `reprobuild-pm` (as `precedent/filing-report-reprobuild.md` says). The bundle commit `fe9a1e70` is an ancestor of `latest`.
- The tracker is `reprobuild-pm/issues/`. `gh repo view` reports it PRIVATE, and I have ADMIN access. Mainline is `latest`, landed by direct fast-forward push. The clone has no hooks.
- runquota's in-repo `issues/` is legacy (README deviation register), so nothing was filed there; it was searched.
- Nothing was written to any public repository, and nothing went to agent-harbor or platform.
- Clones: fresh `--filter=blob:none` clones with full history, under `work/`. `pm-*` was used for filing. `chkA/` and `chkB/` were the checkers' copies (reprobuild-pm, runquota, reproos, reprobuild). They are left in place for the re-review.
- Read at: reprobuild-pm `f4775d56` (checks ran from `0d1c0b0b` to `f4775d56`), runquota `agents` `70ffa4f`, reproos `agents` `531916a`, reprobuild `agents` `0b4ef176d`.
- Duplicate search:
  - grep over open `issues/` and `milestones/` (reprobuild-pm) and the legacy `runquota/issues/`;
  - the names of every deleted record (1934 in pm, 43 in runquota; `git log --no-renames --diff-filter=D --name-only`);
  - earlier batches' `checks.json`. r4rb1 F6 is the same as f3 and was rejected the same way.
- Checkers: one fresh sub-agent per finding, never more than two at once. Each had its own working copy and got only the finding's text, from `guides/check.md`. Raw verdicts are in `work/results/`, and every verdict is in `checks.json`.

## Counts

|                                                                              | n                                                                                 |
| ---------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| Checked                                                                      | 10                                                                                |
| Holds                                                                        | 1 (f8)                                                                            |
| Holds in part                                                                | 4 (f1, f4, f5, f7)                                                                |
| Rejected: already specified, reviewer miss                                   | 4 (f3, f6, f9, f10)                                                               |
| Rejected: already specified, spec lags code                                  | 1 (f2)                                                                            |
| Duplicates                                                                   | 0                                                                                 |
| New records filed                                                            | 4: f1, f4, f7 filed already `confirmed`; f8 filed `provisional`                   |
| Moved to `confirmed` (the brief's `open`) by a comparison over the documents | 3 (f1, f4, f7)                                                                    |
| Specs changed                                                                | 3 commits (f2, f5, f6)                                                            |
| Plans filed                                                                  | 1 milestone commit (f5: one M1 task and one M2 task)                              |
| Waiting in the ledger                                                        | 0. `ledger-waiting.json` is empty, and the 6 `deferred` findings were not checked |

**Precision:** held, full or partial, over checked: 5/10 = 0.5. Held as written: 1/10.

### Rejections and narrowings (quotes in `checks.json`)

- **f2 (HIGH, Linux cap-exceeded needs root kill evidence): already specified, spec lags code.**
  - runquota `agents` `f31d608` (`memoryCapVerdict`) already classifies a cap OOM with a kill but no root kill evidence as `capReached`, with a verdict-table test. I verified this myself.
  - The trigger, a parent that swallows its child's OOM, cannot happen: `memory.oom.group = 1` on the leaf kills the root too.
  - The spec's classification list and the protocol's `capReached` definition were behind the code. Spec fixed.
- **f3 (HIGH, cross-tenant `expect-growth`): already specified, reviewer miss.**
  - §Declaring growth shares declarations host-wide on purpose, gives its reason and limits it: raise-only, reset only by the declaring uid or root, never above _B_.
  - The same lift is possible through the shared learned rows anyway.
- **f6 (HIGH, unauthenticated metadata): already specified, reviewer miss.**
  - A2 and KG-18 accept the spoofed-key residual.
  - M1 deliverable 5 (`d921de9c`, added today by another session) plans the signature gate, with a pending test.
  - KG-10's owner line was stale and has been corrected.
- **f9 (MEDIUM, Windows 95% kill): already specified, reviewer miss.**
  - §Windows: "`capExceeded` follows the kill, not only the peak-vs-cap comparison".
  - Learning ignores the peak of any breach.
- **f10 (MEDIUM, cap vs reload before spawn): already specified, reviewer miss.**
  - The cap is "fixed at the grant", and a reload leaves granted leases "never revoked".
  - The mode is read at launch.
- **f1 (CRITICAL to Medium):**
  - This is git-gc(1)'s documented race, bounded by the two-week `gc.pruneExpire`.
  - It is reached only by naming by id an object that no leaf has named for that whole window.
- **f4 (HIGH to Low):**
  - The requirement exists; only the lease-status channel is missing.
  - The shipped prototype uses no receipt.
- **f5 (HIGH to Medium):**
  - The boot identity check exists since `c97fc16`, but it gates nothing.
  - The path is an off-pipeline snapshot.
- **f7 (HIGH to Medium):** nothing is signed or published yet.
- **f8 (HIGH to Medium):** reaching it needs a non-default unit policy.

## Commits (reprobuild-pm `latest`, all pushed; `git rev-parse origin/latest` = local HEAD = `58a518e1`)

| Commit     | What                                                                                                                                                                                   | Finding |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- |
| `a759cbea` | issues: new record, `confirmed (awaiting decision)`, pool gc vs concurrent leaf naming (search `f1-spi-concurrency.sh`, exit 1)                                                        | f1      |
| `07a8b4ff` | issues: new record, `confirmed`, Anywhere lease-status channel (search, exit 1)                                                                                                        | f4      |
| `5f7fcac4` | issues: new record, `confirmed (awaiting decision)`, SUP-4 has no owner (search, exit 1)                                                                                               | f7      |
| `e30b614c` | issues: new record, `provisional (awaiting decision)`, explicit memory-cap kill skips the unit check                                                                                   | f8      |
| `d2965793` | **spec(runquota)**: the Linux classification lists cap-reached-without-root-kill; the protocol's `capReached` definition covers it and points to the per-platform classification (DRY) | f2      |
| `9bbae6a5` | **spec(cloud-image-tm)**: KG-11 states that the identity check runs every boot and gates nothing                                                                                       | f5      |
| `b8adf766` | milestones(cloud-images): an M1 task (fail-closed SSH on an identity mismatch) and an M2 task (the converter refuses an enrolled disk)                                                 | f5      |
| `58a518e1` | **spec(cloud-image-tm)**: KG-10's owner line names M1 deliverable 5                                                                                                                    | f6      |

- Each record quotes the documents with their sections, gives the reasoning and the checker's corrections, and has a §"Confirmation". For the three confirmed records that section holds the literal script and its output. For f8 it holds the plan for the systemd test.
- The scripts are also kept in `work/cmp/`.
- The four records were each committed once. Their confirming searches ran before filing, so f1, f4 and f7 went in already `confirmed` (see friction notes).
- Checks run:
  - `markdownlint-cli2`, from the repository's `nix develop`, reported nothing on the touched `.md` files.
  - `typos` passed (exit 0).
  - Every relative link in the new records resolves.
  - `ah lint` on the milestone file reports 2 errors and 2 warnings, all on lines this batch did not write (friction note). It was not run on the records, which are `.md`.
- No `--no-verify`, no trailers.

### Gap record for each spec commit (Stage E)

- **`d2965793` (f2):** no gap; the code already matches the new text. runquota `agents` `f31d608`, `libs/runquota_process/src/runquota_process/cgroup_placement.nim` `memoryCapVerdict` sets `capReached` for `oom ≥ 1, oom_kill ≥ 1, killEvidence = false`. `t_memory_cap_linux.nim:409` tests it (`check v(1, 1, evidence = false).capReached`). `f31d608` is on `agents`, not yet on `origin/dev`.
- **`9bbae6a5` (f5):** the gap is planned in `b8adf766`:
  - `milestones/ReproOS-Cloud-Images.milestones.org` M1 §"Outstanding Tasks", "Fail closed on an instance-identity mismatch";
  - the same file, M2 §"Outstanding Tasks", "Refuse an enrolled source disk".
- **`58a518e1` (f6):** no gap of its own. The existing plan item is M1 deliverable 5, with the pending test `test_cloud_metadata_with_an_invalid_identity_signature_enrolls_no_key`.

### Failing tests (Stage E)

- f2: none needed. The behaviour is implemented and tested.
- f5: no test, because it is a security weakness and `reproos` is public (a test that demonstrates it would be an exploit). Each plan item states its test, and that it must not be committed to `reproos` before the check ships.
- f1, f4, f7, f8 are not open after a spec edit. They carry their test plans:
  - f1: waits on the owner's decision, and needs a blocking-hook harness;
  - f4: no implementation issues environment receipts yet;
  - f7: a planning gap, so a document fix;
  - f8: waits on the decision, and needs a systemd unit with `OOMPolicy=stop`, which is not safe on this host.

## Proposed amendments (not made: I am not sure they are right)

1. **f4, Anywhere-Preflight §5.2:** define the lease-status exchange.
   - Before each raw read and before export, the controller gets a fresh signed lease-held statement from the supervisor, bound to the challenge, the `leaseId` and a counter.
   - A missing or stale answer within a deadline aborts.
   - On monitoring loss the supervisor stops the guest.

   This is new protocol design, so it is for the owner (see the record's §"Expected").

2. **f1, Shared-Clone-Pool-Integrity SPI-GOAL-2 and §3.3:** if the owner picks answer 1 (accept git's race), state the goal for what the hook's scan saw and name the residual. The text depends on the decision.
3. **f8, Memory-Caps and Host-Configuration Trap 2:** the rule is stated in two places (Memory-Caps rule 4 plus its paragraph, and Trap 2 in both specs). Whatever the owner decides should be stated once, in Memory-Caps §"The default, narrowed for a launch", with Host-Configuration pointing to it.

## What only a live run or an operator decision can settle

- **f1:** accept git's gc race, or close it (record §"Needs owner decision"). The behaviour test also needs a reprobuild harness that blocks the hook.
- **f7:** which deliverable owns SUP-4, and whether it must land before M2 D4 mints a key. The question has waited for main-manager since 2026-10-22.
- **f8:**
  - Refuse, run advisory, or accept the risk (operator).
  - The confirmation run needs a disposable systemd VM.
- **f5:** falsifier F4 in a booted image (relaunch an enrolled disk), for the M1 task.
- **f4:** the M1 strict-preflight behaviour test, once a supervisor issues receipts.
- **Bound scope:** I counted this batch's new unconfirmed records, which is one. The tracker holds more than 200 provisional records (friction note).

## Notes

- Friction notes: `friction-notes-r10rb.md` (6 entries). Among them: the empty `docs` in candidates, the bound's scope, and the `confirmed (awaiting decision)` spelling.
- Another session committed to reprobuild-pm during this batch: `d921de9c` (KG-10's M1 deliverable) and a RunQuota-Protocol edit (`95e18373`). I rebased over them; nothing conflicted.
