<!-- cspell:disable -->

# Batch x3rb report (reprobuild-specs = reprobuild-pm), 2026-11-29

STAGE A DONE · STAGE B DONE · STAGE C DONE (nothing new to file) · STAGE D DONE (nothing to confirm) · STAGE E DONE (no spec edit) · STAGE F DONE

## Preflight

- Every cited document is in **reprobuild-pm** (private; renamed from reprobuild-specs; mainline `latest`, direct push). The tracker is `reprobuild-pm/issues/`, Markdown header-table records, lifecycle `provisional → confirmed → in-progress` (Provisional-Issue-Lifecycle.md). Placement follows precedent/filing-report-reprobuild.md.
- I cloned with `--filter=blob:none` (`is-shallow-repository` false). I searched the archive in a full bare clone, because the pickaxe in the partial clone was too slow (friction note).
- Push access is shown by the push of `604bdae0`.
- Read at `86d1d51a` (head 2026-11-29). The reviewer read `f263a7e8`. None of the cited text changed in a way that matters.
- **Overlap:** batch `r3rb` checked 8 of these 10 findings at the same time and filed one of them, my f9, as `3f90a602` (friction note). My checkers on f3, f4, f5, f8 and f10 are independent of r3rb's and reached the same outcomes.

## Verdicts (checks.json)

| #   | Finding                                                     | Verdict                                                                                                                                                          | Outcome                                                                                                  |
| --- | ----------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| 1   | Nimble fetch workers are threads of the publisher           | already specified: reviewer miss (audit B16 says it; deviation D2 exits before any live generator; NPC-AREQ9)                                                    | not filed                                                                                                |
| 2   | `repro cas gc` on the per-user store                        | already specified: reviewer miss (Configuration-Storage-Principles names it an operator-instructed exception; `repro store gc` is the reference-aware collector) | not filed                                                                                                |
| 3   | Per-user RunQuota daemons on unprovisioned POSIX hosts      | already specified: reviewer miss ("One daemon per _user_ is still not one per _host_")                                                                           | not filed; proposed amendment A1                                                                         |
| 4   | Linux early helper → false `mcComplete`                     | already specified: reviewer miss (Bootstrap §2.1, §4, §6, §8.2; in-progress record 2026-10-22-linux-syscall-hook-…)                                              | not filed                                                                                                |
| 5   | Remix registrar decodes hostile manifests                   | already specified: reviewer miss (G19, TM-6 refuses Edge exposure)                                                                                               | not filed; proposed amendment A2                                                                         |
| 6   | Full-engine deploy-agent on add-on hosts (D8)               | duplicate of `issues/2026-11-12-the-full-engine-agent-on-an-add-on-host-…` (its options 1–3 are the finding's fix)                                               | nothing added                                                                                            |
| 7   | Windows ALPC-delegated work outside the job                 | duplicate of `issues/2026-10-20-io-mon-windows-ipc-connect-does-not-record-alpc.md` (its option 5 is the finding's fix)                                          | nothing added                                                                                            |
| 8   | No independent security review of Remix registry            | already specified: reviewer miss (TM-6, M3a open, M4 needs operator go-ahead)                                                                                    | not filed                                                                                                |
| 9   | Remix activation relies on an unspecified ReproOS substrate | duplicate of `issues/2026-11-29-remix-activation-relies-on-…` (r3rb, OD-12)                                                                                      | **evidence added**: M6 has no test that stops activation at each phase. reprobuild-pm `604bdae0`, pushed |
| 10  | Gateway binary skew (PG-10)                                 | already specified: reviewer miss (§8 describes the chain; PG-10 plans the test; PG-11 depends on PG-10)                                                          | not filed                                                                                                |

## Counts

- Checked: 10. Seven by an independent checker (f1–f5, f8, f10). The filer settled the three duplicates (f6, f7, f9) against the existing records.
- Held: 0 new. Held in part: 0. Rejected: 7, all `already specified: reviewer miss`; none was `spec lags code`. Duplicates: 3, all true as stated, one of which got evidence added.
- Filed as provisional: 0. Moved to confirmed/open: 0. Specs changed: 0, so no gap records are owed. Plans filed: 0. Waiting in the ledger: 0 (`ledger-waiting.json` is `[]`).
- **Precision:** 0 of 10 new defects (0.0). If the three true duplicates count as held: 3 of 10.

## Commits

- reprobuild-pm `604bdae0` (latest, pushed; `git ls-remote` matches): adds a dated "Re-raised 2026-11-29 (batch x3rb)" entry to the Remix store-substrate record. No other commits.

## Proposed amendments (not made: each falls below the bar, and the brief edits only confirmed findings)

- **A1** `spec/RunQuota-Host-Configuration.md`, introduction: "a host has exactly one lease coordinator … every user on the host therefore shares that daemon" should be limited to a provisioned host. This is the DRY risk with §"The shared per-user daemon (POSIX)". Local-Daemons-And-Control-Plane.md "one daemon serves the host on a fixed endpoint" has the same problem. r3rb proposed the same correction independently.
- **A2** `milestones/ReproOS-Remix-Protocol-And-Registry.milestones.org` M3a: the verification `test_validator_escape_is_contained_layer_by_layer` describes only the validator escape. G19 requires it to "cover the Interior decode path". r3rb noted the same.

## What only an operator or a live run can settle

- The owner decisions already open in the duplicate records: D8 (f6), the ALPC route (f7), OD-12 (f9).
- Whether any repository is already wired through `repro gateway migrate` with a `required` rule before PG-10 lands (f10's checker could not see operator machine state).
- How the campaign counts the 8 findings that r3rb and x3rb both checked.
