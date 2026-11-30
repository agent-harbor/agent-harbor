<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch rbx-b5 (reprobuild + reprobuild-specs, cluster `reproos-image-installer-and-config`)

> Manager-only document. It names private paths. Do not paste it into any public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE

## Placement (stage A)

- Every cited document belongs to the private tracker `metacraft-labs/reprobuild-pm` (branch `latest`, direct push; viewer permission ADMIN). That includes the reprobuild-owned `docs/reproos-config-dsl.md` and `recipes/*/README.md`. `reprobuild-pm/AGENTS.md` sends issues about `reprobuild` (public, no `issues/`) and `reproos` here, as `precedent/filing-report-reprobuild.md` did. Nothing was written to the public `reprobuild`. Its fresh clone was used read-only, plus one scratch worktree for the finding 9 probe, now removed.
- Fresh `--filter=blob:none` clones: reprobuild-pm `latest` `f263a7e8` when I started; reprobuild `dev` `fc789981f`, `agents` `44e0edae0` → `b09bd2706`. The four reprobuild-pm specs were unchanged since the bundle (`c40c09c3`) when checked. Afterwards another batch changed PRD §7.2–§7.3 in `83545b24` (see duplicates).
- Duplicate search: open `issues/` by grep, deleted names (`git log --diff-filter=D`), and deleted contents by `git log -G` in the full local checkout `~/m/reprobuild-pm` (the blob:none pickaxe was too slow; friction note). Milestones searched for plans covering the work.

## Counts

