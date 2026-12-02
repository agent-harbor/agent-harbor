<!-- cspell:disable -->

# Filing report: batch rb-b8 (reprobuild-specs → reprobuild-pm)

> Manager-only. It names private paths and the private tracker. Do not paste it into a public tracker.

Clusters: `reproos-attestation-and-remix`, `runquota-shared-memory-transport`. Bundles were read at reprobuild-pm `c40c09c3`. Re-read at `latest` heads `e3ce64f7` to `55e92ce0`; neither cited spec changed between those commits.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec edits) · STAGE F DONE

## Placement and preflight

- The tracker is `metacraft-labs/reprobuild-pm` `issues/`. It is PRIVATE, the viewer has ADMIN, the mainline is `latest`, and changes are pushed directly (AGENTS.md "Landing a change"). `reprobuild-specs` is the old name of the same repository (see precedent).
- The clone has full history (`--filter=blob:none`). There are no managed hooks, and nothing refused a push. All the code repositories cited (`reprobuild`, `nim-shm-lease`, `nim-shm-queue`, `reproos`, `runquota`) are PUBLIC. Nothing was written to any of them.
- Record format: the tracker's own Markdown shape and its `Provisional-Issue-Lifecycle.md` spellings, not `.org`, so `ah lint` does not apply. A measured record is `open`, per Recording-Issues/Provisional-Issues: "file it open".
- Duplicate search, per finding, covered:
  - open records, grepped by keyword;
  - the names of all 1,892 deleted `issues/` files;
  - the full contents of the 1,882 deleted blobs, batch-fetched and grepped by per-finding patterns.
    No duplicate was found. Related records are cross-linked in each record.

## Counts

|                                                  | n                                                                                                                   |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------- |
| Findings checked                                 | 10                                                                                                                  |
| Holds                                            | 7 (F0, F1, F3, F5, F6, F8, F9)                                                                                      |
| Holds in part                                    | 3 (F2, F4, F7)                                                                                                      |
| Does not hold                                    | 0                                                                                                                   |
| Already fixed or specified                       | 0 (F2 is largely specified in CLI/attest.md and F4 is planned as AM6; both count as "holds in part", below the bar) |
| Duplicates                                       | 0                                                                                                                   |
| Filed as provisional                             | 7 (F0, F1, F3, F6, F7, F8, F9)                                                                                      |
| Filed open (measured)                            | 1 (F5)                                                                                                              |
| Moved to open by a document comparison (stage D) | 0                                                                                                                   |
| Specs changed                                    | 0                                                                                                                   |
| Plans filed                                      | 0                                                                                                                   |
| Waiting in the ledger                            | 0                                                                                                                   |

Precision: held in whole or part 10/10 (1.0); held in whole 7/10; cleared the bar and filed 8/10 (0.8). F2 and F4 are real but below the bar. After reading the code I narrowed F9's grant-side exposure; the checker's verdict was UPHELD.

## Records (all in reprobuild-pm `latest`, pushed, `git ls-remote` = local HEAD after each)

| F   | Sev (checked) | Status              | Commit     | File under `issues/`                                                                                                                  |
| --- | ------------- | ------------------- | ---------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| F0  | High          | provisional         | `aaac9956` | `2026-11-29-the-attestation-agent-installs-any-secret-encrypted-to-its-public-ephemeral-key-so-a-relay-can-substitute-one.md`         |
| F1  | Low           | provisional         | `fd0cbcf0` | `2026-11-29-the-shared-memory-reaper-frees-a-grant-when-its-requester-dies-while-the-child-it-launched-still-runs.md`                 |
| F3  | Low           | provisional         | `56eefe7d` | `2026-11-29-a-registrar-suspended-between-its-slot-claim-and-its-anchor-store-loses-its-slot-to-the-reaper.md`                        |
| F5  | Medium        | **open (measured)** | `d6539117` | `2026-11-29-two-shm-reapers-running-at-once-wipe-a-live-clients-fresh-registration-and-request.md`                                    |
| F6  | Medium        | provisional         | `2f3b6af3` | `2026-11-29-the-attestation-spec-never-says-who-creates-a-state-volumes-luks-key-or-that-it-differs-per-instance.md`                  |
| F7  | Medium        | provisional         | `d081b112` | `2026-11-29-a-live-combiner-stolen-from-can-overwrite-a-later-requests-payload-and-strand-its-grant.md`                               |
| F9  | Medium        | provisional         | `1c1fa6fe` | `2026-11-29-a-grantor-or-ring-producer-that-dies-between-publishing-and-waking-leaves-its-waiter-parked-for-good.md`                  |
| F8  | Medium        | provisional         | `a6818036` | `2026-11-29-a-generation-update-on-an-attested-image-has-no-specified-re-seal-step-so-the-new-generation-may-not-unlock-its-state.md` |

