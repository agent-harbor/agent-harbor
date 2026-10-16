# Claude Code: Does a Fork Keep the Parent's Cache Warm? (Live Experiment)

> Run 2026-10-13 (UTC 20:48–21:05). **[obs]** controlled live experiment: real
> `claude` CLI against the Anthropic backend, provider-reported `usage` from
> `claude -p --output-format json`. No traffic was captured and no auth material was
> recorded. Companion to the source/doc analysis in [Fork-Keep-Warm](Fork-Keep-Warm.md).

| Scope            | Value                                                                             |
| ---------------- | --------------------------------------------------------------------------------- |
| Client           | Claude Code 2.1.280, print mode (`-p`)                                            |
| Model            | `--model haiku` → `claude-haiku-4-5-20251001` (every invocation)                  |
| Auth mode        | Subscription (claude.ai login, Max plan), first-party API                         |
| TTL              | `FORCE_PROMPT_CACHING_5M=1` for the timed arms; unset for arm D                   |
| Working dir      | One scratch directory, not a git repo, identical for every invocation             |
| Invocation flags | `--tools "" --max-turns 1 --strict-mcp-config --output-format json`, stdin closed |

## Question

When a session P is idle, does running one turn in `claude --resume P --fork-session`
restart the lifetime of P's cached prefix, so that a later `claude --resume P` is a
cache hit even after P's own TTL would have expired?

## Verdict

**Yes [obs].** With a forced 5-minute TTL, resuming a parent 7 min after its last
request was a full miss in the control (0 read), but a full hit on the parent's
prefix when a fork turn ran at about 3.5 min. Reproduced twice. The fork's read
refreshes the same cache entry the parent uses; nothing session-specific is in the
cache key.

Also observed:

- **Cache entries are shared across sessions [obs].** Two fresh sessions with
  byte-identical prompts (same cwd, system prompt and user message) read the
  entry another session had written 15 s earlier (first attempt, see Caveats).
  Any request with the same prefix keeps it warm, whether it comes from a fork,
  a resume or an unrelated session.
- **`-p --fork-session` writes with a 1-hour TTL on a subscription when not forced
  [obs]** (arm D): both the parent's writes and the fork's writes were entirely
  `ephemeral_1h`. This settles the [unverified] bucket note in
  [Fork-Keep-Warm](Fork-Keep-Warm.md) for print mode on Haiku 4.5.

## Design

Each arm got a unique nonce, added with `--append-system-prompt "Experiment arm
nonce: <n>"` and to the user message (`Reply with the single word OK. (arm <n>)`).
The nonce keeps arms from sharing cache entries, and the creation reads of 0 confirm
it. Arms C and F ran concurrently. Times are wall-clock starts relative to the
arm's creation request.

- **W (warm baseline):** create, then `--resume` about 16 s later.
- **C (control):** create; `--resume` at +7:03.
- **F (fork):** create; `--resume --fork-session` at +3:33; `--resume` of the
  parent at +7:03, which is more than 5 min after the parent's last own request and
  3.5 min after the fork's.
- **Repeat (b):** same as C/F, but the late parent resumes send a _different_
  prompt (`YES` instead of `OK`). In run 1 the parent resume was byte-identical to the
  fork's request, so it could have hit the fork's own new entry. Run b isolates
  the parent's original entry.
- **D (default TTL):** create and fork immediately, without `FORCE_PROMPT_CACHING_5M`.

## Results

`input_tokens` was 10 for every invocation. All writes are listed under the TTL split.

