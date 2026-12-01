<!-- cspell:disable -->

# Batch r4ct1 report: codetracer-specs (now `codetracer-pm`)

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Preflight (A)

- Every document named belongs to `metacraft-labs/codetracer-pm`, which is `codetracer-specs` renamed on 2026-10-02 (`repos/codetracer-pm.toml`, `previously`). The repository is private and I have admin access. Its mainline is `latest`, pushed to directly (README "Branch and landing model"). Records go in its own `issues/` folder as `.md` files with a header table (the house format of metacraft `policies/recording-issues.md`), so `ah lint` does not apply.
- I made a fresh clone with full history (`--filter=blob:none`, 12,952 commits). No hooks are installed. Every push was a plain fast-forward and nothing was bypassed.
- Duplicate search covered live `issues/` (grep over about 20 terms per finding) and the deleted-record names (`git log --diff-filter=D`, 1,444 paths). It found one duplicate (finding 3).
- **The provisional bound was already reached when this batch started:** the tracker held 10 `provisional` records, most filed by an earlier batch today. No new provisional record was filed.

## Verdicts (B)

There were 10 `file_first` entries. Finding 5 is an empty heading (a parse artifact), so 9 findings were checked. 8 went to two independent checkers, 4 each, each in its own clone. Finding 3 was settled by its existing record.

| #   | Finding                                                | Verdict                                        | Outcome                                                                                                                                                          |
| --- | ------------------------------------------------------ | ---------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0   | D58 suggested UI actions run before the server decides | does not hold                                  | Agent Harbor's broker spec makes the operator's click the consent; D58 is a provisional prototype decision and already records that no answer route exists       |
| 1   | Hosted allocation: §3.1a against §3.5                  | does not hold                                  | §3.5 is marked proposed, is limited to the new path, and the WD-SYNC0–2 plan items gate it separately                                                            |
| 2   | Engine and corpus schema versions are disjoint         | already fixed or specified: **spec lags code** | Superseded by the owner decision of 2026-10-07 (CRR-4) and the joint re-pin of 2026-10-28; `Recording-Readers.md` §2–3 is stale. Proposed amendment only (below) |
| 3   | Rename may overwrite                                   | holds (**duplicate**)                          | Already filed today and `open (awaiting decision)`; evidence note added (`32edf417`)                                                                             |
| 4   | MCR JIT Strategy A can reach host mappings             | holds in part, below the bar                   | Mostly **already specified: reviewer miss** (§6 names the hazard and requires a centralized allocation manager; §8 lists it as an open question)                 |
| 5   | "Critical implementation and acceptance gaps"          | not a finding                                  | Empty heading; its sub-findings are in `deferred`                                                                                                                |
| 6   | `auto_approve_actions` has no trust model              | holds in part, below the bar                   | Auto-approval is opt-in with an empty default and is gated by role. The residual is that `open-url` has no constraint on its argument or destination             |
| 7   | Lease overlap bound G−D is wrong                       | does not hold                                  | The offline grace window runs from the first failed heartbeat, which gives exactly G−D plus one heartbeat                                                        |
| 8   | Brotli objects against raw-offset `Range` reads        | holds in part                                  | A contradiction inside `Trace-Artifacts.md`; filed, demonstrated, spec fixed, record closed                                                                      |
| 9   | Tabs keep a renamed or deleted file's old path         | holds                                          | Design kind, medium. Needs a run to demonstrate, and the bound is full, so it went to `ledger-waiting.json`                                                      |

**Counts:**

- Checked: 9.
- Held: 2 (3, 9). Held in part: 3 (4, 6, 8). Rejected: 4 (0, 1, 7, and 2 as already fixed).
- Duplicates: 1 (3).
- Filed as provisional: 0, because the bound was full.
- Filed and moved to `open`: 1 (finding 8, filed `open` directly after its comparison ran).
- Specs changed: 1. Plans filed: 0.
- Waiting in the ledger: 1 (finding 9).

**Precision:** counting held only, 2/9 = 0.22. Counting held plus held in part, 5/9 = 0.56. Only 3/9 (0.33) cleared the bar (3, 8, 9).

## Records and spec changes (C, D, E), all on `codetracer-pm` `latest`

| Commit     | What                                                                                                                                                                                                                                                                                                       |
| ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ae9ad954` | Filed `issues/2026-11-29-trace-artifacts-lets-a-container-be-stored-brotli-encoded-and-makes-ranged-reads-of-it-the-normative-browser-path.md` with status `open`. The `git grep` comparison and its output are in its Evidence section                                                                    |
| `0ac2ccb2` | `spec(blocktracer)`: `Trace-Artifacts.md` §5.1 now says an object carrying `container.encoding` is fetched whole through `InMemoryBlockSource`, and only identity-stored containers are read by range. §3 Layout, the §4 example comment and the source table point to that rule. Status stays `☐ Planned` |
| `961c7952` | Closed (deleted) the finding 8 record. The close was meant to be part of `0ac2ccb2`; see the friction note                                                                                                                                                                                                 |
| `32edf417` | Evidence note added to the existing Rename record (finding 3)                                                                                                                                                                                                                                              |

**Gap record for `0ac2ccb2`:** none is needed, because the code already matches the new text. blocktracer `origin/agents` `c120e4ef`: `client/src/static_export.nim` has `PublishedEncoding* = ceBrotli`, and `client/hydrate/engine_transport.nim` ("Why not range requests") fetches the container whole. The ranged browser path for large identity containers stays the existing planned work: `CTFS-Lazy-Seekable-Coverage.milestones.org` M7 (HttpRangeSource, `partially_completed`), plus the window-planning note at CTFS-Compact-Profile CCP-6 finding 7.1.

**Checks:** `just check-crosslinks` passes. `just check-citations` exits 1 both at the base (`origin/latest`, run in a separate worktree) and with the change, with identical output, so the change adds no new failure. `typos` on the file (via `nix shell nixpkgs#typos`) exits 0. `just check-spelling` itself could not run because `typos` is not on PATH.

## Proposed amendments (not made)

- **Finding 2, `spec/BlockTracer/Recording-Readers.md` §2–§3:** describe the current pair, the schema-7 engine `be148ba3…` reading `meta.dat` [7] with the regenerated corpus, and the engine-pin.txt and `engine-opens.mjs` gate. Move the September 2026 measurements to `Measurements/`. Not made: the file is a measurement log throughout, and I am not confident about the current pin state.
- **Finding 4, `MCR-JIT-Memory-Barriers.md` §8:** name the host mappings that are not emulator allocations (the binary image, loader, libraries, thread stacks) in the existing open question. This is below the bar.
- **Finding 6, P2c study D58 (and the broker spec §7):** auto-approval of `open-url` has no constraint on its argument or destination. This is below the bar while the surface is prototype-only.

## Settled only by a live run or an operator decision

- Finding 9 needs a run, for example: rename a file that has an open tab, edit the tab, save, and see the old path recreated. It is filed when a provisional place frees.
- Finding 3 waits on the owner's answer to its `## Decision needed`.
- The operator decides whether a measurement log such as `Recording-Readers.md` belongs under `spec/`.
- The manager should count the bound of 10 provisional records across all batches that file into `codetracer-pm`.

Files in this directory: `checks.json`, `ledger-waiting.json` and `friction-notes-r4ct1.md` (7 entries).