The commits were authored as `zahary@gmail.com`, the host's git config, with no attribution trailers.

Severity versus the finder: every RunQuota finding came down from HIGH. The shared-memory transport is "Non-goal for v1: … provisionally rejected" (`spec/RunQuota-Shared-Memory-Decision.md`), and no RunQuota path calls the arbiter or the reaper, although `nim-shm-lease` implements them. F0 stays High: it is implemented on reprobuild `dev`, and §11 names the adversary.

## Not filed (below the bar), with reasons and proposed document corrections

- **F2 (manifest placement): holds in part, below the bar.** `spec/CLI/attest.md` §"Where the expected measurements come from — and where they will not" already says "An attested image cannot carry its manifest inside the filesystem the manifest measures … so a machine that serves one serves it from outside the integrity guarantee `dm-verity` provides", and the verifier's pin is the authority. reproos `agents` `configure-installed-root.sh` does not bake the manifest in, and the endpoint answers 404. _Proposed correction:_ in ReproOS-Remote-Attestation §6.3, replace "Serve the baked-in measurement manifest" with "Serve the measurement manifest from outside the measured root (for example beside the UKI on the ESP); absent until a location is chosen".
- **F4 (activity does not reach the planner): holds in part, below the bar.** §6.2.1 discloses the gap, and it is planned as `milestones/Activity-Module-DSL.milestones.org` AM6 (planned). Under the guide, a finding that a plan lists is not an issue. The Core-Invariants framing failed the check: on reprobuild `agents` a system activity that lists packages is refused. _Proposed corrections:_
  1. Qualify §6.2's "installs the `attestation-agent` package and enables `attestation-agent.service`" until AM6 lands.
  2. Reconcile §6.2.1's "It is not a prerequisite of anything here" with the fact that the agent is never installed without AM6.
  3. §6.2's "nothing at plan time could catch it" is stale against Execution B6 `attestationConfigForImage`, which is on reprobuild `agents`, not yet `dev`.

## Stage D

- F5 was demonstrated by the checker, who ran a scratch Nim program against nim-shm-lease `dev` `22e3100` with the library's schedule hooks. I re-ran it from a fresh clone (same output) and added a sequential control, which passes. The program, both outputs and the commands are in the record. A copy is in `evidence/f5-repro/` here.
- No other filed finding is settled by comparing documents. Each one needs running software (QEMU + swtpm harness, a schedule-hook test, or an attack-shaped agent test), so each stays `provisional` with its confirmation plan.

## Stage E: no spec edits; proposed amendment

- **F5 (the only open record).** Amend Structures §"What a pass does": a reaper takes a slot exclusively by a CAS of the state word (`occupied(g) → reaping(g)`, generation-tagged), which registration and arbitration respect, and performs its clearing stores only under that claim. The amendment also has to specify recovery of a reaper that dies holding `reaping(g)` without letting a paused reaper store into a reused slot. I did not write it: the state-word layout, the dead-reaper recovery and the interaction with registration are a design I am not confident of, and the project's convention (spec body = implemented state; see friction) conflicts with describing it as present. The gap is already filed (the F5 record's Expected).

## What only a live run or an operator decision can settle

- **F0:** an attack-shaped agent test (relay substitutes a ciphertext). reprobuild is public, so the test must travel as a patch in the private tracker. The owner must also decide between broker signatures and authenticated HPKE.
- **F6 and F8:** need M4's encrypted preset and the QEMU + swtpm harness before any test can run. F8's transaction (pre-seal B alongside A, retire A later) is a design choice for the owner. The mechanism is demonstrated (Execution E4).
- **F1, F3, F7, F9:** schedule-hook tests in nim-shm-lease on macOS arm64 (and on Linux, which now builds and runs; see F5's side observation).
- **RunQuota shared memory as a whole:** whether these records should wait, given that the transport is provisionally rejected, is an operator decision. They are filed Low or Medium for that reason.
- **The bound:** the tracker already holds 190 provisional records. I applied "≤ 10 unconfirmed" per batch (see friction). If it was meant tracker-wide, nothing should have been filed.

## Process notes

- `candidates.json` `fields` were empty. I cut each finding from its own section of the answers file and gave each checker only that one finding (Problem/Scenario/Fix), never the answers or other findings.
- There were 10 fresh checkers, at most two at a time, each in its own clone. One checker (F5) was resumed once, to save its program.
- A checker's code quote (F3) was not in the code, and I replaced it. I re-verified every quote in the records against the repositories myself.
- Friction notes: `friction-notes-rb-b8.md` (7 entries). Verdicts: `checks.json`. Ledger: `ledger-waiting.json` (empty).
