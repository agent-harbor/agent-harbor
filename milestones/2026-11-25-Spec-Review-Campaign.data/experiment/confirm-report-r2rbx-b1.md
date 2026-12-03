<!-- cspell:disable -->

# Filing report, batch r2rbx-b1 (reprobuild + reprobuild-specs), 2026-11-29

> Manager-only. It names private paths. Do not paste it into a public tracker.

STAGE A DONE · STAGE B DONE · STAGE C DONE · STAGE D DONE · STAGE E DONE (no edit) · STAGE F DONE

## Preflight

- **Where the documents live.** Every cited `spec/…` and `recipes/bootstrap/…` document is in **reprobuild-pm** (private; formerly named reprobuild-specs; mainline `latest`). `apps/reprobuild-sandbox-launcher/MANIFEST-FORMAT.md` and `docs/windows-system-resources-status.md` are in **reprobuild** (public; `dev`, agents land on `agents`).
- **Where the records go.** Following the precedent (`filing-report-reprobuild.md`): reprobuild has no `issues/`, so all records go in **reprobuild-pm `issues/`**, which is private. Nothing was written to reprobuild.
- **Access.** Admin access to both repositories (`gh repo view`). Fresh `--filter=blob:none` clones with full history. reprobuild-pm was at `c4688376` when cloned and at `70e63946` before the push. reprobuild `dev` is at `fc789981f` and `agents` at `54c7afeab`.
- **Drift since the review.** Every cited document is byte-identical between the bundle commits (pm `f263a7e8`, reprobuild `fc789981f`) and these heads. `git diff --stat` printed nothing for each, and reprobuild `dev..agents` is also empty for both reprobuild documents.
- **Duplicate search.** I grepped the open records under `issues/` for each finding's key terms, and the names of all 1876 deleted records (`git log --no-renames --diff-filter=D --name-only`). **9 of the 10 findings are already records.** Batches rbx-b1 and rbx-b2 filed or extended five of them from the same three clusters within the last two days.

## Counts

|                                           |                                                                                         |
| ----------------------------------------- | --------------------------------------------------------------------------------------- |
| Checked                                   | 10 (all of `file_first`)                                                                |
| Holds                                     | 6 (F01, F03, F04, F06, F08, F10)                                                        |
| Holds in part                             | 4 (F02, F05, F07, F09)                                                                  |
| Rejected                                  | 0                                                                                       |
| Duplicates                                | 9 (F01–F06, F08–F10); evidence was added to 3 of those records                          |
| New defect merged into an existing record | 1 (F07, defect 6 of the dinit record, which waits on the same owner decision)           |
| Filed as provisional                      | 0                                                                                       |
| Moved to open                             | 0 (the one record extended by a comparison was already `confirmed (awaiting decision)`) |
| Specs changed                             | 0                                                                                       |
| Plans filed                               | 0                                                                                       |
| Waiting in the ledger                     | 0 (`ledger-waiting.json` is `[]`)                                                       |

**Precision** = (holds + holds in part) / checked = **10/10 = 1.00**. Counting full holds only, it is 6/10. Counting only what the tracker did not already hold, it is 1/10 (F07). The checkers lowered every CRITICAL and HIGH finding to Medium, and F02 to Low.

The unconfirmed bound was not touched: this batch filed no new record. reprobuild-pm already holds about 215 records whose Status says provisional. I read the bound as this batch's own filings, as ros-b1 did (friction note).

## Verdicts (full checker answers in `checks.json` and `checks-raw/`)

- **F01, hostile workloads control their own evidence: holds, duplicate.** `Sandbox-And-Monitoring.md` §Remote Workers itself says the question is an open owner decision (T9/G42). Record `2026-11-12-remote-path-sets-come-from-a-monitor-inside-the-lease…` holds it, and its rbx-b2 addendum already cites `REPRO_MONITOR_DISABLE` and the Shim Control ABI. Nothing was added. The cross-tenant scenario sits outside the default single-owner `trusted` profile.
- **F02, launcher version skew: holds in part, Low, duplicate** of `2026-11-29-an-older-sandbox-launcher-ignores-build-uid…`. Corrections: the document states the hazard openly rather than silently, and nothing emits `build_uid` today. **Evidence added:** the documented "check the launcher version" mitigation has no interface (`launcher.c` accepts no version or features flag), the generator emits no `build_` key, and the M6 milestone says the launcher is not on the production path.
- **F03, `root=LABEL=` without an initramfs: holds, duplicate** of defect 1 in `2026-11-28-the-dinit-disk-image-contract…`. **Evidence added:** the pinned kernel builds ext2 and ext4 as modules with no embedded initramfs, so `root=/dev/sda1` (the form `bootloader-choice.md` and `repro.nim` use) fails too. `kernel/AUDIT.md` expects an initramfs at M8.
- **F04, action edges run before live-state resources: holds, duplicate** of `2026-11-29-infra-apply-runs-every-action-edge…`. That record already covers the status row, the spec sentence it cites (which does not exist) and the code. Spec amendment `e2cdd346` already describes the ideal design. Nothing was added.
- **F05, image closure: holds in part, duplicate** of defect 2. Correction: the ELF interpreter is handled by the `ld-musl` symlink. **Evidence added:** a measured `DT_NEEDED` list shows the vendored coreutils needs libcrypto, libacl, libattr, libgmp and libutmps, and the image installs none of them. That dinit needs libstdc++ and libgcc_s is inferred.
- **F06, the plan omits action edges: holds, duplicate** of `2026-11-29-repro-infra-plan-omits…`. **Evidence added:** on `agents`, `runInfraApply` runs `dispatchBuildActions` (l. 2401) before the saved-plan host-identity, profile-digest and staleness refusals (l. 2420/2428/2435), whose comment says "Refused before anything is touched".
- **F07, OpenSSH 9.8p1 needs `sshd-session`: holds in part, new.** Corrections: the server-side SFTP path is specified (`sshd_config` names `/usr/lib/ssh/sftp-server`), but nothing installs it and it does not match the configure prefix. The failure is a fatal error when sshd starts, not a per-session failure. **Demonstrated by comparison** over the recipes and the pinned upstream tarball, whose sha256 equals the `chain.json` pin: `SSHD_SESSION=$(libexecdir)/sshd-session`, and `fatal("%s does not exist or is not executable")` before the listener starts. I added it as **defect 6** of the dinit record rather than filing it separately, because it waits on the same keep-or-retire decision ("one issue per decision").
- **F08, no privilege transition for action edges: holds, duplicate** of `2026-11-18-elevated-action-edges-run-in-the-parent-not-the-broker`, whose rbx-b2 addendum already holds this reading. Nothing was added.
- **F09, the syscall-to-publication window: holds in part, duplicate** of `2026-11-12-lf-7-a-torn-insert…`. Corrections: LF-7 already says the window is "not loss-free in general" and requires detection, so the defect is the unchosen mechanism, which is that record's owner decision. §2.1's helper accounting is a different scope. In Stage E terms: **already specified: reviewer miss** for the soundness claim. The mechanism gap is tracked.
- **F10, read-only root: holds, duplicate** of defect 3. **Evidence added:** dhcpcd also writes `/etc/resolv.conf`.

