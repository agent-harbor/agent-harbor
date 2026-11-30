<!-- cspell:disable -->

# Filing report: batch rbx-b1 (reprobuild + reprobuild-specs)

> **Manager-only document. It names private paths. Do not paste it into any public tracker, commit message or document.**

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no spec edits; reasons below) · STAGE F DONE

## Placement (stage A)

- Every `spec/…`, `recipes/bootstrap/…` and `tools/reproos-demo/…` document is in **reprobuild-pm**, the old `reprobuild-specs` under its new name (private; mainline `latest`; direct push; no hooks in a fresh clone). `recipes/cache/*.md` is in **reprobuild** (public). Per `recording-issues.md` §"Which repo" and the precedent, reprobuild's tracker is also `reprobuild-pm/issues/`. So every record is in one private tracker. Nothing was written to reprobuild.
- Fresh blobless full-history clones were used: reprobuild-pm at `826d4ca2`, then `88753619` before filing, and reprobuild at `dev` `fc789981f` and `agents` `10d1a965f`. Push rights were checked with `gh api`: reprobuild-pm is private with push. A real push succeeded.
- Duplicates were searched by grep over `issues/` and `milestones/`, and by `git log --all --diff-filter=D -S<term> -- issues/` for each finding's key terms. One duplicate was found (below).
- The record format is the tracker's own: Markdown, header table, statuses `provisional` / `confirmed` from `Provisional-Issue-Lifecycle.md`. "Moved to open" below means `confirmed` there (friction note).

## Counts

