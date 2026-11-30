<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch r4ct13 (codetracer-specs = codetracer-pm, cluster ctfs-seek-reader-and-format-evolution)

> Manager-only. It names private repositories and paths.

Date 2026-11-29. Every record and spec change is in `metacraft-labs/codetracer-pm` (PRIVATE; renamed from
`codetracer-specs`, per `~/m/repos/codetracer-pm.toml` `previously`). It was pushed to `latest` as a plain
fast-forward after one rebase over two upstream commits. Tip after the push: `1bf6d956`, the same as `git ls-remote`.
The clone has full history (`--filter=blob:none`), no managed hook, and no `--no-verify`. Nothing went to a
public repository. agent-harbor and platform were not touched.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight

- Owner and tracker: `codetracer-pm/issues/` (Markdown records with a header table, the tracker's own format; `ah lint` does not apply, because there is no `.org`). Push access: ADMIN.
- Spec text is unchanged between the reviewed pin `9b9829c1` and the head `7ff8c223` for every cited file (`git diff --stat` is empty).
- Bound: codetracer-pm already held **10 provisional** spec-review records, which is the limit. So this batch filed no provisional record. Findings that a comparison settles were filed `open`. Findings that need a live run went to the ledger (friction note 1).
- Duplicates: searched open records (grep for the findings' terms) and resolved ones (`git log` over `issues/` for seek, CTFS and finalization terms, including deleted files). Four of the ten were already filed from this cluster on 2026-11-28/29.

## Counts

|                                                                 | n                                                              |
| --------------------------------------------------------------- | -------------------------------------------------------------- |
| Checked (2 independent checkers, own clones, finding text only) | 10                                                             |
| Held                                                            | 3 (F2, F4, F6)                                                 |
| Held in part                                                    | 5 (F1, F3, F5, F7, F8)                                         |
| Rejected                                                        | 2 (F0 does not hold: spec lags code; F9 already fixed in code) |
| Duplicates (evidence added to the existing record where new)    | 4 (F2; F3, F4, F8 with evidence)                               |
| Filed provisional                                               | 0 (bound reached)                                              |
| Filed / moved to open (confirmed by comparison)                 | 2 (F6, F7)                                                     |
| Specs changed                                                   | 2 commits (F0, F6)                                             |
| Plans filed                                                     | 1 (CKF-5 milestone line, in the F6 commit)                     |
| Waiting in the ledger                                           | 2 (F1, F5)                                                     |

Precision (held ÷ checked): **3/10 = 0.30**, or **8/10 = 0.80** if held-in-part counts. Only 2 of the 10 (F6, F7) were both new and filed.

Rejections:

- **F0** (CRITICAL): the close-order defect is fixed in code. `codetracer-trace-format-nim` `937ba4a` (2026-10-28, on agents and dev) makes `closeCtfs` call `publish()`, which writes data before the root entries and never rewrites the header. The library revisions that codetracer (`3e50ca3f`, `4fc50473`) and codetracer-native-recorder (`8eef47d7`) pin on agents contain it. The only older pin (`bc7c5d2`) arrives through reprobuild's own `ct-trace-format-src` input. Verdict: `does not hold` (spec lags code). The spec's open item was removed.
- **F9**: the hazards in `Legacy-CTFS-Format-Cleanup.md` findings 1–3 are fixed. The Rust pin contains `592fa42`, Nim `b891a0f` decodes funcs/types in the spec shape, and db-backend refuses `events.log` by name. The plan is stale, which is below the bar.

## Records and spec changes (codetracer-pm `latest`, hashes after the rebase)

| Commit     | What                                                                                                                                                                                                                                 | Gap record                                                                                                                                                                                                                           |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `945d0a04` | F6 filed `open`: `issues/2026-11-29-the-snapshot-lookup-binary-searches-geid-as-strictly-increasing-while-two-checkpoints-can-carry-the-same-geid.md` (comparison in Confirmation)                                                   | —                                                                                                                                                                                                                                    |
| `5362018b` | F7 filed `open`: `issues/2026-11-29-the-seek-based-reader-defines-a-step-id-as-a-source-line-index-while-steps-dat-numbers-every-exec-record.md` (comparison in Confirmation)                                                        | the record itself                                                                                                                                                                                                                    |
| `492f3223` | Second reading added to the F4 record (`2026-11-28-...range-containment...`), the F8 record (`2026-11-29-span-scoped-...`) and the F3 record (`2026-11-29-...design-restates...`)                                                    | —                                                                                                                                                                                                                                    |
| `f5cd2658` | **Spec (F0)**: `CTFS-Binary-Format.md` §2.15.6, the stale "library's close order" item removed and the next item renumbered                                                                                                          | None needed: the code already matches (`937ba4a` is in agents/dev and in the agents pins above)                                                                                                                                      |
| `1bf6d956` | **Spec (F6)**: §2.4 "Lookup", where id strictly increases and geid never decreases and can repeat; a search by geid returns the last periodic record with geid ≤ target. Closes the F6 record, following the repository's convention | `milestones/CTFS-Keyed-Families.milestones.org` CKF-5, new item under the readers ("The snapshot lookup by geid follows ... §2.4", with the equal-geid test). No `snap.rec` reader exists yet (`git grep` on native-recorder agents) |

Pending push to agents: none (no agent-harbor or platform change).

## Ledger (`ledger-waiting.json`)

- **F1** (corrected): a non-attached follower takes quiescence as finalization and stops polling, so it misses the tail of a recorder that pauses and resumes. The overlay-overwrite half holds only for cross-host, NFS or SMB writers. It needs a live follower test. Side finding: db-backend `FollowFileSource` still uses the `meta.dat` predicate, which CKF-6a already plans (milestone line 637).
- **F5** (corrected): call records become visible only at close. ctfs-container.md §6 Durability rule 4 accepts this, but it conflicts with Seek §1.3 requirements 4 and 6. This needs an owner decision on live call publication, then a live-reader test.

## Proposed amendments (not made; unsure of the right design)

- **F7**: change the Seek "Terminology" `StepId` row to the exec-record ordinal of `trace-events.md`. Make Step In / Next in §9.5 move to the next step record, and type §9.1's RR/MCR navigation by `TimeCoord`. Step In's behaviour across a ThreadSwitch or Raise is a product choice, so I left it to the owner.
- **F9**: correct `spec/Planned-Work/Legacy-CTFS-Format-Cleanup.md` findings 1–3 to the current state.
- **F3**: the remaining rewrite of Seek §2.1's diagrams is already the open record's work.

## What only a live run or an operator can settle

- F1 and F5 (ledger), and whether F5's live call context is wanted at all.
- F7 and F4 behavioural tests in db-backend (Step In across a non-step record; an innermost call under interleaved threads).
- Whether a record whose spec part is fixed should be closed in the spec commit, as I did for F6 following the repository's convention (friction note 4).

## Notes

- Code facts relayed from the checkers were verified with `git grep` on the operator's local refs (codetracer `origin/agents`, trace-format-nim, native-recorder). Those refs were not fetched, so they may lag their remotes.
- Scratch clones of the checkers were deleted by them. My clone stays at `~/spec-review-filing/r4ct13/work/codetracer-pm`.