## Commits (all reprobuild-pm `latest`, pushed; tip `950f7704` equals `git ls-remote`)

| Commit     | Record                                                                                            | Change                                                                                                                                                                                              |
| ---------- | ------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `2bdfc4cc` | `issues/2026-11-28-the-dinit-disk-image-contract-cannot-boot-or-start-its-services-as-written.md` | Defect 6 (F07) with its comparison and upstream evidence; added evidence for defects 1–3 (F03, F05, F10). Status now reads "six defects"; Expected, Confirmation and Decision updated for defect 6. |
| `8e58c371` | `issues/2026-11-29-an-older-sandbox-launcher-ignores-build-uid-and-runs-the-build-as-root.md`     | Evidence: no version query; generator and production-path reach (F02)                                                                                                                               |
| `950f7704` | `issues/2026-11-29-repro-infra-plan-omits-the-action-edges-that-apply-then-runs.md`               | Evidence: refusals run after dispatch; one more confirmation case (F06)                                                                                                                             |

One commit per record, path-limited, without attribution trailers. The pull rebased the three commits over upstream work, and the push went through on the first attempt. The tracker has no gate on direct pushes to `latest`. Lint: `markdownlint-cli2` (through `nix shell nixpkgs#markdownlint-cli2`) reports no error in the three records. It lints the whole repository whatever paths are given, and the 57 errors it found are all in other files. `typos` on the three records exits 0. `lychee` was not run.

## Stage E: no spec edit

No finding produced a new `open` record. For each confirmed finding:

- F07 and defects 1–3: the dinit record is `confirmed (awaiting decision)`, and whether the dinit path is kept or retired is the owner's call. Editing the AUDIT documents first would make that decision for the owner.
- F06 and F04: the specs already describe the ideal design ("The plan includes the lowered build graph"; dependency-ordered apply in `e2cdd346`). The stale text is reprobuild's status document, and each record tracks it as its gap.
- Duplication: the only DRY problem found is the OpenSSH install set, which is written out by hand in three places (`network-stack/AUDIT.md` §5, `repro.nim`, `chain.json`) instead of derived from the build's install manifest. That is fix 6 of the record, and it waits on the same decision.

## What only a live run or an operator decision can settle

1. **Keep or retire the dinit disk-image path** (the dinit record, §"Decision needed"). Defects 1–6 all depend on it. A boot under QEMU (the record's Confirmation) is the only behaviour test, and it needs `M8-real` to exist.
2. **Whether shim-only evidence may cross hosts** (F01; T9/G42, the remote-path-sets record).
3. **The LF-7 detection mechanism** (F09), an owner choice between the record's three options.
4. **F06/F04/F08 behaviour tests**: a Windows elevated-apply test and the CLI plan test described in each record. None was run here.
5. **F02**: an attack-shaped test as root with an old launcher build. It is provisional and was not run.

## Process notes

- Checkers: 10 fresh general-purpose sub-agents, at most two at a time, each in its own fresh clone of both repositories (`c1`, `c2`). Each got only its finding's problem, scenario and fix and the cited documents. They used 6–18 tool calls and about 45k–66k tokens each. My dispatch put F08's and F09's task files in the swapped copy. The commits were identical and answers were moved out between runs, so no checker saw another's answer (friction note). The checker clones were deleted afterwards. The tracker and product clones remain under the session scratchpad (`w/`).
- I re-checked each piece of new evidence before writing it into a record: the launcher's CLI and the generator; the `apply.nim` order; the kernel config; `DT_NEEDED` with my own ELF parser; and the OpenSSH tarball, which I fetched and grepped myself.
- Friction notes: `friction-notes-r2rbx-b1.md` (8 entries). The main one: a second-round batch over the same clusters mostly re-finds the first round's records. De-duplicating `file_first` against the tracker before dispatch would have saved 9 checks.
