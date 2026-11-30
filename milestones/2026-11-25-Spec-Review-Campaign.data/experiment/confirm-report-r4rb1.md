<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r4rb1 (reprobuild-specs = reprobuild-pm; clusters spec-cli-part-1, spec-s1, spec-s4, spec-s5)

> Manager-only document. It names private paths. Do not paste it into any public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (stage A)

- Every cited document (`spec/ReproOS-Add-On-Mode-Threat-Model.md`, `spec/CLI/attest.md`, `spec/RunQuota-Host-Configuration.md`, `spec/RunQuota-Memory-Caps.md`, `spec/Push-Gateway-Wiring-And-Policy.md`) is in the private `metacraft-labs/reprobuild-pm`. `gh` reports it PRIVATE, viewer ADMIN. Its `AGENTS.md` sends issues about `reprobuild` and `runquota` to `issues/` there. Mainline is `latest`, with direct push. The fresh clone had no managed hooks. Records are Markdown with a header table (`Provisional-Issue-Lifecycle.md`), and the demonstrated state is spelled `confirmed`. `ah lint` does not apply (no `.org` records).
- I made a fresh `--filter=blob:none` clone over HTTPS (SSH refused; see friction notes), not shallow, 11,143 commits. It was at `latest` `c7aef15e` at the start and `92233e7a` before my commits. All five cited documents are unchanged since the bundle commit `01ef6fb7`. Code was read at reprobuild `agents` `6d7f9babc` and runquota `agents` `41718e4`. Both are public, and nothing was written to either.
- Duplicate search:
  - open `issues/` grepped for each cited document and for keywords (deploy-agent, secrets-dir, D8, rpi2, PCR, tpm2, lease, report-url, expect-growth, placement, ratchet, D19, gateway, basename);
  - deleted record names via `git log --diff-filter=D --name-only -- issues/` (5,089 lines);
  - candidate deleted records read with `git show <sha>^:path`;
  - `milestones/` grepped for the lease and gateway work.

## Counts

|                                    | n                                                                                                                                        |
| ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| Findings checked (`file_first`)    | 10, by two independent checkers (5 each, own working copies)                                                                             |
| Held                               | 1: F2                                                                                                                                    |
| Held in part                       | 2: F7 (clears the bar), F9 (below the bar)                                                                                               |
| Rejected                           | 7. All are `already specified`: 6 reviewer misses (F1, F4, F5, F6, F8, F10) and 1 spec lags code (F3). None was `does not hold` outright |
| Duplicates                         | 2: F1 (of the 2026-11-12 full-engine-agent record), F5 (of the 2026-11-16 PCR-11 record)                                                 |
| Filed as provisional               | 1: F7                                                                                                                                    |
| Filed `confirmed` (measured)       | 1: F2                                                                                                                                    |
| Moved to open (`confirmed`)        | 1: F2                                                                                                                                    |
| Evidence added to existing records | 1: F5                                                                                                                                    |
| Specs changed                      | 1 commit (F3)                                                                                                                            |
| Plans filed                        | 0                                                                                                                                        |
| Waiting in the ledger              | 0 (`ledger-waiting.json` is empty; 2 new records against the bound of 10)                                                                |
| Deferred, untouched                | 60                                                                                                                                       |

**Precision.**

- Held over checked: 1/10 = **0.1**.
- Held plus held in part: 3/10 = **0.3**.
- Clearing the bar: 2/10 (F2, F7).
- New to the tracker: 2 records, plus 1 addendum and 1 spec correction.

## Verdicts (full text in `checks.json`)

1. **F1 (CRITICAL, add-on full-engine agent): already specified, reviewer miss; duplicate.**
   - Deviation D8 (§12) and T8/T10/T17/C67 state both violations: root-side decoders with the network, and on-disk `--secrets-dir` plaintext.
   - Admitting or refusing the entry point is left to the owner, in `issues/2026-11-12-the-full-engine-agent-on-an-add-on-host-keeps-on-disk-plaintext-and-root-side-decoders-the.md`, which is blocked on that decision.
   - The claim adds only fix proposals. Nothing was added.
2. **F2 (lease owner vs plan-only launch): holds; measured.**
   - The CLI lease names the planning process (`thisProcessOwner`). The installed `repro` 0.2.35 reports `olDead`/`rdOrphaned` 7 s into an 1,800 s hold, so an instance created from the printed, tagged plan would be destroyed at the next sweep.
   - Filed `confirmed`. Severity is Medium: the consequence is high, but no record shows operators running leased plans by hand.
3. **F3 (per-user daemon vs host budget): already specified, spec lags code.**
   - The per-user section says two users get two daemons and that provisioning gives one authority (operator decision 2026-11-05).
   - The preamble still said every host has exactly one coordinator. Corrected.
4. **F4 (ratchet definitions conflict): already specified, reviewer miss.** The §3 banner declares §4.2's "Arity" table superseded by D19, and Test-Certificates.md §"Branch matching" gives D19 normatively. Proposed amendment below.
5. **F5 (TPM accepted on PCR 11 alone): already specified, reviewer miss; duplicate.**
   - attest.md states the narrowing and links the 2026-11-16 record (fix in M4, blocked on an owner decision).
   - The new point is that `accepted` carries no scope caveat, and no caveat exists in the code. Added as an addendum.
6. **F6 (expect-growth shared across users): already specified, reviewer miss.** Host-wide sharing is stated with its limits (raise-only, declarer or root, bounded by the machine budget B).
7. **F7 (gateway keyed by workspace basename): holds in part.**
   - The layout and §5.1's "two workspaces cannot collide" are false for two same-basename roots under one cache root, and the code overwrites the shared config.
   - The two-user scenario does not hold (per-user cache root). Lowered to Medium and filed provisional.
