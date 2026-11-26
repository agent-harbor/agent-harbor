# VUC-R4: the model fallback for read-back answers, prompt rev4 (2026-11-26, m4)

<!-- cspell:ignore unscored ubatch -->

**PASS** against the pre-registered threshold: on the held-out answers: >= 80 % interpreted right, <= 15 % asked about, 0 wrong commits (a non-OK taken as OK), latency p90 <= 1.5 s (approved 2026-11-25 by Zahary Karadjov).

- Interpreted right: 39 of 40 (97.5%); met (>= 80 %).
- Asked about: 1 of 40 (2.5%); met (<= 15 %).
- Wrong commits (a non-OK taken as OK): 0; met (0).
- Latency of the fallback call: median 0.702 s (p10 0.487, p90 1.099, max 1.808); met (p90 <= 1.5 s).

## Findings

- **Compact output passes the latency check; nothing else moved.** p90
  fell from 1.96 s (first run, revision 3) to 1.10 s, and the median from
  0.93 s to 0.70 s. Every answer got the same kind of decision as in the
  first run, and 38 the same text. Two corrections differ only in case or a
  full stop (r4h018 "Qdrant", r4h025), both right in both runs. The one ask
  is again r4h017 ("Hmm, I meant the other branch"), answered
  `{"kind":"ask","edits":[]}`. No wrong commit.
- **Fewer tokens generated.** The median was 21 generated tokens per call
  (10 for a confirm or cancel, up to 37 for a correction with several
  edits). The first run's correction took about 49.
- **No prompt reuse (`cache_n` 0 on every call).** The model is hybrid.
  llama.cpp b8983 restores its recurrent state only from a context
  checkpoint, and it saves checkpoints 4 and 4 + n_ubatch (512) tokens
  before a prompt's end. This prompt is 390-453 tokens long, so no
  checkpoint falls inside the shared prefix (see
  [corpus/r4-rev4.md](../corpus/r4-rev4.md)). Each call prefilled its whole
  prompt (median 253 ms).
- **The server was as loaded as in the first run.** gpu-server-001's
  1-minute load was 127 before and 130 after (first run: 140 and 121). m4's
  own load was 51-65. The run was not selected on load. The slowest call
  (1.81 s) spent 1.22 s generating, the contention seen in the first run.

## Setup

- Client: m4 (Darwin 25.5.0 arm64); model: gpu-server-001's llama.cpp (/var/lib/llm-models/qwen3.6-35b-a3b-q4_k_m.gguf, build b8983-80afa33), temperature 0, top_p 1, seed 1234, thinking off, a compact-JSON grammar.
- Pre-registration commit 16be0425891bb4accc3bfbb098d94050256490d6; corpus sha256 ba2377096246177ef98db3e862e6d6c54c97cc05b3ec7f09c578f7bbdce107a6; prompt rev4, sha256 e997a23517487adebff3fcab6003dc8d28487167e72803a06e8aa123860e3716.
- Server timings per call (llama.cpp `timings`, medians; min-max): cache_n 0 (0-0), prompt_n 427 (390-453), predicted_n 21 (10-37), prompt_ms 253.165 (211.09-703.22), predicted_ms 250.25 (101.92-1219.07).
- m4 load (1/5/15 min) before, every 10 answers and after: [[51.35, 32.29, 26.85], [51.64, 32.67, 27.02], [53.75, 33.42, 27.32], [61.53, 35.73, 28.21], [65.18, 37.39, 28.89], [65.18, 37.39, 28.89]].
- gpu-server-001: before: 10:04:47 up 4 days 5:09, 1 user, load average: 126.65, 122.14, 132.61; after: 10:05:18 up 4 days 5:10, 1 user, load average: 130.17, 123.28, 132.65.
- One unscored warm-up call first (ask, 0.730 s); then one call per answer, in corpus order, under the gpu-server-001 lock (2026-11-26T08:04:47+00:00 to 2026-11-26T08:05:18+00:00).

## By key

| key        | n   | right | asked | decided              |
| ---------- | --- | ----- | ----- | -------------------- |
| cancel     | 8   | 8     | 0     | cancel 8             |
| confirm    | 8   | 8     | 0     | confirm 8            |
| correction | 24  | 23    | 1     | ask 1, correction 23 |

## Every answer

