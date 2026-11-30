<!-- cspell:disable -->

<!-- cspell:disable -->

# r6rb5 report: reprobuild-specs (= reprobuild-pm), cluster cov-reprobuild-specs-spec-s1

> Manager-only. It names private repositories and paths.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Counts

|                                                                                                                                                                                 | n                                                                                                                 |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| Checked (one fresh checker per finding, two at a time, each in its own worktrees of reprobuild-pm `latest` `c90feac4`, runquota `agents` `6fcfed3`, reproos `agents` `531916a`) | 9 (`file_first` held 9, not 10; `deferred` was empty)                                                             |
| Held                                                                                                                                                                            | 2: F04, F09                                                                                                       |
| Held in part                                                                                                                                                                    | 2: F03, F06 (both below the bar, not filed)                                                                       |
| Rejected                                                                                                                                                                        | 5. Already specified, reviewer miss: F01, F02, F05, F08. Already specified, spec lags code: F07. Does not hold: 0 |
| Duplicates                                                                                                                                                                      | 0                                                                                                                 |
| Filed as provisional                                                                                                                                                            | 0                                                                                                                 |
| Moved to open (`confirmed` in this tracker's lifecycle)                                                                                                                         | 2: F04, F09, each demonstrated by a comparison over the documents before filing                                   |
| Specs changed                                                                                                                                                                   | 2 commits (F07; F05's stale label)                                                                                |
| Plans filed                                                                                                                                                                     | 0 milestone files; the two records carry the plans for their gaps                                                 |
| Waiting in the ledger                                                                                                                                                           | 0 (`ledger-waiting.json` is `[]`)                                                                                 |
| Precision                                                                                                                                                                       | held / checked = 2/9 = 0.22. (Held + held in part) / checked = 4/9 = 0.44                                         |

## Stage A: where things went

- All seven cited documents are in **reprobuild-pm** (private, ADMIN), the old `reprobuild-specs`. The bundle commit `8b2efd5c` is an ancestor of `latest`. Its tracker is its own `issues/` (AGENTS.md "Filing a defect"; precedent `filing-report-reprobuild.md`, r4rb5). Records use its Markdown header-table format. Nothing was written to a public repository (runquota and reproos are public and were only read).
- Clones under `work/` with `--filter=blob:none`, not shallow. Pushes: direct fast-forward to `latest`. There are no hooks in the clone, and no `--no-verify` was used. Nothing went to any `agents` branch.
- Bound: reprobuild-pm already held 222 `provisional` records (66 from campaign or deep-think reviews), so the bound of 10 was exceeded before the batch began. Both findings that held were demonstrated by comparison before filing, so neither counts against it (friction note).

## Per finding

| F                                             | Review sev. | Verdict                                                                                                                                                                                                                                                                                                                                                        | Outcome                                             | Commit                   |
| --------------------------------------------- | ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------- | ------------------------ |
| F01 Learned memory caps ignore H              | HIGH        | already specified: reviewer miss. Memory-Caps § The cap: "**The cap is independent of admission.** [...] admission over-reserves, and the cap still catches a regression." A learned M = 16 GiB makes admission charge at least 20 GiB, so the 4 GiB grant needs an understated client estimate. Using B − H would kill healthy runs                           | not filed                                           | —                        |
| F02 Explicit kill silently unenforced         | HIGH        | already specified: reviewer miss. § The switch: "the capability record says "memory cap not enforced: no cgroup root" and the launch goes on". The code prints it on stderr (`memoryCapNotEnforced`), and tests assert it. Refusing instead is a design preference against the `--cap` contract                                                                | not filed                                           | —                        |
| F03 Threat model omits grow-root              | HIGH        | holds in part (low gap). §4.3's privilege table already lists `reproos-grow-root`. §1.3 says outright it is "**not** reconciled". §6, §7, §9 and §12 lack it. The model is an unreviewed draft, and M2a D1/D3 plan the model and the confinement                                                                                                               | not filed (below the bar, planned)                  | —                        |
| F04 ROAM-AREQ6 credits undefined              | HIGH        | holds (medium gap). No `Serves:` line, acceptance bullet, ownership row or roaming milestone names it, and metacraft-pm has no credit contract. The live site advertises it (ROSW-M5)                                                                                                                                                                          | filed **confirmed**                                 | reprobuild-pm `8f633a63` |
| F05 macOS kill best-effort                    | HIGH        | already specified: reviewer miss. The OS survey and the comparison table say no mechanism enforces it. The capability record reports macOS kill as `degraded`. The default is an operator decision of 2026-11-29, and most of the requested adversarial tests exist (`t_memory_cap_macos.nim`). Side defect: § Design → macOS still said "`kill` (opt-in, Q6)" | not filed; stale label corrected                    | spec `0608bfd7`          |
| F06 Anywhere 4 MiB vs four signatures         | MEDIUM      | holds in part (low mistake). The arithmetic is right: four entries take ≥ 1,072 bytes against a 1,024-byte gap, giving 4,194,411 > 4,194,304. But §5.2 gives each record kind one signer role and "unexpected extra signatures refuse", so one signature (4,193,735) is the reachable worst case                                                               | not filed (below the bar); amendment proposed below | —                        |
| F07 Nix option table incomplete               | MEDIUM      | already specified: spec lags code. runquota `nix/host-config.nix` and `nix/tests/host-config-full.toml` already carry memoryCap, memoryCapFactor and socketOwner/Group/Mode. Windows keys are left out on purpose (§ Shape). DRY: the table restates keys owned by the per-key sections, and drifted                                                           | spec table updated                                  | spec `1bd1e155`          |
| F08 Hetzner IPv6 vs "DHCP on every interface" | MEDIUM      | already specified: reviewer miss. The same §7 bullet goes on: "IPv6 is per provider: static on Hetzner, absent on DO, opt-in on AWS."                                                                                                                                                                                                                          | not filed                                           | —                        |
| F09 Borrower registry and newlines            | MEDIUM      | holds (medium gap). In reprobuild `agents` `89a3b0f57`, `registerBorrower` appends the leaf unchecked, and `readBorrowers` uses `splitLines()` + `strip()` (side form: trailing spaces)                                                                                                                                                                        | filed **confirmed** (spec half)                     | reprobuild-pm `499ef476` |

Full checker answers, quotes and defeaters: `checks.json` (raw answers in `work/checks/F*.json`).

## Stage D

- F04 → `confirmed`. The record's §Confirmation holds a script over the spec and milestones, which exits 1 ("GAP: ROAM-AREQ6 is stated and nothing serves, tests, owns or plans it"). It awaits the owner: the contract must be designed, and ROAM-AREQ6 is an operator requirement an agent may not narrow.
- F09 → `confirmed` for the spec half. The search exits 1 ("GAP: line-delimited registry with no rule for a path containing a line break"). The behaviour half needs a reprobuild integration test (plan in the record, Linux and macOS). It was not run here.

## Stage E: spec commits and their gap records

| Commit                                                                                    | Change                                                                                                                                 | Gap record                                                                                                                                                                                                                                     |
| ----------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| reprobuild-pm `1bd1e155` `spec/RunQuota-Host-Configuration.md` § Writing it, option table | adds `.memoryCap`, `.memoryCapFactor`, `.socketOwner`, `.socketGroup`, `.socketMode`, and says the Windows class keys are not rendered | None needed: the code already matches. runquota `agents` `6fcfed3` `nix/host-config.nix` declares all five (`memoryCap =` l.236, `memoryCapFactor` l.253, `socketOwner/Group/Mode` l.288–298), and `nix/tests/host-config-full.toml` sets them |
| reprobuild-pm `0608bfd7` `spec/RunQuota-Memory-Caps.md` § Design → macOS                  | "`kill` (opt-in, Q6)" → "`kill` (Q6)"                                                                                                  | None needed: the code already matches. runquota `libs/runquota_core/src/runquota_core/memory_cap.nim` `defaultMemoryCapMode`: "`kill` on Linux and macOS, `off` on Windows"                                                                    |

No spec edit for F04 or F09 (see the proposed amendments). Their records are the plans for their gaps. Nothing was linted: `markdownlint-cli2` and `lychee` were not run.

## Proposed amendments (not made)

1. **F09, Shared-Clone-Pool-Integrity §3.2.** A leaf path containing LF or CR is never registered. The refusal counts as a failed registry write, the pool goes back to `never`, and `repro health` names the leaf. The alternative is a NUL-delimited or escaped registry. This is the owner's choice because it decides whether such a checkout may borrow at all. It is in the record's §Expected.
2. **F04, Roaming-Profiles.** Name the spec that owns the contribution-credit contract in §Contract ownership, and add the four acceptance bullets (forged, replayed, duplicate, partly verified: no credit). This needs the owner's design.
3. **F06, Anywhere-Preflight §5.1.** Bound `signatures` by the reachable signer count (one per record kind under §5.2), or state that the 1,024-byte margin covers at most two entries. I was not sure a future multi-signer profile is excluded.
4. **F03, Cloud-Image-Threat-Model.** Analyse `reproos-grow-root` in §6, §7, §9 and §12 and in §4.3's confinement sentence, then drop the "not reconciled" status sentence of §1.3 and its two §13 echoes. This is real security analysis (M2a D1), not an edit.
5. **F07, DRY.** The option table restates keys the per-key sections own. It could be replaced by the naming rule (camelCase under the table name; `[machine]` keys directly under `hostConfig`; `[reservation.<class>]` → `reservations.<class>`; the Windows class keys are not rendered). The reader mixes `snake_case` and kebab keys, so I kept the table.

## Only a live run or an operator decision can settle

- F04: the contribution-credit contract and its owner, or the operator's choice to defer ROAM-AREQ6.
- F09: the encoding rule (refuse versus another separator), and the reprobuild integration test of the record's plan.
- F02 and F05: whether the operator wants refusal instead of warn-and-continue for an explicit `kill`, and an advisory default on macOS. Both would reverse recorded decisions.

## Commits

- reprobuild-pm `latest`: `8f633a63` (F04 record), `499ef476` (F09 record), `1bd1e155` (F07 spec), `0608bfd7` (F05 side spec). The remote tip after the push was `0608bfd7`, checked with `git ls-remote`.

## Disclosure

- I read reprobuild `agents` `89a3b0f57` from the local pool cache (`~/.cache/reprobuild/clones/.../reprobuild.git`) with `git show`/`git grep`. The remote `agents` was at `8b0e48da`. I read metacraft-pm `ce5eb2d9` in the operator's `~/m/metacraft-pm` with `git grep`. Both reads changed nothing.
- I stopped a `git log -G` history search after it ran over two minutes in the blob:none clone, and searched the names of deleted records instead.
