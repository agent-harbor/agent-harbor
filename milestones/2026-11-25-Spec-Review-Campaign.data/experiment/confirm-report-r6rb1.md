<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r6rb1 (project reprobuild-specs)

> **Manager-only document. It names private paths. Do not paste it into a public tracker.**

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Where the records go

- Every document in `file_first` lives in `reprobuild-specs`, now `reprobuild-pm` (as `precedent/filing-report-reprobuild.md` says). The bundle commit `8b2efd5c` is an ancestor of `reprobuild-pm` `latest`.
- The tracker is `reprobuild-pm/issues/` (private). Mainline `latest`, direct fast-forward push. Nothing went to a public repository.
- Record format: the tracker's own Markdown with its lifecycle, `provisional` → `confirmed`. The brief's `open` is written `confirmed` (friction note).
- Clones, all `--filter=blob:none` with full history, under `work/`:
  - `pm-*`: for filing.
  - `chkA/` and `chkB/`: one per checker. Each has reprobuild-pm, reprobuild, runquota and nim-shm-queue.
- Read at: reprobuild-pm `latest` `072fb043`..`6825fde3`, reprobuild `agents` `79de74d27`, runquota `agents` `4019add`, nim-shm-queue `agents` `4ef19fe`.
- Duplicate search covered three sources:
  - `grep -ilE` over open `issues/` and `milestones/` for each finding's terms;
  - the 1922 deleted record names (`git log --no-renames --diff-filter=D --name-only -- issues`);
  - the earlier batches' `checks.json` (r2rb-\*, r4rb1, r5rb).
- Checkers: one fresh checker per finding, never more than two at once, alternating between `chkA` and `chkB`. Each got only its own finding's text (from `guides/check.md`), never the answers.

## Counts