|                                                     | n                                                                                                              |
| --------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| Findings checked (`file_first`)                     | 10                                                                                                             |
| Held                                                | 5 (4, 5, 7, 8, 9; 7 is a duplicate)                                                                            |
| Held in part                                        | 4 (1, 2, 3, 10)                                                                                                |
| Rejected                                            | 1 (6)                                                                                                          |
| Duplicates                                          | 2 (7 of an existing record found before filing; 2 of a record a parallel batch filed during this run)          |
| Filed as provisional                                | 4 that remain: 1, 4, and the gap record for 8; 2 was filed and then merged as a duplicate                      |
| Moved to open (`confirmed`, the tracker's spelling) | 4 at filing: 3, 5, 8 (document comparison or search), 9 (measured). 8's record was then closed by its spec fix |
| Specs changed                                       | 2 commits (findings 3 and 8)                                                                                   |
| Gap records filed                                   | 1 issue (finding 8's implementation gap). No milestones plan                                                   |
| Waiting in the ledger                               | 0 (`ledger-waiting.json` is empty; the bound of 10 was not reached)                                            |
| Deferred, untouched                                 | 17                                                                                                             |

**Precision** (held / checked): 5/10 = **0.5**. Counting held-in-part as well: 9/10 = **0.9**. Only finding 6 was rejected outright. Finding 10 held in part but fell below the bar and was not filed.

## Verdicts and reasons (full text in `checks.json`)

1. **Holds in part.** No check before `repro disk apply` that the configuration resolves or that its closure is available. Wrong part: the installer does not "discover the problem after erasing". `install-root` copies the live root, so the install succeeds with a system nobody asked for. Lowered from High to Medium.
2. **Holds in part.** The wipe is bound to a kernel device name, and the review screens §7.3 names as the gate do not show the disk plan. The RAID-member trigger does not hold: `--device` is single-disk and RAID has no installer UI. **Duplicate** of the ros-b1 record filed 25 minutes before mine, which also amended the PRD (`83545b24`). My evidence was merged there and my record deleted.
3. **Holds in part.** Principle 5 promises an ext4 → btrfs change by re-apply, and no operation does it. Configuration-Architecture §6.2 tied disko to `repro infra apply`. The documents do not literally conflate the two operations.
4. **Holds.** The installed system is an rsync of the live root, and `system.nim` is written beside it unevaluated.
5. **Holds.** `/etc/repro/system.nim` (Configuration-Architecture) versus `/etc/reproos/configuration.nim` (reprobuild docs and `reproos-rebuild`), with no precedence. My search narrowed it: Add-On-Mode §13 decision 9 already settles the state directories.
6. **Rejected (already specified).** Configuration-Architecture §2.3 says in bold: "This section is PARSED AND INERT today, and a rule written here is not enforced". §5.1 says the same, and plan Activity-Module-DSL AM3 tracks it. The desktop and attestation constraints of the trigger have hand-written validators.
7. **Holds; duplicate** of `issues/2026-11-16-the-installer-discards-its-hardware-probe-and-skips-steps-the-prd-install-sequence-lists.md`. The PRD itself states all three failures and links that record. Evidence added (`7917769d`).
8. **Holds.** No spec says how the installed initramfs opens LUKS, LVM or mdadm stacks. This affects the Tier-1 layouts, not only the Tier-2 example.
9. **Holds, and measured.** A boot-prev fallback boot runs `reproos-rebuild confirm`, which promotes the staged (failed) generation.
10. **Holds in part, below the bar.** Confirmation keys on `multi-user.target`, but milestone B3 chose that deliberately, and GRUB plus `reproos-rebuild rollback` remain available. The image README's "Boot smoke" is a build-time harness, not part of confirmation. Not filed.

## Commits (all reprobuild-pm `latest`; tip `ba24dbfd`, `git ls-remote` equals local HEAD)

| Finding | Record (under `issues/`)                                                                                                                                                                                                | Commit(s)                                            | Status now                |
| ------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- | ------------------------- |
| 1       | `2026-11-29-the-installer-erases-the-target-disk-before-anything-checks-that-the-requested-configuration-resolves.md`                                                                                                   | `33c67596`; re-quoted after `83545b24` in `a40c84cc` | provisional               |
| 2       | (deleted) merged into ros-b1's `2026-11-29-the-installer-wipes-the-disk-named-by-a-kernel-device-name-chosen-earlier-without-checking-it-is-still-that-disk.md`                                                         | `38329378`, closed `9c389b9c`                        | duplicate                 |
| 3       | `2026-11-29-the-installer-prd-promises-a-filesystem-change-by-re-applying-system-nim-and-no-specified-operation-can-make-it.md`                                                                                         | `9661f855`; spec + record `cdf5c5a5`                 | confirmed, owner question |
| 4       | `2026-11-29-the-installed-system-is-a-copy-of-the-live-root-not-the-generation-its-system-nim-declares.md`                                                                                                              | `67fd927c`                                           | provisional               |
| 5       | `2026-11-29-a-reproos-host-has-two-incompatible-system-configuration-files-and-no-document-says-which-governs.md`                                                                                                       | `094fb8d6`                                           | confirmed, owner question |
| 7       | addendum to `2026-11-16-the-installer-discards-its-hardware-probe-…`                                                                                                                                                    | `7917769d`                                           | duplicate                 |
| 8       | `2026-11-29-no-spec-says-how-the-installed-initramfs-…` filed `a8f80a1b`, closed by the spec fix; gap `2026-11-29-the-installed-initramfs-is-the-live-medium-s-not-one-built-from-the-layout-s-boot-activation-plan.md` | `a8f80a1b`, `ba24dbfd`                               | gap provisional           |
| 9       | `2026-11-29-a-fallback-boot-to-the-previous-generation-confirms-the-generation-that-failed.md`                                                                                                                          | `e5c5f2db`; Related link `a40c84cc`                  | confirmed (measured)      |

Spec changes:

- `cdf5c5a5` `spec(config-arch)`: §6.2 item 3. The disko configuration is realised by `repro disk apply` once, at install time, and `repro infra apply` never partitions or formats.
- `ba24dbfd` `spec(disko)`: new §5.4 "Boot-time activation", marked _Proposed design, not implemented_. The layout is lowered to a boot activation plan, the initramfs is built from it, and a layout is offered only after the §6.5 cold-boot test passes. PRD §6.2 row points there.

Neither change carries history or mentions the review. Neither marks anything Approved.

## Measurement (finding 9)

`nim c --hints:off --warnings:off apps/reproos-rebuild/reproos_rebuild.nim` at reprobuild `agents` `b09bd2706` (host Nim 2.2.4, outside the dev shell; optional siblings absent). The probe used the B3 harness: apply + confirm generation 1, apply generation 2 (staged), then `reproos-rebuild confirm` as the generation-1 fallback boot would run it. It printed `confirmed generation 2`, and `current` moved to generation 2. The GRUB fallback itself was simulated, not booted. The full output is in the record. No test was committed to reprobuild: the regression test needs the fix's interface (how `confirm` learns the booted generation).

## Proposed amendments I did not make

- **PRD §1.2 principle 5** (finding 3). The principles derive from the owner's M9.R.17d directive, so the decision belongs to the owner: drop the filesystem from the example, or specify a layout migration. The record asks this.
- **Finding 5**: which configuration file governs. The record proposes `/etc/repro/system.nim`, with `reproos-rebuild` either retired or made to read it.
- **PRD §7.3**: still says destructive operations are "gated by the user reviewing the plan in screens 8 + 9" after `83545b24` moved the binding acknowledgement to screen 4. Noted in the ros-b1 record, not edited, because that batch owns the amendment in flight.
- **Finding 10**, below the bar, as a correction list for reprobuild `recipes/reproos-systemd-units/README.md`: say that `multi-user.target` is the confirmation criterion by design (milestone B3), and that a graphical-session failure is recovered by choosing the previous generation in GRUB or by `reproos-rebuild rollback`.
- **Finding 9's README** (public reprobuild, `agents`): its failure narrative ("the next reboot loads the GRUB `boot-prev` entry") should say that a fallback boot must not confirm. Not edited: milestone B2 already states the contract, and the change goes with the code fix through reprobuild's own gate.

## Only a live run or an operator can settle

- Findings 1, 4 and 8-gap need installer or VM runs (QEMU disk swap, an imported configuration with the network down, a LUKS cold boot). The plans are in each record's Confirmation.
- Finding 9 on a real GRUB fallback boot (closed plan's Phase D harness).
- Owner decisions: finding 3 (principle 5) and finding 5 (governing configuration file).
- Who owns the installer: reproos or reprobuild. Both carry `apps/reproos-installer/src/installer_state.cpp`.

## Notes

- Lint on every changed file: markdownlint-cli2 0, typos 0, lychee clean for in-repo links. The 4 errors are existing links into the sibling `metacraft-pm`, which the repo's `lint-links` excludes. `ah lint` does not apply (Markdown tracker). `lint-plan` and `check-nim-snippets` were not run.
- Pushes: three pushes. The first rebased over 26 new upstream commits; nothing refused them, and the fresh clone had no managed hooks.
- No attribution trailers. Two checkers (general-purpose sub-agents), each in its own fresh clone, given only the claim text. Their scratch clones and the worktree have been removed. The main scratch clone remains under the session scratchpad.
- Friction notes: 6 entries in `friction-notes-rbx-b5.md`.
