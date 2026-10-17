# Codex: Does a Fork Read and Keep Warm the Parent's Cache? (Live Experiment)

<!-- cspell:words FORKE -->

> Run 2026-10-13 (UTC 22:45–23:31). **[obs]** controlled live experiment: real
> `codex` CLI against the ChatGPT-plan backend, with provider-reported usage from
> `codex exec --json` and `last_token_usage` in the rollout files. No traffic was
> captured and no auth material was printed or recorded. Companion to
> [Fork-Keep-Warm](Fork-Keep-Warm.md) and the sibling
> [Claude Code experiment](Claude-Code-Fork-Keep-Warm-Experiment.md).

| Scope            | Value                                                                                                                                                                         |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Client           | `codex-cli 0.159.2` (Nix build), `codex exec` / `exec resume` / `exec fork`                                                                                                   |
| Model            | `-m gpt-6-luna` ("Fast and affordable", the cheapest listed), `model_reasoning_effort="low"` (the lowest offered)                                                             |
| Auth mode        | ChatGPT plan login (`codex login status`: "Logged in using ChatGPT"), provider `openai`                                                                                       |
| Working dir      | One scratch directory, not a git repo (`--skip-git-repo-check`), the same for every invocation                                                                                |
| Invocation flags | `--json -c sandbox_mode="read-only" -c approval_policy="never"`, stdin closed, trivial prompts ("Reply with the single word OK."); the model never called a tool              |
| Nonce            | Per arm: `-c model_instructions_file=<copy of the stock base instructions with "Experiment arm nonce: <n>" as its first line>`, passed identically to create, fork and resume |

## Question

Can one turn in a fork of a Codex session read the **parent's** prompt-cache entry,
and does that turn keep the entry alive for a later turn of the parent?

## Verdict

- **Durable fork (`codex exec fork`): no [obs].** Seconds after the parent's turn,
  the durable fork read only the cross-session shared prefix (1,792 or 6,912
  tokens), never the arm-specific part. The ephemeral fork of the same parent state,
  a few seconds later, read 13,056 tokens. This matches the source reading that the
  durable fork sends its own `prompt_cache_key` and `session-id`.
- **Ephemeral fork (`codex exec fork --ephemeral`): reads the parent's cache [obs]**
  when the entry is alive: 13,056 tokens, the same as a warm `resume` of the parent.
  **Goals do not need to be disabled on 0.159.2.** With goals at their default the
  ephemeral fork read the full prefix. The prediction in
  [Fork-Keep-Warm](Fork-Keep-Warm.md) that its tools diverge was not observed in this
  build. With `-c features.goals=false` on both sides (−615 prompt tokens), it also
  read the full prefix (12,032 of 13,096).
- **Keep-warm: works, but unreliably and on a short clock [obs].** The ephemeral
  fork's request goes out under the parent's key, so it either refreshes the
  parent's entry or writes an equivalent one. At T = 6 min the control resume
  missed. In one of two fork replicates, the parent resume at 6 min was a full hit
  (13,056) after a fork turn at 3 min. In the other, it missed. The misses look like
  routing: miss reads vary between 1,792, 6,912 and 7,936, which suggests different
  backend machines.
- **Lifetime on this backend is minutes, not ≥30 min [obs].** An arm-specific entry
  was readable 3 min after its write (t6 F fork) and gone by 6 min (t6 control, t12
  fork), 22.5 min (t45 fork) and, by implication, 45 min. The 45-min and 12-min
  control resumes were cancelled as uninformative (see Caveats). The plan backend for
  `gpt-6-luna` behaved like a 3–6-minute inactivity window, not the documented
  "at least 30 minutes" of the API on GPT-5.6+.

## How to read the numbers

- **Usage is cumulative per thread.** `turn.completed.usage` in `codex exec --json`
  is the thread's running total, and a fork inherits the parent's total. The
  per-request values below are deltas: from the parent's previous total for
  resumes, and from the parent's total at the fork point for forks. Where a
  rollout exists, they match the `token_count.last_token_usage` events.
- **`cache_write_input_tokens` was 0 on every request**, as previously noted for
  the ChatGPT backend (`OpenAI-Azure-xAI-Groq.md` §2).
- **A shared prefix is cached across sessions.** Fresh creates with distinct
  nonces read 1,792, 6,912 or 7,936 tokens. Content precedes the base instructions
  in the model input (the tools are the likely candidate), so a nonce at the top of
  the instructions sits at token ≥ 7,936. **Reads ≤ 7,936 are not evidence of the
  parent's entry; reads of ~12–13k are.**
- **The full-hit ceiling is 13,056 for a ~13,710-token request.** Even a warm
  resume seconds later did not read the last ~650 tokens. A per-turn context item
  probably varies near the tail. Reads are in 128-token steps.

## Results

Times are UTC on 2026-10-13. Δt is measured from the arm's create. "in" and
"cached" are per request.

