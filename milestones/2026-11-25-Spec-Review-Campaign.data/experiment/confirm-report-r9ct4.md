<!-- cspell:disable -->

<!-- cspell:disable -->

# Spec-review batch r9ct4: codetracer-specs (codetracer-pm), 2026-11-30

> Manager-only. It names private paths (codetracer-pm and codetracer-native-recorder are private).

STAGE A DONE · STAGE B DONE · STAGE C DONE (nothing filed: bound reached) · STAGE D DONE (nothing to confirm) · STAGE E DONE (no spec edits) · STAGE F DONE

## A. Preflight

- **Owner and tracker:** `codetracer-specs` was renamed `codetracer-pm` on 2026-10-02 (`~/m/repos/codetracer-pm.toml`, `previously = [{ name = "codetracer-specs" }]`). Its `AGENTS.md` names `issues/` there for open defects. The reviewed document is `spec/Recording-Backends/Multi-Core-Recorder/MCR-Emulator-Replay-Contract-Windows.md`. The tracker is `codetracer-pm/issues/`, mainline `latest`, direct push.
- **Access:** `gh repo view`: PRIVATE, viewerPermission ADMIN. Product repos read by the checkers: `codetracer-native-recorder` (PRIVATE, `agents` `a3a863e9`) and `codetracer` (PUBLIC, `agents` `d2411a39`).
- **History:** fresh clone `work/codetracer-pm` (`--filter=blob:none`), `is-shallow-repository` = false, 6381 commits touch `issues/` and 1284 deletions. Head at the end of the batch: `d7d47bd69`. The snapshot was `ec3936447`. The reviewed file changed between the two only in the "Patch sites inside a result-owning detour" paragraph, which no finding touches.
- **Bound:** `issues/` at `d7d47bd69` holds **10** records with `Status | provisional` and 1 `provisional (awaiting decision)`, all from other clusters of this campaign (2026-11-28/29). The limit of 10 unconfirmed records is therefore already reached.
- **Duplicate search:** I grepped live `issues/` and `milestones/` for every finding's terms, and ran `git log -i -G'<13 terms>' -- issues/` and `git log -i -S evOsOpen`/`unloaded` over full history. No existing record or plan covers findings 2, 3 or 7. The only hits were the sysmain.sdb private-recordings leak-gate records and the Windows survey 4/5 records, which are about different defects.

## B. Checks (9 checked; verdicts in `checks.json`)

Nine independent checkers ran, one finding each, at most two at a time, each in its own working copy (`chk1`/`chk2`) and given only the finding's text.

| #   | Claimed  | Verdict                              | Checker severity | Why                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| --- | -------- | ------------------------------------ | ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 1   | CRITICAL | **does not hold**                    | low              | Native (Weak) replay already re-executes the trace's own program code, so an allowlist for the stage0 runtime stops nothing. The threat model treats recordings as hostile and contains code execution in replay by sandbox placement (Threat-Model.md §5.3 E). The missing VM-grade boundary is a recorded deviation with an exit (CONF-5 → HS-M9b). The runtime is mapped into the replayed target, not into the worker. Non-eviction is documented and below the bar. |
| 2   | HIGH     | **holds in part**                    | medium           | Under live emulator replay on a Windows host, a file-backed data section's size and bytes come from the replay host, which breaks the section's own "never from a live value". Not held: the "documented instance" stopped loudly on a renamed file, and portable traces with `hostin.bin` are checked by digest and size (Portable-Trace-Format M14g).                                                                                                                  |
| 3   | HIGH     | **holds in part**                    | medium           | Windows never deregisters scanned ranges on unload (code confirms: the unload notification is ignored, only POSIX deregisters, and the installer skips on `_ct_jit_image_is_registered`). Narrowed: only an image whose executable sections all lie inside earlier scanned ranges is skipped. Replay consequences are inference.                                                                                                                                         |
| 4   | HIGH     | **already specified: reviewer miss** | low              | Weak replay is experimental and boot-bound by design. `bootfp.bin` refuses a mismatch by name, and Strong (emulator) replay is the default portable mode (MCR-OS-Simulation-Regimes.md, MCR-Weak-Reboot-Drift.md §1.1). No plan has a scheduler move native Windows replays between workers.                                                                                                                                                                             |
| 5   | HIGH     | **already specified: reviewer miss** | low              | Multi-Core-Recorder.md §9.2.5 (normative) already makes every named gap "open work, not an accepted state" that MUST be closed by a value-logged read or by writer closure. This is the claim's fix. Windows already has `VALUE_LOAD`. The scenario has not been observed (0 of 10).                                                                                                                                                                                     |
| 6   | HIGH     | **already specified: reviewer miss** | low              | The section itself records the +10 reader and the permanent format fix. On Windows the misread value lands in a cell no Windows hook reads, and the NtCreateFile primitive rewrites it from +16, so the problem is latent.                                                                                                                                                                                                                                               |
| 7   | HIGH     | **holds in part**                    | medium           | Replay returns the recorded status of the ideal-processor and affinity `NtSetInformationThread` classes without the kernel's state change. The spec quotes a measured strict divergence (2026-09-30), and the code confirms it (`hNtSetInformationThread`). Corrected: the section is "Recorded thread processor identity > Not covered", and the failure is a loud divergence, not a silent one.                                                                        |
| 8   | MEDIUM   | **already specified: reviewer miss** | low              | "What this stops detecting" already states both blind spots and that downstream detection is not demonstrated. The scenario misreads the mechanism: the verdict only gates `DestroyWindow` on combase's own live handle. The reach is one table-path call per recording, and each one is logged.                                                                                                                                                                         |
| 9   | MEDIUM   | **already specified: reviewer miss** | low              | Both items are in the spec's own "Not covered" lists, and the emulator mechanism for the `RtlAddFunctionTable` boundary is specified; only a measurement is missing. The native side is also unreliable for single-file .NET, so the contrast is overstated.                                                                                                                                                                                                             |