|                                                   | n                                                                                                          |
| ------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| Checked                                           | 10                                                                                                         |
| Holds (as written)                                | 0                                                                                                          |
| Holds in part                                     | 2 (f1, f3)                                                                                                 |
| Does not hold                                     | 0 outright. Every other finding is "already specified" (below)                                             |
| Already specified: reviewer miss                  | 8 (f0, f2, f4, f5, f6, f7, f8, f9)                                                                         |
| Already specified: spec lags code                 | 0                                                                                                          |
| Duplicates (evidence added to an existing record) | 5 findings into 4 records (f1; f0; f2 and f4 together; f8)                                                 |
| New records filed `provisional`                   | 1 (f3)                                                                                                     |
| Moved to `confirmed` (the brief's `open`)         | 1 (f3, by comparison over the spec)                                                                        |
| Specs changed                                     | 1 commit (`f6602c8a`)                                                                                      |
| Plans filed                                       | 0 new milestone files. The f3 record is the gap record (below)                                             |
| Waiting in the ledger                             | 0 (`ledger-waiting.json` is empty; the bound was not reached). The 43 `deferred` findings were not checked |

**Precision:** 0/10 held as written; 2/10 held in part. Only one finding (f3) led to a new record.

### Verdicts, with reasons (quotes in `checks.json`)

- **f0 (CRITICAL, Remix atomic multi-store commit, OD-12): already specified: reviewer miss.**
  - The section calls itself "the proposed substrate contract". OD-12 asks "how one cut is taken across several stores, and how the generation pointer and the stores commit together", and M6 waits on OD-12.
  - It is a duplicate of the `remix-activation-relies-on-a-reproos-store-substrate…` record (confirmed, owner decision, Low).
- **f1 (CRITICAL, server lock gate trusts pusher labels): holds in part, Medium.**
  - The mechanism holds, but the spec states the limit itself. §6 Decision 3 calls it a "label-consistency check, not a tier check", and the Boundary statement says the server "claims nothing about the tier".
  - It is a duplicate of `2026-11-16-the-server-side-private-ref-check-is-self-attested.md` (provisional, owner decision). This is the third time a review has raised it.
- **f2 (CRITICAL, shm ring wedged by a dead producer): already specified: reviewer miss.**
  - Shm-Queue-Library §1a "Known limitation" and the Structures "Coverage boundaries" state it, with the repair recorded.
  - It is a duplicate of the `shm-queue-ring-drain-stalls…` record. The ring has no production consumer.
- **f3 (CRITICAL, Remix pre-commit validation unconfined): holds in part, Medium.**
  - What holds: I-2 permits release code only in "a Reprobuild build sandbox and the activated generation", but step 4 starts the candidate generation's services before the step-5 commit. No boundary covers that run.
  - What does not hold: the demand for a full confinement contract in this document. Run-time confinement is handed to ReproOS (§Permissions, §Out of scope).
- **f4 (CRITICAL, CAS-to-anchor window): already specified: reviewer miss.**
  - §1a lists the window as an open point.
  - The shm record's "Needs owner decision" point 2 gives the review's fix as option 2(b).
- **f5 (CRITICAL, delete/recreate resets the ratchet): already specified: reviewer miss.**
  - The stated trigger (deleting `agents`) is refused: §5.3 protects role branches, and `gatewayClassifyUpdates` on reprobuild `agents` implements it.
  - The remaining hole is owner-ruled and owned by PG-13 / Appendix A, and nothing runs `required` yet.
  - Batch r5rb rejected the same finding.
- **f6 (CRITICAL, gateway binary skew): already specified: reviewer miss.**
  - §8 states the hazard and the whole fix, marked ☐.
  - PG-10 owns it, with the test `t_gateway_rejects_a_push_served_by_a_repro_other_than_its_writer`.
  - PG-17 (`required`) depends on PG-11, which depends on PG-10.
- **f7 (HIGH, `repro test` mutates locks): already specified: reviewer miss.**
  - It is the deliberate 2026-10-09 decision (HL-10, TC-9a; Unified-Locking §13.7), with a rationale that the review's fix would undo.
  - `repro certify` is defined as `repro test --certify`.
- **f8 (HIGH, lint warning severity): already specified: reviewer miss.**
  - CLI/lint.md's "Undecided … (2026-11-16)" note defines the interim behaviour (the exit status decides) and points to the open decision record `2026-11-05-lint-allow-warnings-…`.
  - The candidates entry's heading does not match its fields (friction note).
- **f9 (HIGH, server integrity limited to the self entry): already specified: reviewer miss.**
  - §6 Decision 3 item 2 (DECIDED) states each limit, and §6/§9 limit the server to self-integrity.
  - §14.5 makes CI refuse a sibling it cannot pin.

## Commits (reprobuild-pm `latest`, pushed; tip `a40b2885`; `git ls-remote` equals the local HEAD)

| Commit     | What                                                                                                                                 | Finding |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------ | ------- |
| `bd96e6e5` | issues: new provisional record, Remix pre-commit validation vs I-2                                                                   | f3      |
| `efdbb4a2` | issues: the same record → `confirmed` by comparison (`i2cmp.sh`, exit 1; script and output in the record)                            | f3      |
| `f6602c8a` | **spec(remix)**: I-2 names pre-commit validation and puts it under the generation's ReproOS confinement; the comparison then exits 0 | f3      |
| `cf82a4e8` | issues: the record states the spec resolution and the M6 work it leaves                                                              | f3      |
| `a931ffe8` | issues: evidence added to the self-attested private-ref record (third re-raise, current code line)                                   | f1      |
| `f72f42ea` | issues: re-raise noted in the Remix store-substrate record                                                                           | f0      |
| `cf035122` | issues: two re-raises noted in the shm-queue ring record                                                                             | f2, f4  |
| `a40b2885` | issues: re-raise noted in the lint warning-policy record                                                                             | f8      |

- No trailers, no `--no-verify`, and the clone had no hooks.
- Gates run: `tools/check_manage_revocation_is_not_retroactive.py`, `tools/check_yank_refuses_members_only.py` and `tools/check_verb_alias_enrolment_gap.py`, all exit 0.
- `markdownlint`, `typos` and `ah lint` were not run: the records are `.md`, so `ah lint` has nothing to check (friction note).

### Gap record for each spec commit (Stage E)

- `f6602c8a` (Remix-Protocol I-2): the gap record is `issues/2026-11-29-remix-pre-commit-validation-runs-the-candidate-generation-which-i-2-does-not-allow-and-no-boundary-confines.md`, §"Spec resolution and what remains".
  - Activation is unimplemented.
  - M6 has no deliverable or test for confining the pre-commit step. The record names the M6 behaviour test and its control.

## pending push to agents

None. Nothing was committed to agent-harbor, platform or any product repository.

## Proposed amendments (not made: I am not sure they are right)

1. **f3, the `not-activated` outcome:** the operation record could say that `not-activated` covers the declared stores only. The closing paragraph of §"Activation and migrations" already says undeclared writes are outside the promise. Whether the outcome itself should report reach beyond them depends on what ReproOS can report, which is the owner's call (OD-12).
2. **f5, Push-Gateway-Wiring §4.2 / Appendix A:** they could say that §5.3's role-branch refusal already blocks deleting a role branch, so the delete/recreate hole reaches only non-role branches. Adding it might count as the kind of restatement the brief forbids for a reviewer miss. Owner's call.
3. **f6, Push-Gateway-Wiring "Implementation Status" (☐ rows) and §8 "Today the body …":** this is status text inside the spec. Under S12 it belongs in PG-10. Batch r5rb proposed the same for CLI/gateway.md. Moving it is a restructuring for the owner.

## What only a live run or an operator can settle

- f1: the owner decision among the record's options (accept, fail closed, server allowlist). Its confirmation test (a pre-receive accepting a forged or stripped label past `--no-verify`) needs a reprobuild build. It was not run.
- f3: the M6 behaviour test in a disposable ReproOS VM, and whether ReproOS can confine and report a candidate generation before the switch.
- f0, f2, f4, f8: the owner decisions already recorded in their records. Nothing new.
- `rb-cli-surface` was extracted with headings and bodies out of step. The bodies of review findings 2 (universal JSON), 3 (collection enrolment) and 5 (analytics) are in no candidate, and several `deferred` entries carry the wrong body. It needs re-extraction (friction note).

## Notes

- Friction notes: `friction-notes-r6rb1.md` (3 entries).
- The clones are left under `work/` for the re-review. `work/results/` holds each checker's raw verdict, and `work/i2cmp.sh` is the f3 comparison.