| Start    | Arm  | Kind                            |    Δt |     in |     cached | out | Reading                                             |
| -------- | ---- | ------------------------------- | ----: | -----: | ---------: | --: | --------------------------------------------------- |
| 22:45:08 | P1\* | create (nonce in user msg)      |  0:00 | 13,686 |      1,792 |   5 | shared only                                         |
| 22:45:15 | P1\* | resume                          |  0:07 | 13,708 |      1,792 |   5 | miss at 7 s (see Caveats)                           |
| 22:45:18 | P1\* | fork (durable)                  |  0:10 | 13,727 |     11,008 |   7 | ambiguous: below this arm's nonce position (~13.6k) |
| 22:45:21 | P1\* | fork --ephemeral                |  0:13 | 13,727 |     13,056 |  17 | full                                                |
| 22:45:54 | P1\* | resume                          |  0:46 | 13,722 |     13,056 |   6 | full                                                |
| 22:47:03 | A2   | create                          |  0:00 | 13,692 |      1,792 |   5 | shared only                                         |
| 22:47:18 | A2   | resume (warm baseline)          |  0:15 | 13,710 | **13,056** |   5 | full                                                |
| 22:47:21 | A2   | fork (durable)                  |  0:18 | 13,729 |  **6,912** |   7 | shared only: **no parent read**                     |
| 22:47:23 | A2   | fork --ephemeral                |  0:20 | 13,729 | **13,056** |   6 | **full parent read**                                |
| 22:47:46 | B2   | create, `features.goals=false`  |  0:00 | 13,077 |      1,792 |   5 | shared only                                         |
| 22:48:01 | B2   | fork (durable), `goals=false`   |  0:15 | 13,096 |  **1,792** |   7 | **no parent read**                                  |
| 22:48:04 | B2   | fork --ephemeral, `goals=false` |  0:18 | 13,096 | **12,032** |  17 | **full parent read**                                |
| 22:48:32 | t45C | create                          |  0:00 | 13,693 |      7,936 |   5 | shared only                                         |
| 22:48:32 | t45F | create                          |  0:00 | 13,694 |      6,912 |   5 | shared only                                         |
| 23:11:02 | t45F | fork --ephemeral                | 22:30 | 13,709 |  **6,912** |   6 | **parent entry gone**                               |
| 23:11:25 | t12C | create                          |  0:00 | 13,693 |      1,792 |   5 | shared only                                         |
| 23:11:25 | t12F | create                          |  0:00 | 13,693 |      6,912 |   5 | shared only                                         |
| 23:17:25 | t12F | fork --ephemeral                |  6:00 | 13,708 |  **7,936** |   6 | **parent entry gone**                               |
| 23:18:03 | t6C  | create                          |  0:00 | 13,694 |      7,936 |   5 | shared only                                         |
| 23:24:03 | t6C  | resume (control)                |  6:00 | 13,708 |  **7,936** |   5 | **miss**                                            |
| 23:18:03 | t6F  | create                          |  0:00 | 13,692 |      1,792 |   5 | shared only                                         |
| 23:21:03 | t6F  | fork --ephemeral                |  3:00 | 13,711 | **13,056** |   6 | full parent read at 3 min                           |
| 23:24:03 | t6F  | resume parent                   |  6:00 | 13,706 |  **1,792** |   5 | **miss** despite the fork 3 min earlier             |
| 23:24:26 | t6bF | create                          |  0:00 | 13,694 |      6,912 |   5 | shared only                                         |
| 23:27:26 | t6bF | fork --ephemeral                |  3:00 | 13,709 |  **1,792** |  11 | miss (but it writes under the parent key)           |
| 23:30:26 | t6bF | resume parent                   |  6:00 | 13,712 | **13,056** |  10 | **full hit at 6 min; the control missed at 6 min**  |

\* P1 is a confounded first attempt. Its nonce was in the first user message, at
the end of the prompt, so the whole ~13.6k system/tools/instructions/context prefix
was common to every session in this directory. Every later arm put the nonce at the
top of the base instructions.

Every `out` value above is the model's visible answer plus reasoning (0–9
reasoning tokens).

## Design

- **Phase 1 (fork forms).** For each parent, the fork turns ran within 20 s of the
  parent's last request. A2: create, warm resume, durable fork, ephemeral fork,
  with goals at the default. B2: create, durable fork, ephemeral fork, with
  `-c features.goals=false` on every invocation of the arm.
- **Phase 2 (decay).** Arms with fresh nonces ran concurrently from a background
  script. Control C: create, then resume at T. Fork arm F: create, ephemeral fork at
  T/2, parent resume at T. The parent resume sent a different prompt (`YES`) from
  the fork's (`FORKE`), so the parent and fork requests shared only the parent's
  prefix. The run started at T = 45 min. The fork turn at 22.5 min already missed, so
  a T = 12 pair started, and its fork at 6 min also missed. The 45- and 12-min resumes
  were then cancelled, and the T = 6 pair ran, with one extra fork-arm replicate
  (t6b).

## Caveats

- **Few samples, and noisy.** The keep-warm effect was seen once (t6b). The other
  replicate (t6) missed at the parent resume even though its fork had read the full
  entry 3 min earlier. Miss reads of 1,792, 6,912 and 7,936 point to different
  backend machines holding different shared prefixes. Affinity looks best-effort.
  More replicates are needed before relying on fork keep-warm with Codex.
- **Lifetime bracket only.** The data show an entry alive at 3 min after its write
  and gone at 6 min. The exact edge, and whether a read extends the life by a full
  window, were not resolved. This was one model (`gpt-6-luna`), low effort and a
  ~13.7k prompt. Larger models or plans may differ.
- **The first warm resume missed.** P1's resume, 7 s after the create, read only
  1,792. A2's resume at 15 s hit. A write-visibility delay or a routing miss would
  both explain it.
- **Durable fork, P1 row.** The 11,008 read lies below P1's nonce position, so it is
  consistent with the shared cross-session prefix. It is not counted as a parent
  read.
- **Cancelled steps.** The t45 resumes (C and F at 45 min) and the t12 resumes (12
  min) did not run, because the forks at 22.5 and 6 min had already shown that the
  parent's entry was gone. The 90-min pair was not run.
- **Instructions override.** The nonce was injected by `model_instructions_file`, a
  copy of the stock base instructions with one line prepended. Parent, fork and resume
  of an arm got the same file. A stock session's prefix differs only in that line.
- **Invocation count:** 26 `codex exec` calls (5 in P1, 4 in A2, 3 in B2, 3 in t45,
  3 in t12, 5 in t6, 3 in t6b).