**Counts:**

|              |                                                                                                                       |
| ------------ | --------------------------------------------------------------------------------------------------------------------- |
| Checked      | 9                                                                                                                     |
| Held in full | 0                                                                                                                     |
| Held in part | 3 (#2, #3, #7)                                                                                                        |
| Rejected     | 6: 1 does not hold (#1), 5 already specified: reviewer miss (#4, #5, #6, #8, #9), 0 already specified: spec lags code |
| Duplicates   | 0                                                                                                                     |

**Precision** (held divided by checked): 3/9 = **0.33**, counting holds-in-part as held. Every held finding had its severity lowered from HIGH to medium.

## C–E. Filing, confirmation, spec changes

|                       |                                                                                                                               |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------- |
| Filed as provisional  | **0**. #2, #3 and #7 all need a Windows run to demonstrate, and the bound was full at `d7d47bd69`.                            |
| Waiting in the ledger | **3**, in `ledger-waiting.json` with full draft records (quotes, expected, scope, confirmation plan, duplicate search).       |
| Moved to open         | 0                                                                                                                             |
| Specs changed         | 0                                                                                                                             |
| Plans filed           | 0                                                                                                                             |
| Commits               | none in any repository; nothing pushed                                                                                        |
| Tests added           | none. No record is open, and each gap needs a Windows host (`no test: needs Windows stage0 record/replay, not on this host`). |

**pending push to reprobuild agents:** none. This batch does not touch reprobuild, so the fleet-wide hold (00:11–00:56) did not apply to it.

## What only a live run or an operator decision can settle

1. **#7 is the strongest candidate for `open`.** The spec already quotes a measured `[REPLAY INPUT DIVERGENCE] hook=hNtWriteFile` (2026-09-30), but at no named commit. One rerun of that probe on the Windows host at recorder `agents` head settles it.
2. **#2 and #3** need Windows fixtures: a same-name, different-bytes data-section file under emulator replay, and an unload/remap at the same executable ranges. The plans are in the ledger drafts.
3. **Operator decision (S12):** the reviewed spec keeps implementation status inline ("**Not covered.**", "**Open:**", "Named gap", "NOT changed here", "Outstanding", "Measured on …"). That is why six of nine findings were reviewer misses, and why three real gaps have no tracking record. Proposed amendments, not made, because no finding reached `open`:
   - Move the three held gaps' "Open"/"Not covered" paragraphs into issue records when the ledger drains. In their place, the spec should state the ideal behaviour: the recording carries data-section bytes or a digest; every image generation gets its own scan and manifest; thread processor-state changes are captured.
   - In "`evOsOpen` speaks two wire shapes", replace "NOT changed here" and "Outstanding" with the target encoding (one encoding, or a payload-shape tag) and move the +10 consumer and the migration into an issue or milestone.
   - In "The HCR agent image is a recording input", say what the Windows emulator route does with a trace that carries `hcragent.bin` (refuse by name is the reading consistent with the section's own rule). This residue of #9 is below the bar.
4. The bound is shared with the other clusters of this project. Whether `provisional (awaiting decision)` counts toward it is the manager's call; I counted it with the questions.

## Files

- `checks.json`: all 9 verdicts with quotes, defeaters and the checker's reason.
- `ledger-waiting.json`: #2, #3, #7 as draft records.
- `friction-notes-r9ct4.md`: 6 entries.
- `work/codetracer-pm`: the full-history clone, clean, no local commits. The checker copies were removed.