|                                                                                    | Count                                                                                          |
| ---------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| Findings checked (two independent sub-agent checkers, own clones, claim text only) | 10                                                                                             |
| Held                                                                               | 7                                                                                              |
| Held in part                                                                       | 2 (distributed #4 ReachGoal; distributed #5 sentinel)                                          |
| Rejected                                                                           | 1 (distributed #2 Windows trust profile: already specified)                                    |
| Duplicates                                                                         | 1 (distributed #3 macOS lease → existing record, evidence added)                               |
| New records filed                                                                  | 3 (holding 7 findings)                                                                         |
| …filed and left `provisional`                                                      | 1 record / 1 finding (tenant scope)                                                            |
| …moved to open (`confirmed`) by a comparison                                       | 2 records / 6 findings (ReachGoal 1; dinit image 5)                                            |
| Held but not filed (below the bar)                                                 | 1 (sentinel; proposed correction below)                                                        |
| Specs changed                                                                      | 0                                                                                              |
| Plans filed                                                                        | 0                                                                                              |
| Waiting in the ledger                                                              | 0 (`ledger-waiting.json` empty; this batch added 1 unconfirmed record against the bound of 10) |
| **Precision** (held ÷ checked)                                                     | **7/10 = 0.70**; with held-in-part, 9/10 = 0.90; cleared the bar, 8/10                         |

Every checker verdict, the rejection included, is in `checks.json`.

## Records and commits (reprobuild-pm `latest`, pushed; tip after push `936dc46e`, which equals `git ls-remote`)

| Finding(s)                                               | Record (`issues/`)                                                                                                        | Status                                             | Commit     |
| -------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- | ---------- |
| dist #1 tenant authorization (CRITICAL → **Medium**)     | `2026-11-28-peer-cache-memo-queries-and-blob-fetches-carry-no-tenant-scope-so-a-shared-cache-serves-every-pinned-host.md` | provisional                                        | `8b607e09` |
| dist #4 ReachGoal recovery (HIGH → **Medium**, narrowed) | `2026-11-28-a-remote-goal-has-no-specified-retry-status-cancel-or-late-completion-rule-for-its-request-id.md`             | confirmed by search                                | `fcfbd3c7` |
| src #1–#5 dinit image (HIGH ×5 → **Low**)                | `2026-11-28-the-dinit-disk-image-contract-cannot-boot-or-start-its-services-as-written.md`                                | confirmed (awaiting decision)                      | `b83a1e97` |
| dist #3 macOS lease process tree (duplicate)             | `2026-11-12-macos-no-escape-teardown-cannot-be-built-with-the-specified-mechanism.md` (evidence added)                    | unchanged (provisional, blocked on owner decision) | `936dc46e` |

The five bootstrap findings are in one record because they share a document set, a severity and one owner decision. The record numbers them 1–5. Commit messages carry no attribution trailers.

## Rejections and narrowings (with reasons)

- **dist #2 (Windows trusted profile exposes daemon credentials): already specified.**
  - `Distributed-Execution-Threat-Model.md` TM-4 says "**Scope.** Single-owner fleets only", and "For a shared or multi-tenant pool, enrol with the `hardened` profile". The hardened macOS/Windows lease is "**refused** until a VM-grade boundary exists".
  - The key exposure is the recorded residual G37/G43, and its fix is an M2 deliverable.
- **dist #5 (in-flight sentinel has no failure contract): holds in part, below the bar, not filed.**
  - reprobuild `agents` code defines most of what the claim calls missing. `sentinel.nim` gives TTL expiry, on-disk claim records, auto-release on publish and expired-record sweeps. `sentinel_policy.nim` gives a 2×TTL waiter deadline that falls back to parallel. The A4 plan says the same.
  - What remains: the producer is a self-asserted header, `DELETE` releases any claim, there is no publish fencing, and the docs state none of the contract.
  - **Proposed correction** (public `recipes/cache/THREE-LAYER-TAXONOMY.md`, Layer 3 API): state the sentinel contract the code implements, and say that release is unauthenticated and advisory. Note that this file changed on `agents` today (`c1c9b872d`). Re-read it before editing.
- **Severities lowered by the checkers.**
  - dist #1 CRITICAL → Medium: it needs a shared pool.
  - dist #4 HIGH → Medium: leaf expiry is hardened-only, and a lease timeout exists.
  - src #1–#5 HIGH → Low: `ReproOS-MVP.milestones.org` §"Phase 4.5" says "systemd PID 1 (dinit retired)". R9/R10 shipped the systemd ISO. Only an "alternate dinit-or-busybox path" remains.

## Confirmation runs (stage D)

- **dinit image.** A grep script over `recipes/bootstrap/{vm-image,dinit,network-stack}` and `tools/reproos-demo` at `88753619`, plus upstream files fetched at the pinned tags:
  - Linux `v6.6` `block/early-lookup.c`: no `LABEL=` branch.
  - dinit `v0.22.0` `dinit-settings.h`: no `pre-start` setting. `load-service.h` throws "unknown setting".

  The commands and their output are in the record's Evidence section.

- **ReachGoal.** A grep of `Distributed-Execution.md` and the threat model. `requestId` appears only in the two schema lines, and the spec never mentions cancel, idempotence, dedup, reconnect, resume, fencing or retry (grep exit 1). The command and output are in the record.
- **Tenant scope.** Left provisional. The claim is that a receiver serves cross-tenant data, which needs a running receiver. The record carries the attack-test plan: Linux, hardened profile, two pinned hosts, three content-plane reads refused. It stays a private patch until fixed.
- No software was built or run on this host.

## Stage E: no spec edits, as proposed amendments

- **ReachGoal.** The ideal text would add a goal lifecycle keyed by (caller, `requestId`) and bound to an input digest: duplicate and reconnect semantics, a status read, a cancel message with acknowledgement, a requester-visible deadline, and fencing of abandoned attempts. I did not write it. It is a new protocol, M2 (pending) owns the RPC definition, and I am not confident enough to pick its shape. The record is the filed gap.
- **dinit image.** Repair (PARTUUID or initramfs, agetty, root remount, guest `repro`, a scripted host-key service plus `boot` dependencies) or retire the documents. That is an owner decision the record asks for, so no edit was made.
- **macOS lease guarantee** (`Distributed-Execution.md`, "No process the action started outlives a timed-out lease"). Its replacement depends on the existing record's open owner decision (options 1–4), so no edit was made.
- **Tenant scope.** Still provisional, so not eligible for an edit.

## What only a live run or an operator decision can settle

1. **Owner decision:** keep and repair the alternate dinit disk-image path, or retire its M7–M10 documents (dinit record, §"Decision needed").
2. **Owner decision** (existing record, 2026-11-12): the macOS teardown mechanism. It also settles the Distributed-Execution lease claim.
3. **Live run:** the tenant-scope attack test in reprobuild. Also whether the receiver code (`libs/repro_peer_cache`, memo store) scopes reads in some unspecified way; no checker read it.
4. **Live run:** the lease double-fork test on Linux with the stand-in `sandbox-exec`, sketched in the existing record.
5. **Design, with M2:** the ReachGoal recovery protocol. Then its behaviour test.
6. **Operator:** whether the local lifecycle should name a search or lint as confirmation for spec-only gaps (friction note).

## Friction

`friction-notes-rbx-b1.md` has seven entries:

- `open` versus the tracker's `confirmed`;
- the backlog bound, read per batch;
- no verdict for "superseded design";
- missing `Spec-Writing.md` and `Milestones-Files.md`;
- search-as-confirmation versus the local definition of `confirmed`;
- no lint for Markdown records;
- a checker's malformed first JSON.

## Cleanup

The checkers' clones and the upstream scratch were deleted after use, one path per call. The filing clone (`scratchpad/pm`, at `936dc46e`, clean) and `scratchpad/rb` remain in the session scratchpad. Nothing was written to any public repository.