8. **F8 (rpi2 not reconciled): already specified, reviewer miss.** §11.1 and D6 mark G10/G12/G16 open on rpi2, and D8 records the entry-point conflict, with an open record.
9. **F9 (`--report-url` SSRF): holds in part, below the bar.**
   - The spec has no destination policy.
   - The code already does no redirects, sends no credentials, caps responses at 4 MiB and times out at 10 s, and the URL is the operator's own argument.
   - Not filed.
10. **F10 (Linux memory-cap default off without placement): already specified, reviewer miss.** The narrowed default is stated twice with its reason, `runquota status` shows the effective mode, and the code (`narrowedDefaultMemoryCapMode`) matches.

## Commits (reprobuild-pm `latest`, pushed in one fast-forward; `git ls-remote` = `6fdec9a8`)

| Commit     | What                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `28601bc3` | New record F2, `issues/2026-11-29-a-lease-taken-by-repro-attest-launch-names-the-planning-process-as-its-owner-so-the-first-sweep-after-it-exits-reaps-the-instance-early.md` (`confirmed`, measured)                                                                                                                                                                                                                                                                                                                                                     |
| `afc0c7d4` | New record F7, `issues/2026-11-29-two-workspace-roots-with-the-same-basename-share-one-push-gateway-and-each-wiring-overwrites-the-other-s-config.md` (provisional)                                                                                                                                                                                                                                                                                                                                                                                       |
| `c69ccbfa` | F5 addendum in `issues/2026-11-16-tpm-sealing-and-verification-code-use-pcr-11-alone.md`                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `6fdec9a8` | Spec `spec/RunQuota-Host-Configuration.md` preamble (F3, spec lags): the single coordinator holds only where the service is provisioned, with a pointer to §"The shared per-user daemon (POSIX)". **Gap record: none needed; the code already matches.** runquota `agents` `41718e4`: `libs/runquota_ipc/src/runquota_ipc.nim` `userEndpoint*` (per-user endpoint) and `hostWideEndpointDir*` (host-wide endpoint). The behaviour is the one the per-user section describes, decided 2026-11-05 and specified 2026-11-11. The status line was not touched |

All commits are path-limited (`git commit --only`) with multiline Conventional-Commits messages and no attribution trailers. The spec commit carries no history and does not mention the review.

## Confirmation (stage D)

- **F2** was demonstrated by a cheap run of the installed binary:
  - `repro attest launch … --lease-store`, using the SEV firmware vector and the arguments of reprobuild's `t_cloud_adapter_launches_nothing_in_ci.nim`;
  - then `repro attest reap` without `--destroy`.
  - Nothing reached a cloud, and the destroy itself was not run. The command and output are in the record's Evidence section, and the regression test's plan is in Confirmation.
  - Side observation in the record: refused launches also leave lease records in the store.
- **F7** needs running software (two workspaces and `repro gateway migrate`). It stays provisional with its plan, and nothing was built.

## Spec changes (stage E) and proposed amendments not made

- Only F2 is `confirmed`. Its spec fix needs a design choice: a plan-only lease with no process owner (deadline-only reaping), or an adoption step that names the holder. I am not confident which is right, so I made no edit. The record proposes both, and the record itself is the gap record.
- **Proposed amendment, Push-Gateway-Wiring-And-Policy §3–§4 (F4).**
  - §3 declares that "the rest of this section describes the design as it stood before the decision". So §4.1's composition with `W` and the §4.2 Arity table, with its "residual exposure", are retained history, superseded by D19 and by the retirement of the workspace `[certificates]` table.
  - The DRY fix is to replace that narrative with a short statement of the current rule and a pointer to Test-Certificates.md §"Branch matching", which owns D19.
  - I did not make it, because it is a rewrite of a large section and not a one-table edit.
- **Proposed correction, CLI/attest.md `--report-url` (F9).** State the bounds the code applies: one GET, no redirects, no credentials, 4 MiB, 10 s. Below the bar, so not done.
- **Proposed correction, RunQuota-Memory-Caps.md §"Operator decisions (2026-11-29)" (F10, checker's note).** The entry "Linux caps go on by default" could carry the placement qualifier itself. Editorial, so not done.

## Only a live run or an operator can settle

- F2:
  - whether operators run leased plans by hand today (this decides the severity);
  - which fix: deadline-only plan leases or a holder-adoption step;
  - the destroy half under a real (or fake-provider) sweep.
- F7: the integration test (two same-basename workspaces, `repro gateway migrate`), and whether `refs/cache/<ws>/` has the same collision (not checked).
- F1 and F8: the owner's D8 decision (refuse or accept the full engine's agent on add-on hosts), and which agent rpi2 runs.
- F5: the owner decision blocking the M4 TPM fix.

## Notes

- No online reviews were run. No heavy build was run. Nothing was written to a public repository.
- The two checker worktrees and the probe directory were removed. My scratch clones (reprobuild-pm, reprobuild, runquota) and the checkers' reprobuild-pm clones remain under the session scratchpad.
- No Markdown linter is installed on this host, so the changed files were not linted.
- Friction notes: 6 entries in `friction-notes-r4rb1.md`:
  - SSH clone refused, HTTPS works;
  - no `Spec-Writing.md`;
  - the bound has no counting rule;
  - the slow deletion ledger in a partial clone;
  - reviewer miss versus spec lags;
  - a measured decision without the destructive act.
