<!-- cspell:disable -->

# gapfix4 report: r7ct s3-3 (codetracer-pm cb35255f)

## Record

- File: codetracer-pm `issues/2026-11-29-boundary-c-record-vs-replay-snapshot-is-taken-with-the-recorders-infra-threads-unparked.md`
- Commit: codetracer-pm `f0bda9909`, fast-forward pushed to `latest` (d85ee2bb1..f0bda9909). The pre-commit hook ran; `--no-verify` was not used.
- Status `provisional`, kind `divergence`, severity `medium`. Observed in codetracer-native-recorder `agents` @ 5dd000ebf and codetracer-pm `latest` @ 213191161.

## What it records

- **Spec text.** `MCR-Snapshot-Lockstep-Soundness.md` §3.1 and the §3.2 table, as amended by cb35255f, say a record-vs-replay comparison may snapshot only at a §2 sync-turn barrier or at a provably-single-threaded instant, on both arms. §4.1 and §6 (SLS-1) also require every infra thread to be parked and counted before the boundary-C snapshot.
- **Code.** The recorder builds none of this. On macOS record, `library_init.nim` calls `ctInstallExceptionHandler()` before `bcMac.emitBootstrapFinalSnapshot`, with no park or arrival barrier. The other two callers and the replay-side `verifyReplayBootstrapDeterminismMacos` have none either. No sync-turn barrier exists anywhere. `lockstep_diff_cmd.nim` compares two replays with each other, not record with replay.
- **Plans.** Nothing plans the work. No milestone mentions SLS-1 or a sync-turn barrier. The Cooperative-Replay Address Determinism campaign (Mechanism 2 notes under M-CRAD-12) dropped the quiesce barrier: it says heap isolation "Supersedes the quiesce-barrier". That conflicts with memo §4.2.
- **Suggested direction.** Add SLS-1 as a deliverable in the milestone that owns the boundary-C gate. Alternatively the owner amends memo §4.1 and §4.2.

## Search and check

- Searched open and resolved records in codetracer-pm `issues/` (pickaxe on Snapshot-Lockstep, SLS-1, quiesce barrier, sync-turn barrier, infra-thread), plus `milestones/`, `spec/`, `research/` and `design/`.
- The only hits were f714a2b26 and 5e6e2ca07, which filed and closed the text contradiction. 5e6e2ca07 says "No code change is owed: the memo's scheme is unbuilt".
- `issues/2026-10-04-boundary-c-intermittently-differs-...` is a different residual (an uncaptured `TPIDR_EL0` input). It is not a duplicate, and the new record cross-references it.
- An independent reader confirmed every citation, found nothing that defeats the claim, and rated it medium.

## Test

no test: the behaviour is observable only as the set of threads running at the boundary-C snapshot instant, on a macOS arm64 host. The recorder has no park site or arrival counter a test could assert against. A strict expected-failure test would need a macOS arm64 runner and a thread-state probe that does not exist, so it is not cheap to write. A static check of call order would not test the behaviour. The record's `Confirmation` section describes the test to write once SLS-1 has a park site.

No spec was edited.
