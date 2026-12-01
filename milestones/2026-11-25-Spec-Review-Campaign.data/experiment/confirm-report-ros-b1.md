<!-- cspell:disable -->

<!-- cspell:disable -->

# Filing report: batch ros-b1 (reproos, cluster `reproos-product-docs`)

> **Manager-only document. It names private paths (reprobuild-pm). Do not paste it into any public tracker, commit message or document.**

Date: 2026-11-29. STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE · STAGE F DONE.

## Placement (stage A)

- All the cited documents are in **reproos** (`github.com/metacraft-labs/reproos`). It is **public**: an `ls-remote` with no credentials succeeds. Mainline is `dev` @ `add7d42`, the bundle's snapshot commit, so the material is unchanged since the review. `agents` @ `531916a` is 38 commits ahead. Of the cited files, only `AGENTS.md` differs there (+24/−5, a new opt-in verity layer). reproos has no `issues/` directory.
- Tracker: **reprobuild-pm `issues/`**, which is private (`ls-remote` with no credentials is refused). Its `AGENTS.md` table lists `reproos` and says "Our own software, including every repository in the table above, goes in `issues/` here". This is the same placement as precedent `filing-report-reprobuild.md`. Mainline is `latest`, with a direct fast-forward push. No hook in the fresh clone; no `--no-verify`; no trailers.
- Record format: the tracker's own (Markdown, header table, `Provisional-Issue-Lifecycle.md` §3). Its demonstrated status is **`confirmed`**, not `open` (friction note).
- Clones: full history, `--filter=blob:none`; `is-shallow-repository` printed `false`. Nothing was written to reproos and nothing was pushed there. No private specification is quoted in any public place.

## Counts