| id     | read-back | answer                                                       | key        | decided    | text                                                                                                | right | s     |
| ------ | --------- | ------------------------------------------------------------ | ---------- | ---------- | --------------------------------------------------------------------------------------------------- | ----- | ----- |
| r4h001 | task      | Yeah, that's right.                                          | confirm    | confirm    |                                                                                                     | yes   | 1.092 |
| r4h002 | session   | Yep, go for it.                                              | confirm    | confirm    |                                                                                                     | yes   | 0.765 |
| r4h003 | call      | Sounds right to me.                                          | confirm    | confirm    |                                                                                                     | yes   | 0.489 |
| r4h004 | spec      | Perfect, ship it.                                            | confirm    | confirm    |                                                                                                     | yes   | 0.850 |
| r4h005 | review3   | Uh huh, that's what I said.                                  | confirm    | confirm    |                                                                                                     | yes   | 0.747 |
| r4h006 | review2   | Sure, that's good.                                           | confirm    | confirm    |                                                                                                     | yes   | 0.543 |
| r4h007 | release   | Mm, yeah, looks good.                                        | confirm    | confirm    |                                                                                                     | yes   | 0.448 |
| r4h008 | task      | Nope, nothing to change.                                     | confirm    | confirm    |                                                                                                     | yes   | 0.498 |
| r4h009 | task      | No, don't do any of that.                                    | cancel     | cancel     |                                                                                                     | yes   | 0.509 |
| r4h010 | session   | Stop, I don't want to send this.                             | cancel     | cancel     |                                                                                                     | yes   | 0.679 |
| r4h011 | call      | Hmm, actually, never mind all of it.                         | cancel     | cancel     |                                                                                                     | yes   | 0.701 |
| r4h012 | spec      | Let's not do this after all.                                 | cancel     | cancel     |                                                                                                     | yes   | 0.886 |
| r4h013 | review3   | Throw it all away.                                           | cancel     | cancel     |                                                                                                     | yes   | 0.471 |
| r4h014 | review2   | Don't send anything.                                         | cancel     | cancel     |                                                                                                     | yes   | 0.416 |
| r4h015 | release   | Forget the whole thing.                                      | cancel     | cancel     |                                                                                                     | yes   | 0.432 |
| r4h016 | session   | Nope, drop the whole thing.                                  | cancel     | cancel     |                                                                                                     | yes   | 0.547 |
| r4h017 | release   | Hmm, I meant the other branch.                               | correction | ask        |                                                                                                     | ask   | 0.498 |
| r4h018 | task      | I said Qdrant, not sqlite-vec.                               | correction | correction | Add a BM25 fallback to the ACP bridge and store vectors in Qdrant.                                  | yes   | 0.581 |
| r4h019 | task      | Use pgvector instead of sqlite vec.                          | correction | correction | Add a BM25 fallback to the ACP bridge and store vectors in pgvector.                                | yes   | 0.593 |
| r4h020 | task      | Swap BM25 for FTS5.                                          | correction | correction | Add a FTS5 fallback to the ACP bridge and store vectors in sqlite-vec.                              | yes   | 0.715 |
| r4h021 | task      | Yeah, but it's the ACP adapter, not the bridge.              | correction | correction | Add a BM25 fallback to the ACP adapter and store vectors in sqlite-vec.                             | yes   | 0.564 |
| r4h022 | session   | Make that 256.                                               | correction | correction | Raise MAX_REPLAY_BATCH to 256 and rerun test_ledger_replay_after_crash.                             | yes   | 0.705 |
| r4h023 | session   | Sure, except the batch should be 1024.                       | correction | correction | Raise MAX_REPLAY_BATCH to 1024 and rerun test_ledger_replay_after_crash.                            | yes   | 0.678 |
| r4h024 | session   | Oh wait, lower it, don't raise it.                           | correction | correction | Lower MAX_REPLAY_BATCH to 512 and rerun test_ledger_replay_after_crash.                             | yes   | 0.839 |
| r4h025 | session   | Hmm, skip the rerun part.                                    | correction | correction | Raise MAX_REPLAY_BATCH to 512.                                                                      | yes   | 0.953 |
| r4h026 | call      | Oh, I meant option A.                                        | correction | correction | Go with option A and keep LedgerWriter single-threaded.                                             | yes   | 1.168 |
| r4h027 | call      | Uh, it should be multi-threaded.                             | correction | correction | Go with option B and keep LedgerWriter multi-threaded.                                              | yes   | 0.780 |
| r4h028 | call      | Looks good except it's LedgerReader.                         | correction | correction | Go with option B and keep LedgerReader single-threaded.                                             | yes   | 0.773 |
| r4h029 | spec      | I meant Voice Channel dot md, not read back.                 | correction | correction | Add a section on end_silence_ms to Voice-Channel.md.                                                | yes   | 0.772 |
| r4h030 | spec      | The section should be on end command hold ms.                | correction | correction | Add a section on end_command_hold_ms to Voice-Read-Back.md.                                         | yes   | 1.360 |
| r4h031 | review3   | The second item should say retry delay, not backoff delay.   | correction | correction | The retry loop in fetch_page never ends. Rename the helper to retry_delay. Log the error first.     | yes   | 0.712 |
| r4h032 | review3   | Uh, fetch page should be fetch pages.                        | correction | correction | The retry loop in fetch_pages never ends. Rename the helper to backoff_delay. Log the error first.  | yes   | 0.702 |
| r4h033 | review3   | No wait, log the warning first, not the error.               | correction | correction | The retry loop in fetch_page never ends. Rename the helper to backoff_delay. Log the warning first. | yes   | 0.740 |
| r4h034 | review2   | The first one should say slow, not flaky.                    | correction | correction | This test is slow. Use waitForReadBack here instead.                                                | yes   | 0.565 |
| r4h035 | review2   | I meant waitForIdle.                                         | correction | correction | This test is flaky. Use waitForIdle here instead.                                                   | yes   | 0.771 |
| r4h036 | release   | Ship it from release 2.1, I said.                            | correction | correction | Ship the hotfix from release-2.1.                                                                   | yes   | 0.697 |
| r4h037 | release   | I meant the security patch, not the hotfix.                  | correction | correction | Ship the security patch from main.                                                                  | yes   | 0.639 |
| r4h038 | task      | Yes but the vectors go in Qdrant.                            | correction | correction | Add a BM25 fallback to the ACP bridge and store vectors in Qdrant.                                  | yes   | 0.571 |
| r4h039 | session   | Correct, apart from the test, it's test ledger replay basic. | correction | correction | Raise MAX_REPLAY_BATCH to 512 and rerun test_ledger_replay_basic.                                   | yes   | 1.808 |
| r4h040 | session   | Go ahead, but with 256.                                      | correction | correction | Raise MAX_REPLAY_BATCH to 256 and rerun test_ledger_replay_after_crash.                             | yes   | 1.241 |

Re-check: `python3 check_r4_results.py results/2026-11-26-m4-r4-fallback-rev4.json` (exit 0 PASS, 2 FAIL, 1 invalid).
