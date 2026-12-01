<!-- cspell:disable -->

# Verification of `feat/ask-real-attachments` (head c13521261a)

Interim report, 2026-11-26. Host nixos-ci-bare-002, worktree `~/ah/spec-review-attach/agent-harbor-wt-verify` (detached at `origin/feat/ask-real-attachments`, platform submodule initialised from the main tree's module store). Logs: `~/ah/spec-review-attach/vlogs/`. Own target dir (`~/.cache/ah/cargo-target/c43e00979198cd8e`), not the main tree's `target/`, which holds no cargo artifacts. Nothing was pushed or committed; nothing contacted ChatGPT or Gemini; no `ah ask` reached a service (the offline runs used `unshare -rn`, no network, and a throwaway HOME).

## Status of sections

| Section                                   | Status                                                           |
| ----------------------------------------- | ---------------------------------------------------------------- |
| 1 Rust new tests reproduced               | DONE (exact per-area count PENDING, see 1)                       |
| 1 TypeScript new tests reproduced         | DONE                                                             |
| 2 Own mutation checks                     | DONE for 7 of 8 mutations; `duplicate-names` PENDING (running)   |
| 3 Diff versus amendment                   | DONE                                                             |
| 4 `ah-config-types` suite                 | DONE                                                             |
| 4 Full `ah-cli` suite                     | PENDING: about 6100 of 7378 test processes finished, still going |
| Offline end-to-end refusals of the binary | DONE                                                             |

## 1. Reproduction of the author's tests

Commands (all through the repository's own entry points inside the `repro` dev shell):

- Rust: `CARGO_BUILD_JOBS=8 just test-rust-package-focused ah-cli --lib -E 'test(ask_upload::) | test(ask::tests::)'`. The filter is loose: `ask::tests::` also matches `task::tests::`. Result: 134 tests run, 133 passed, 1 failed. The failure is `task::tests::integration_test_agent_start_fs_snapshots`, which is not in the branch's area. It also fails in the full `ah-cli` run, so it is the same loose-filter effect the author reported (their unrelated failure was `attach_chrome::tests::palette_lists_the_rows_it_is_given`, which also fails in my full run). Whether either failure occurs on a clean `origin/agents` is NOT established (no baseline worktree was built; see 4).
- By reading the code, the branch adds 14 tests in `ask_upload.rs`, 4 in `ask.rs` (`upload_is_repeatable...`, `a_non_utf8_text_file_is_refused...`, `uploads_go_only_to_services...`, `the_json_output_records_attachments...`) and 2 in `ah-config-types/src/ask.rs`. That is 20, not the author's 25; I did not find the other 5 and did not run an exact-name filter. `parallel_query.rs` gets no test (6 lines of plumbing only).
- TypeScript: `repro exec -- bash -c 'cd electron-app && node ../node_modules/playwright/cli.js test --project=unit --workers=2 submit-attachments.test.ts submit-timeout-outcome.test.ts'`. Result: 15 passed (9 attachments, 6 timeout), exit 0. Chromium headless shell v1217 installed with `playwright install chromium` into the worktree's `.repro/playwright-browsers`.
- TypeScript neighbours: same command over `browser-automation/adapters/__tests__` and `src/main/__tests__/automation-rpc.test.ts`: 655 passed, exit 0 (includes `chatgpt-submit-flow`, `chatgpt-answer-dom`, `gemini-adapter`, `automation-rpc`).

## 2. Mutation checks (each applied with sed, tested, reverted with `git checkout`; the worktree is clean)

| Behaviour                                         | Mutation                                                            | Result                                                                                                                                                                         |
| ------------------------------------------------- | ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Zip refused where unsupported                     | `ask_upload.rs`: `accept_zip != Some(true)` replaced by `false`     | CAUGHT: `ask_upload::tests::a_zip_is_refused_where_accept_zip_is_false_and_over_its_entry_count`, `ask::tests::uploads_go_only_to_services_that_take_them_within_their_limits` |
| No silent fallback to UTF-8 for binary `-f` input | `ask.rs`: `String::from_utf8` replaced by `from_utf8_lossy`         | CAUGHT: `ask::tests::a_non_utf8_text_file_is_refused_and_pointed_at_upload`                                                                                                    |
| Timed-out submit is a failure (ChatGPT)           | `chatgpt/index.ts`: `if (!answerSettled)` made `if (false && ...)`  | CAUGHT: 2 of 6 in `submit-timeout-outcome.test.ts` (generating at deadline; no answer at deadline)                                                                             |
| Timed-out submit is a failure (Gemini)            | same in `gemini/index.ts`                                           | CAUGHT: 2 of 6 (streaming at deadline; no answer at deadline)                                                                                                                  |
| ChatGPT attachment confirmation                   | `attachments.ts`: `waitForAttachmentNames` returns `[]` at deadline | CAUGHT: `ChatGPT: an attachment the page does not show fails the submit and nothing is sent`                                                                                   |
| Gemini attachment confirmation                    | `gemini/index.ts`: `if (!attached)` disabled                        | CAUGHT: `Gemini: an attachment the page does not show fails the submit and nothing is sent`                                                                                    |
| Host report must equal what was asked for         | `verify_attached` made a no-op                                      | CAUGHT: `an_attachment_report_that_differs_from_the_request_is_refused`                                                                                                        |
| `--json` attachments only on successful results   | `r.error.is_none()` replaced by `true`                              | CAUGHT: `the_json_output_records_attachments_on_successful_results_only`                                                                                                       |
| Question limit                                    | `> 12000` replaced by `> 24000`                                     | CAUGHT: `a_question_longer_than_the_paste_threshold_is_refused`                                                                                                                |
| Duplicate file names refused                      | `inspect_uploads` name check disabled                               | PENDING (build running when this was written)                                                                                                                                  |

Each timeout mutation was caught by exactly the two failure-path tests; the control tests (an answer that settles) stayed green, so the tests distinguish the cases. Gaps in what the tests exercise are listed under findings 4, 5 and 6.

## 3. Offline end-to-end run of the built `ah` (no network namespace, throwaway HOME)

`ah ask --help` shows `--upload <FILE>` and the new `-f` text. Exit code 1 and an accurate message for: a missing path, a directory, an empty file, two files with one name, `--deep-research --upload`, `-f` on a binary file (message points to `--upload`), and a 12,001-character question. A zip to ChatGPT and `--service claude --upload` could NOT be exercised end to end: with no browser profile the run stops earlier with "No available providers found", so those two refusals are covered by unit tests only.

## 4. Suites

- `ah-config-types`: `just test-rust-package-focused ah-config-types` (CARGO_BUILD_JOBS=8), exit 0, 398 passed, 0 failed.
- Full `ah-cli`: `just test-rust-package-focused ah-cli` (7378 tests in total). PENDING. At the time of writing about 6100 test processes had finished with 121 distinct failures. None is in `ask`, `ask_upload`, `parallel_query` or the upload paths. They fall in `browser_handoff` (22), `account_limits_agent_screen` (11), `daemon_hot_upgrade_m3` (9), `browser_site_modes` (8), `daemon_rest` (7), `acp_session_joining` (7), `browser_script_sandbox` (6), `browser_real_sites` (6), `browser_site_packs` (5) and others. Two were read in the log: `cli_doc_flag_parity::every_command_the_specs_document...` fails on "ah credentials passphrase change", which is another milestone's command, and `daemon_installed_version_activation::m2_milestone...` on a missing sentence in `Daemon-Hot-Upgrades.md`. The sibling test `every_flag_cli_md_documents_is_accepted_and_every_flag_accepted_is_documented` passes. The causes of the others are not examined. No clean `origin/agents` baseline worktree was built (it would need a second full build), so "not caused by this branch" is supported by the failing tests' subjects only, not by a baseline run. The final count and exit code are PENDING.

## 5. Findings, ranked (diff versus the amendment)

1. **`-v` does not log what the experiment protocol's delivery check needs (protocol C6, §5.2 item 1).** The branch adds no `debug!`/`info!` line in Rust and no log call in either adapter. In `-v` there is no line per uploaded file, no line for the typed message, and no paste/`review.md` marker. What exists: the unconditional stderr lines `Attached [service]: name (N bytes, sha256 ...)`, printed only for successful results and only after the answer has returned. They give the uploaded names and hashes, so check (a) can be read from them, but check (c) (typed message equals the prompt) cannot, and check (b) rests only on the 12,000-character refusal. A failed or timed-out cell has no delivery record at all. The amendment is also silent on `-v` logging. As written, the protocol's C6 says a build that does not log these lines "cannot run the experiment".
2. **Spec says a fatal host mismatch fails the run, but the check runs after the message was sent and the answer received.** `verify_attached` (Rust) and the RPC name check run after submission. The "nothing sent" guarantee holds only for the adapter's own confirmation. Acceptable, but the amendment's wording ("fails on any difference") does not say the answer was already generated.
3. **Symlinks.** The amendment says a file is attached "under its own file name". The code canonicalises the path, so `link.md -> real.md` is attached as `real.md`; a test pins this. For a campaign that stages bundles with symlinks, the displayed name differs from the name the operator typed, and the delivery check's expected names would not match.
4. **Question length is counted in different units.** Rust counts Unicode scalar values of the trimmed question; the adapters compare `prompt.length` (UTF-16 units, untrimmed). A question under 12,000 characters containing astral characters (emoji) can pass the Rust check and be refused by the adapter after the browser has started, with a message in different units. No test covers this.
5. **`--json` shape.** The amendment says `attachments` is added to each successful result; the code adds `"attachments": []` to every result, including failed ones and runs with no uploads. Harmless for consumers that ignore unknown keys, but it changes the output of non-upload runs.
6. **Gemini fallback can attach twice.** If the drop attaches some but not all files, the fallback sets all files again through the menu or chooser. The code comment reasons about the all-or-nothing case; no test covers a partial drop.
7. **Refusals that depend on providers being available.** Provider-specific refusals (zip to ChatGPT, `claude`, local agents) run after provider selection, so on a host without a usable profile the operator sees "No available providers found" instead. This matches the amendment's "before any service is contacted" but the message does not mention the upload.
8. **Zip64 and unreadable directories.** A Zip64 archive is refused with the top-level message "looks like a zip archive, but its directory cannot be read" (the cause is only in the error chain). Misleading for a large archive, though the amendment's `max-zip-entries = 10` makes it unlikely.
9. **The amendment's `Attached` example is truncated (`9f86d0...`); the code prints the full hash.** Cosmetic.
10. **Defaults match `service-limits.md` and `Configuration.md`:** Gemini 10 files, 100,000,000 bytes, zip accepted, 10 entries; ChatGPT 512,000,000 bytes, zip refused, 10 files (the file-count default is the author's own assumption, stated as such). The ChatGPT per-file 2M-token cap in `service-limits.md` is not enforced; no total limit for either, as in the amendment. The timeout default is unchanged at 120 s, as promised; the amendment's own advice (pass `--timeout` explicitly for deep-think) still stands.
11. **Timeouts:** both adapters now emit `failed` with `errorCode: "Timeout"` on both the deadline and the no-response window, and discard partial text. With a single provider the run exits non-zero. With several providers, one timeout among successes still exits 0 (the existing "all providers failed" rule); the amendment says "ah ask exits non-zero" without addressing fan-out. The Rust side keeps only the message text; the error code does not reach the exit status or `--json` as a distinct field.

## 6. Not verifiable without a live run

- Whether ChatGPT's composer accepts files through the hidden `input[type=file]` as the fixture models it, and whether its uploaded names show the way `countAttachmentNames` expects.
- Whether Gemini's `xap-uploader-dropzone` accepts a synthetic drop of binary files (a zip) with bytes intact; the tests verify the bytes the synthetic page received.
- Whether ChatGPT Pro Extended opens a zip, whether Gemini Deep Think reads every member, ChatGPT's real per-message file count, and whether uploads work in a ChatGPT temporary chat.
- The `-v` output of a real run (finding 1) and the real timing of the 120 s attachment confirmation wait.
- The final result of the full `ah-cli` suite and the `duplicate-names` mutation (PENDING above).