|                                                             | n                                                                                                                                       |
| ----------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| Findings checked (`file_first`)                             | 10                                                                                                                                      |
| holds                                                       | 3 (F1, F3, F6)                                                                                                                          |
| holds in part                                               | 4 (F2, F7 filed; F4, F10 below the bar)                                                                                                 |
| does not hold / already fixed or specified                  | 3 (F5, F8, F9)                                                                                                                          |
| duplicates of an existing record                            | 1 (F9, of `2026-11-16-tpm-sealing-and-verification-code-use-pcr-11-alone.md`; F5 and F8 are already in a spec or plan, not in an issue) |
| filed as provisional                                        | 0                                                                                                                                       |
| filed, then demonstrated and moved to `confirmed` (stage D) | 5 (F1, F2, F3, F6, F7)                                                                                                                  |
| specs changed                                               | 1 (F6)                                                                                                                                  |
| plans filed                                                 | 0 (F6's gap is carried by its own record, re-pointed at the amended spec)                                                               |
| waiting in the ledger (`ledger-waiting.json`)               | 0 (the bound of 10 was not reached)                                                                                                     |
| deferred, not handled (`candidates.json` `deferred`)        | 6                                                                                                                                       |

**Precision** = held (holds + holds in part) / checked = **7/10 = 0.70**. Counting only full holds it is 3/10. Counting only what cleared the bar and was filed it is 5/10. Every finding that held was corrected by its checker: all 7 severities were lowered from HIGH, to Medium or Low.

## Records and commits (all reprobuild-pm `latest`, pushed; tip after the last push `5d6290e3`, equal to `git ls-remote`)

| F   | Record (`issues/`)                                                                                                                                             | Kind, severity                    | Status                                                                                                                | Commit                         |
| --- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------- | --------------------------------------------------------------------------------------------------------------------- | ------------------------------ |
| 1   | `2026-11-29-the-incus-image-generation-is-the-hash-of-the-configuration-alone-so-a-rebuild-with-updated-packages-cannot-be-published.md`                       | DESIGN, Medium                    | confirmed: code search, plus `python3 tests/test_incus_publication.py` PASS asserting "immutable generation conflict" | `dcc4969d`                     |
| 2   | `2026-11-29-an-attested-generation-switch-has-no-specified-crash-safe-order-and-no-fallback-from-a-candidate-that-fails-to-boot.md`                            | GAP, Medium                       | confirmed: absence search over the docs and the stager (exit 1); behaviour test not written                           | `b2a4fa0b`                     |
| 3   | `2026-11-29-attested-generation-rollback-keeps-the-shared-var-a-newer-generation-migrated-and-nothing-says-whether-the-older-one-can-read-it.md`               | GAP, Medium                       | confirmed: absence search (exit 1); behaviour test not written                                                        | `78f683e3`                     |
| 6   | `2026-11-29-the-installer-wipes-the-disk-named-by-a-kernel-device-name-chosen-earlier-without-checking-it-is-still-that-disk.md`                               | DIVERGENCE (filed as GAP), Medium | confirmed: comparison of the PRD, the Anywhere contract and the installer code; wrong-disk wipe not provoked          | `5c562d90`, updated `5d6290e3` |
| 7   | `2026-11-29-no-mandatory-release-qualification-target-runs-the-opt-in-boot-attestation-and-byte-reproducibility-layers-before-a-reproos-image-is-published.md` | GAP, Medium                       | confirmed: absence search (exit 1); consequence not run                                                               | `4ad7beea`                     |

Spec change: **`83545b24`** `spec(installer): bind the wipe acknowledgement to a stable disk identity`, `spec/ReproOS-Installer-PRD.md` §7.2 steps 5 and 8, and a new paragraph in §7.3. It describes the target design only and reuses the Anywhere safety contract's identity and refusal rules. The PRD's status line is unchanged (it says "Prototype … Draft design", never Approved). Not linted: markdownlint and lychee are not installed here.

## Not filed (with reasons)

- **F4** (first-boot identity on the attested root). It holds in part, below the bar. The project already says so: it is the `unbuildableReason` for which `uefi-attested` is refused at plan time (`repro/disk_layouts.nim`), and it is recorded in `spec/ReproOS-Image-Recipe.md` and in milestones Attestation-Execution B5.5 and Remote-Attestation M0. The trigger cannot reach a built image.
- **F5** (enrollment marker not bound to identity). Already specified: `spec/ReproOS-Cloud-Image-Threat-Model.md` KG-11 / T-11 / C14, with owners M1 and M2. The code writes the marker last and retries partial runs, and `identity.json` binds the machine-id and the host-key fingerprint. The cited `docs/image-metadata.md` is an inode-policy document.
- **F8** (only `PATH` replaced). Already specified: `spec/Edge-Derived-Identities.md` §3.4 item 5 requires a closed environment, and Campaign-Completion M17 has it built behind the `REPRO_PORTABLE_CACHE=1` opt-in (`t_hermetic_action_env`). reproos `AGENTS.md` claims hermeticity for `PATH` only.
- **F9** (PCR 11 alone). Already specified: Remote-Attestation §4.3 ("**PCR 11 on its own is not sufficient.**"), §4.4 (v2 schema) and §9.1. The planned test `t_loader_cmdline_override_rejected` is the review's own trigger. The implementation gap is the existing record `2026-11-16-tpm-sealing-…-pcr-11-alone.md`. I added no evidence to it: the check brought nothing that record lacks.
- **F10** (missing measurement relaxes the guard). Holds in part, below the bar. The refusal keys on a `--attested` flag the caller passes, not on observed TPM state, so the trigger has no mechanism. The only caller in use passes the flag. It goes on the corrections list.

## Proposed amendments (not made: each is a design choice for the owner)

1. **F1**, reproos `recipes/reproos-container/README.md` §"Build Outputs" and §"Signed Publication": the publication identity becomes the digest of a versioned image manifest (configuration digest, lock or rootfs digest, architecture, realization type). The configuration digest stays a queryable property. The owner may instead intend "one configuration, one image forever", which would be a wont-fix with the limit recorded.
2. **F2**, `spec/ReproOS-Remote-Attestation.md` §4.5: a `prepared → pending-boot → confirmed` transaction, with write-and-rename publication, a boot-attempt limit and power-loss outcomes. It should be specified together with the re-seal transaction of `2026-11-29-a-generation-update-on-an-attested-image-has-no-specified-re-seal-step-…` (batch rb-b8).
3. **F3**, the same §4.5: adopt Remix-Protocol's rollback floor and migration journal for system generations. This also answers that document's open owner question.
4. **F7**, reproos `AGENTS.md`: name a mandatory `release-qualification` target, bind its evidence to the artifact digests, and stop calling `repro test` "complete". This is not edited, because `AGENTS.md` describes targets that exist and the target does not.

## Corrections below the bar (one list per document)

- reproos `AGENTS.md`: "an unsigned UKI is fully attestable on the TPM tier" overstates (F9; point to Remote-Attestation §4.3). "the same write into the same slot is accepted when nothing is measured" reads as observed state, but it is the `--attested` flag (F10). "`repro build` replaces only `PATH` … a developer shell's `CC=gcc` reaches the action" may be stale against `Hermetic-Builds-And-Path-Independence.md` §"Build-tool selection variables" (F8). The history sentence "an earlier note in this repository's history suggested retrying on a quieter host, and that advice was wrong" breaks the spec-writing rule.
- reproos `repro/generations.nim`, module doc: "Writing the two images onto those volumes is block-device work the image driver does not do yet" is stale. Phase 6b `write-verity-carriers.sh` now does it at build time (F2).
- reprobuild-pm `spec/ReproOS-Installer-PRD.md` §7.2 step 8 carries history ("amended 2026-11-16, when this list ran …") and a dated implementation-status block. Pre-existing; left alone.

## What only a live run or an operator decision can settle

- Behaviour tests for all five records, each described in its §"Confirmation". The OVMF generation gate with fault injection and a failed candidate (F2). An A/B migration rollback (F3). Two real `incus-image` builds with different locks (F1). A QEMU installer hot-swap and USB live-medium test (F6). A broken carrier path under `repro test` (F7). None was run: each needs image builds or VM boots.
- Owner decisions: the F1 identity model; the F2/F3 transaction design; whether demonstrated-by-search gap records should read `confirmed` (as filed) or `provisional (awaiting decision)` (friction note); one status spelling in reprobuild-pm, which today holds both `open` and `confirmed`.
- The six deferred findings (signed-index freshness, installer boot-capability matrix, staged-generation verification, duplicate PARTUUIDs, `vm-install` commit, administrator toggle) were not checked.

## Process

- Checkers: 10 fresh general-purpose sub-agents, one per finding and at most two at a time. Each read only its own task file (the finding's Problem, Trigger and Fix) and its own working copy (reproos `dev` plus `agents`, and reprobuild-pm `latest`). None saw the answers or another finding. The files-opened lists show that none read the ledger or other results. Each used 8–19 tool calls, about 47k–84k tokens and 1–2 minutes.
- Duplicate search: open records by content, and the names of all 1871 deleted records (`git log --no-renames --diff-filter=D --name-only`). I did not pickaxe-search the contents of deleted records, because that stalls in a blob:none clone (friction note).
- Friction notes: `friction-notes-ros-b1.md` (7 entries). Ledger: `ledger.md`. Verdicts: `checks.json`.
