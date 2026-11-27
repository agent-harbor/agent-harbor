<!-- cspell:disable -->

# Verification 2 of `feat/ask-real-attachments` (head 2f1f9af4d3)

Interim report, 2026-11-26. Host nixos-ci-bare-002, worktrees `~/ah/spec-review-attach/agent-harbor-wt-verify2` (branch head) and `agent-harbor-wt-base2` (baseline at the merge base `e1d453c38b`, not the newer `origin/agents` tip `7ce10ed1c5`, so that only the branch's own commits differ). Logs: `~/ah/spec-review-attach/vlogs2/`. Nothing was pushed or committed. No service was contacted: end-to-end runs used `unshare -rn`, a throwaway HOME, and a stand-in automation host script (`fake-host.py`, set through `AH_ELECTRON_PATH`) that behaves like an adapter. The stand-in proves the Rust side only; the real adapters are covered by the TypeScript tests.

## Status

| Section                                     | Status                                                                             |
| ------------------------------------------- | ---------------------------------------------------------------------------------- |
| 0 Housekeeping                              | DONE (old worktree left in place: processes still use it)                          |
| 1 Per-item verdicts with mutation evidence  | DONE                                                                               |
| 2 `-v` log formats and what is not logged   | DONE (formats run end to end against the stand-in host)                            |
| 3 Amendment and Configuration.md vs code    | DONE                                                                               |
| 4 Author's filter, TypeScript, config-types | filter and TypeScript DONE; `ah-config-types` NOT re-run (PENDING)                 |
| 4 Full `ah-cli` suite, branch and baseline  | PENDING: both builds were still compiling under host load (load average 90 to 640) |

## 0. Housekeeping

`~/ah/spec-review-attach/agent-harbor-wt-verify` (1.6 G, plus its `vlogs/` of 633 K) was NOT removed. Nine orphaned `podman` processes (parent pid 1, 5 to 6 hours old) have it as their working directory (pids 19358, 34787, 508540, 532012, 541008, 556595, 604592, 695515, 3832837). Also left from that verifier's tests: a tmux server `ah-test-agent-harbor-wt-verify-6271e275` (pid 822139) and six `ah ... daemon serve --daemon-child` processes from target dir `c43e00979198cd8e` (27 G). A second test tmux, `ah-test-agent-harbor-wt-base-81cac455` (pid 696865, 3 days old), belongs to someone else's worktree.

## 1. The nine fixes

Mutation = revert the key line in my own worktree, rerun, restore with `git checkout`. The author's filter run on the unmutated head: **31 run, 31 passed** (exact command in the brief).

| #   | Commit     | Behaviour holds?                                                                                                                                                                                                                                                                                                             | Test that goes red without it                                                                                                                                                                                                                                                                                                                                                                                                                          |
| --- | ---------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 1   | 01332e25d4 | PARTLY. The lines exist, are logged, and survive a failure or a timeout (section 2). But they go to the **log file, not stderr**, and nothing outcome-related is logged.                                                                                                                                                     | TypeScript: delivery report removed in ChatGPT: 3 red; in Gemini: 3 red; `reportDelivery` made a no-op: 6 red; host not forwarding `researchBriefDelivery`: 1 red (`automation-rpc.test.ts`). Rust: `last_delivery` not kept: `a_delivery_record_survives_a_submit_that_times_out` red. **Gaps:** removing either `info!("{line}")` call site (submission lines; delivery lines) leaves all 31 tests green, so no test pins that the lines are logged. |
| 2   | aa9cbbcb89 | YES. Rust sends `bytes` and `sha256` per file; `loadAttachments` refuses a changed file before anything is attached. The after-answer comparison still runs after the send and the amendment now says so. The host fields are optional (a host that predates them skips the check).                                          | Rust: `sha256` not sent: `attachments_carry_the_inspected_size_and_digest` red. TypeScript: sha check disabled: `ChatGPT: a file that changed after it was inspected is refused...` red (a second Gemini test also appeared in that run's failure list; the unmutated run had 20 of 20 green, so I read it as a load flake but did not re-run it alone). No Gemini-side test of the refusal; the check is shared code.                                 |
| 3   | f526d2de86 | YES, also end to end: success with `--upload` has the key; a failed result and a run without `--upload` have none.                                                                                                                                                                                                           | `if ... && !uploads.is_empty()` replaced by `if true`: `ask::tests::the_json_output_records_attachments_on_successful_results_only` red.                                                                                                                                                                                                                                                                                                               |
| 4   | 69d17fb044 | YES. One code-point count (trimmed text) in Rust and in `checkAttachedQuestionLength` for both adapters; thresholds are both 12000. End to end: 12,000 emoji (48,000 bytes) accepted, 12,001 refused with "it is 12001".                                                                                                     | Rust `chars().count()` to `len()`: `the_question_limit_counts_code_points_of_the_trimmed_text` red. TypeScript `codePointLength` to UTF-16 length: `the question limit next to attachments counts code points` red. The test calls the helper directly; I did not mutate the two call sites in the adapters.                                                                                                                                           |
| 5   | 276e7ac712 | YES, also end to end: `link.md -> a.md` is attached as `link.md` with the target's bytes and sha256.                                                                                                                                                                                                                         | Name taken from the canonical path again: `a_symbolic_link_attaches_the_target_bytes_under_the_name_given` red.                                                                                                                                                                                                                                                                                                                                        |
| 6   | 9634c8d1a8 | YES by the fixture (a drop zone that takes only the first file); only the files whose names have not shown go through the menu. Whether the real page behaves so: live only.                                                                                                                                                 | `viaMenu = files` again: `Gemini: after a partial drop the menu attaches only the files still missing` red.                                                                                                                                                                                                                                                                                                                                            |
| 7   | d792605236 | YES for saturated fields and for a Zip64 locator. Message: "is a Zip64 archive, which --upload does not support ... Repack it as a plain zip, or attach the files separately." I did not build a real Zip64 archive; the test splices a locator into a plain one.                                                            | Locator check disabled: `a_zip64_archive_is_refused_as_unsupported` red. Old `bail!` message restored: same test red.                                                                                                                                                                                                                                                                                                                                  |
| 8   | 2f1f9af4d3 | YES (documentation). No key and no check exists for the 2M-token cap; the amendment and Configuration.md say so. Defaults in code, Configuration.md and `service-limits.md` agree: Gemini 10 files, 100,000,000 bytes, zip accepted, 10 entries; ChatGPT 10 files (assumed), 512,000,000 bytes, zip refused; no total limit. | Not code. Run end to end: zip to ChatGPT refused naming `accept-zip`; zip to Gemini accepted; 11 files to Gemini refused; a config table `[ask.upload-limits.gemini] max-file-bytes = 3` refused a 6-byte file for Gemini only.                                                                                                                                                                                                                        |
| 9   | (counts)   | YES. New Rust tests by `#[test]` count in the diff: `ask_upload.rs` 18, `ask.rs` 4, `cloud_coding.rs` 2 = 24 in the `ah-cli` lib, plus 2 in `ah-config-types` = **26**. The filter's 31 = those 24 + the 7 tests `ask::tests` already had at the merge base. `ask::` is anchored, so `task::tests` is not matched.           | n/a                                                                                                                                                                                                                                                                                                                                                                                                                                                    |

One mutation of mine was invalid: `typed message` to `typed msg` was applied by `sed` to the source line and the test's expectation alike, so it proves nothing. By reading, the test `the_delivery_lines_mark_pasted_and_review_md_text` asserts the exact strings.

TypeScript runs (inside `repro exec`, `--project=unit --workers=2`): `submit-attachments.test.ts` + `submit-timeout-outcome.test.ts` **20 passed** (14 + 6); `automation-rpc.test.ts` **185 passed**. `node_modules` and the Playwright browsers were copied from the old verify worktree.

## 2. The `-v` log, for the delivery check

### Where it goes (finding, ranks first)

`ah ask` logs to a **file**, not stderr, even with `-v` (`main.rs`: `Commands::Ask(_) => should_log_to_file = true`). With `-v` the lines are at INFO and are written to `$HOME/.local/share/agent-harbor/agent-harbor.log` (shared by every `ah` run, appended), or to `AH_LOG_FILE=<path>` / `ah --log-file <path> ask ...`. Stderr carries none of the `submitting:` / `delivered:` lines (run: stderr held only `Attached [..]` and error text). So the amendment's "With `-v`, `ah ask` logs to stderr" is wrong for this build, and the protocol's `<cell>.stderr` ("the `-v` log") would hold none of them. Use a per-cell `AH_LOG_FILE`. Also set `NO_COLOR=1`: without it the file contains ANSI colour escapes (verified: 0 escapes with `NO_COLOR=1`, many without). The log writer does not scrub these lines (hex digests and file names are not secret-shaped).

### Line prefix

`<UTC timestamp> INFO ah_cli::cloud_coding:` and, only in a debug-assertions build (my build), `crates/ah-cli/src/cloud_coding.rs:<line>:`. A release `ah` has no file and line. Match on the message part. In a debug build `-v` also writes many DEBUG lines (provider selection, "Electron RPC server is ready"); there is no INFO/DEBUG line for completion or failure.

### Message formats (`<svc>` is `chatgpt` or `gemini`; `<hex>` is 64 lowercase hex digits)

```
ask [<svc>] submitting: prompt <N> chars, sha256 <hex>
ask [<svc>] submitting: upload <name> (<B> bytes, sha256 <hex>)           one per --upload, in command-line order
ask [<svc>] delivered: attachment <name> (<B> bytes, sha256 <hex>)        one per attached file, in request order
ask [<svc>] delivered: typed message <N> chars, sha256 <hex>
ask [<svc>] delivered: whole prompt typed; nothing pasted                 (or exactly one of the next three)
ask [<svc>] delivered: PASTED prompt text as a "Pasted text" attachment, <N> chars, sha256 <hex>      (ChatGPT)
ask [<svc>] delivered: prompt text SENT AS review.md, <N> chars, sha256 <hex>                         (Gemini)
ask [<svc>] delivered: prompt text sent as "<other>", <N> chars, sha256 <hex>
ask [<svc>] delivered: nothing reported before the failure (the message was not sent, or the host predates delivery records) service=<svc>
```

Order in one run, as logged: all `submitting` lines (prompt first, then the uploads), then either the `delivered` lines (attachments, typed message, body line) or, on a failure with no record, the single `nothing reported` line. A run of two services interleaves by tag. A `WARN ... researchBriefDelivery without a readable delivery record` can appear instead.

Observed end to end against the stand-in host (`--no-stream` and default; ChatGPT and Gemini):

- **Success:** `submitting` x(1+files), `delivered` x(files+2). Then stdout has the answer and stderr `Attached [<svc>]: <name> (<B> bytes, sha256 <full hex>)`.
- **Failure after the send** (host answers with an error): the same `submitting` and `delivered` lines are present, then stderr `Error: [<svc>] Error: RPC error (code -32000): <message>` and exit 1.
- **Failure before the send** (adapter throws before reporting, for example an attachment that never shows): `submitting` lines, then the `nothing reported` line, exit 1.
- **Timeout** (host silent past `--timeout`): `submitting` and `delivered` lines are present, then stderr `Error: [<svc>] Error: Timeout waiting for response from chat service. The request took longer than <S> seconds.`, exit 1. (With the real adapters a timeout arrives as an RPC error with `errorCode: "Timeout"`, covered by the TypeScript tests.)

### What the protocol's checks can and cannot read from it

- (a) uploaded names: `delivered: attachment <name>` lines. The adapter reports them only after each name showed in the composer. OK.
- (b) no paste, no `review.md`: the last `delivered` line says `whole prompt typed; nothing pasted`, or PASTED / SENT AS review.md. OK.
- (c) typed message equals the prompt: compare `delivered: typed message` (and `submitting: prompt`) with the prompt's sha256. **The digest is of the question after `trim()`**, not of the file's bytes: for a prompt file `"  Review the files.  \n\n"` the logged sha256 is that of `Review the files.` (`dd053d79...`), not of the file (`f1fb0792...`). `delivery_check.py` must hash the stripped text (Rust `trim`, Unicode White_Space; Python `strip()` differs on a few control characters). Both lines are computed from the same string the adapter was given; the page is not read back (ChatGPT checks only that the first 64 normalised characters landed in the composer).
- The record is built before the send. In ChatGPT a later `sendAndConfirm` failure and in Gemini a send that does not work would still leave `delivered:` lines for a message that was not sent.

### Not logged, and the protocol needs it or may

- The outcome of the submission (completed, timed out, failed): no log line at all; only exit status and stderr. The protocol's "which `-v` lines mark a completed answer" has no answer: there is none.
- A cell or run boundary and the `ah` version or commit (the default log file is shared and appended).
- The service model or thinking mode actually selected (`modality_observed`), and whether a temporary chat was used: not in the lines above.
- What the page showed after the send (names as shown, a "Pasted text" chip seen), and the conversation id (that is `eprintln!` on stderr, not in the log).
- Which `ah` build (release or debug) wrote the lines, so the prefix can differ.

## 3. Amendment and Configuration.md against the code

Ranked:

1. **"logs to stderr" is false** (section 2). The experiment's script must read the log file.
2. **"the typed message" digest is of the trimmed text**; the amendment does not say so and the protocol's `prompt_sha256` is of the file. A prompt file ending in a newline fails check (c) by construction until the script strips.
3. **`delivered:` is written before the send**, so it is "put into the composer", not "sent". The amendment says "just before the adapter sends"; the word `delivered` overstates it for a send that then fails.
4. The `-v` lines are not pinned by any test at their call sites (section 1, item 1).
5. The timeout text says "`ah ask` exits non-zero"; with several services one timeout among successes still exits 0 (the existing "all providers failed" rule). Unchanged and unaddressed.
6. Provider-specific refusals run after provider selection; with no usable profile the operator sees "No available providers found". Unchanged.
7. The amendment's `Attached` example still shows a truncated hash (`9f86d0...`); the code prints all 64 digits. Cosmetic.
8. Defaults and the timeout default (120 s) agree with `service-limits.md`. The ChatGPT 2M-token cap is stated as not enforced, matching the code.
9. With the duplicate-name rule, two links with the same last component from different directories are refused (consistent with the symlink fix).

## 4. Suites

- Author's Rust filter: 31 run, 31 passed (head 2f1f9af4d3). `ah-config-types`: NOT re-run here; the previous verifier's pass (398) was on the earlier head, and the commits since touched no file of that crate by `git diff --stat`, but I did not run it.
- Full `ah-cli`: branch attempt 1 compiled in 15m40s and then its nextest setup script `build-workspace-bin-llm-api-proxy` hit the 1200 s limit under host load (0 of 7384 tests run, no test result). Attempt 2 and the baseline run (merge base) were still compiling when this was written. **PENDING**; no branch-versus-baseline failure comparison exists yet.

## 5. Only a live run can settle

Whether the real ChatGPT and Gemini composers take the files as the fixtures model (including the Gemini partial-drop repair); whether the real adapter's typed text is exactly the prompt; the real `-v` output of a real host (formats above are from `ah` against a stand-in host); the Zip64 refusal on a real large archive; ChatGPT's per-file token cap and per-message file count; whether Pro Extended opens a zip.

## Full-suite comparison (added 2026-11-27 08:15 EET)

Branch `feat/ask-real-attachments` at `5931eb3dfd`-era worktree `wt-verify2`, host nixos-ci-bare-002, host load average 20-48 throughout.
The clean baseline was `origin/agents` at `e1d453c38b`. The baseline run of the full suite timed out in setup (1200 s), so the comparison is on the branch's failing tests only.

| Step                                                                             | Result                                                                                                                          |
| -------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| Branch full `ah-cli` suite (`vlogs2/full-branch.log`)                            | 7384 run: 7110 passed, 272 failed, 2 timed out, 26 skipped (5.6 h)                                                              |
| Distinct failing tests                                                           | 273, mostly sandbox, browser, remote-proxy, daemon and ACP end-to-end tests                                                     |
| Failing tests in ask, upload or attachments code                                 | none (name matches: `ah_task_remote_m4`, two `browser_handoff`, one `task::tests`)                                              |
| The 272 re-run on the clean baseline (`vlogs2/base-fails-rerun.log`)             | 264 failed, 2 timed out, 6 passed: failures are not caused by the branch                                                        |
| Branch failures that did not fail on the baseline (7)                            | re-run on the branch: 6 passed, 1 failed under load                                                                             |
| The remaining one, `daemon_reconnect events_ahr_contiguous_after_daemon_restart` | run alone: 3 of 3 pass on the branch, 1 of 1 on the baseline. It failed under load with `timed out waiting for daemon PID file` |

Conclusion: no test fails only on the branch. Every branch failure is either also a baseline failure on this host or a load-dependent timeout that passes when run alone.
Not established: the 26 skipped tests were not compared, and the baseline's full suite never completed, so tests that pass on the branch but would fail on the baseline are not looked for.

Verifier note: the first branch-only re-run died after 3 h when a `rustc` process stopped (state `T`) for about 3 h and then vanished. The cause was not investigated. A single retry succeeded.