| Start (UTC) | Arm | Kind                  | Δt from create | cache_read | cache_creation | 5m / 1h write | Model                     |
| ----------- | --- | --------------------- | -------------- | ---------: | -------------: | ------------- | ------------------------- |
| 20:48:56    | W   | create                | 0:00           |          0 |          6,805 | 6,805 / 0     | claude-haiku-4-5-20251001 |
| 20:49:12    | W   | resume                | 0:16           |  **6,805** |            109 | 109 / 0       | claude-haiku-4-5-20251001 |
| 20:49:57    | C   | create                | 0:00           |          0 |          6,836 | 6,836 / 0     | claude-haiku-4-5-20251001 |
| 20:57:00    | C   | resume                | 7:03           |      **0** |      **6,993** | 6,993 / 0     | claude-haiku-4-5-20251001 |
| 20:49:57    | F   | create (parent)       | 0:00           |          0 |          6,832 | 6,832 / 0     | claude-haiku-4-5-20251001 |
| 20:53:30    | F   | resume --fork-session | 3:33           |      6,832 |            119 | 119 / 0       | claude-haiku-4-5-20251001 |
| 20:57:00    | F   | resume parent         | 7:03           |  **6,951** |              0 | 0 / 0         | claude-haiku-4-5-20251001 |
| 20:57:34    | Cb  | create                | 0:00           |          0 |          6,834 | 6,834 / 0     | claude-haiku-4-5-20251001 |
| 21:04:37    | Cb  | resume (other prompt) | 7:03           |      **0** |      **7,031** | 7,031 / 0     | claude-haiku-4-5-20251001 |
| 20:57:34    | Fb  | create (parent)       | 0:00           |          0 |          6,836 | 6,836 / 0     | claude-haiku-4-5-20251001 |
| 21:01:07    | Fb  | resume --fork-session | 3:33           |      6,836 |            189 | 189 / 0       | claude-haiku-4-5-20251001 |
| 21:04:37    | Fb  | resume parent (other) | 7:03           |  **6,836** |            189 | 189 / 0       | claude-haiku-4-5-20251001 |
| 20:50:21    | D   | create (default TTL)  | 0:00           |          0 |          6,834 | 0 / **6,834** | claude-haiku-4-5-20251001 |
| 20:50:23    | D   | resume --fork-session | 0:02           |      6,834 |            122 | 0 / **122**   | claude-haiku-4-5-20251001 |

Reading the rows:

- **Control:** after 7 min of idleness the whole prompt was written again, system
  prompt included (0 read). No part of the ~6.8k-token prefix survived, so in this
  configuration nothing in it is cached under a longer-lived shared entry.
- **Fork arm, run 1:** the parent resume read 6,951, which is the fork's full
  request (6,832 + 119). The parent resume sent the same new user message as the
  fork, so its request was byte-identical to the fork's and hit the fork's newer
  entry.
- **Fork arm, run b:** with a different new message, the parent resume read
  exactly 6,836, the entry written by the parent's own creation request at 0:00.
  That entry was still live at 7:03, more than 5 min after its write. The fork's read at
  3:33 restarted its lifetime.
- **Warm baseline:** a resume reads the whole previous request and writes only
  the new tail (the prior answer plus the new user message, about 110–190 tokens).
  A resume adds no attachment that breaks the prefix in this setup. The fork's
  first request has the same shape (read = parent prefix, small write), which agrees
  with the "match" row for `--resume --fork-session` in
  [Measured Fork Matrix](../../../specs/3rd-Party-Agents/Prompt-Caching.md#measured-fork-matrix).

## Caveats

- **Cross-session sharing confounded the first attempt.** Run without nonces, two
  fresh sessions created 15 s after arm W's creation both read W's entry (each
  create: read 6,805, write 0). The attempt was aborted before its timed steps, and the
  nonce design above replaced it. Any keep-warm experiment must make each arm's
  prefix unique. For Agent Harbor, this also means unrelated activity with an
  identical prefix keeps an entry warm.
- **Small prefix, trivial turns, one model.** About 7k tokens, no tools (`--tools ""`),
  no MCP, Haiku 4.5, `-p` mode. Interactive sessions, larger histories, other
  models and tool-bearing prompts were not tested. The cache mechanism is
  model-independent per the API docs, but that is [doc], not [obs], for the others.
- **Timing margin.** The late resumes ran 7:03 after the parent's last own request
  (2 min past the 5-min TTL) and 3:30 after the fork. The exact expiry edge was
  not probed.
- **Haiku 4.5's minimum cacheable prefix is 4,096 tokens.** The system prompt alone
  exceeds it here. A much smaller system prompt might not cache at all.
- **Default-TTL arm D** shows the TTL of the writes only. Reads are not split by
  tier. The 1-hour lifetime itself was not timed.
- **`thinking_tokens`** appeared in output usage (Haiku, default thinking). This
  does not affect the input-side prefix accounting.
- **Invocation count:** 16 `claude` calls, including the 2 creates of the
  aborted first attempt.
