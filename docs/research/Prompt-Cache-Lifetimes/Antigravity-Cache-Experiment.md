# Antigravity CLI: Gemini Implicit Cache Behaviour (Live Experiment)

> Run 2026-10-13 (UTC 22:45–22:53). **[obs]** controlled live experiment: the real
> `agy` CLI against Google's backend, with usage taken from `agy -p --output-format json`
> and from the per-request records in the conversation's SQLite store. No traffic was
> captured and no auth material was recorded. Companions:
> [Google and other model APIs §3](Google-and-Other-Model-APIs.md#3-gemini-cli-google-login--code-assist-and-google-antigravity),
> [Fork-Keep-Warm](Fork-Keep-Warm.md) and the
> [Claude Code experiment](Claude-Code-Fork-Keep-Warm-Experiment.md).

| Scope            | Value                                                                                                        |
| ---------------- | ------------------------------------------------------------------------------------------------------------ |
| Client           | `agy` 1.2.2 (Nix package `google-antigravity-cli-1.2.2`), print mode (`-p`)                                  |
| Backend          | Code Assist, `daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent` (from the CLI log)         |
| Models           | `gemini-3.8-flash-low` and `gemini-3.8-flash-high`; `claude-sonnet-5-5-low` for one control pair only        |
| Auth mode        | Google subscription (consumer OAuth, `authMethod=consumer`)                                                  |
| Working dir      | One scratch directory, not a git repo, the same for every invocation                                         |
| Invocation flags | `--model <m> --output-format json --log-file <per-run>`, plus `--conversation <id>` on resumes; stdin closed |

## Questions

1. Are usage and cached-token counts observable on this surface?
2. How long does Gemini's implicit cache stay warm between requests?
3. Does a fork's turn, or any request with the same prefix, keep a parent's cache warm?

## Verdict

1. **Observable: yes [obs].** `agy -p --output-format json` prints
   `usage.cache_read_tokens`. The value is **cumulative over the whole
   conversation**, across invocations. `input_tokens` is also cumulative and
   **excludes** cached tokens, as in Anthropic's convention. Per-request values are
   stored in `~/.gemini/antigravity-cli/conversations/<id>.db`, table
   `gen_metadata`. Decoding the wire format structurally, message `1.4` (also
   `1.17.2`) holds: `1` model enum, `2` uncached input tokens, `3` output tokens,
   `5` cache-read tokens (left out when 0), `9` thinking tokens. No field records a
   cache write. The field works: a Claude Sonnet 5.5 control on the same CLI read
   20,313 of 20,932 prompt tokens from cache on an immediate resume.
2. **Lifetime: cannot be measured, because the Gemini implicit cache almost never
   hits on this surface [obs].** One of 19 Gemini Flash requests had a cache hit. It
   was partial: 8,118 of 13,848 tokens, on the third request of a conversation, 4 s
   after the previous one. Every other request missed, including the 10 other resumes
   that came 4–35 s after the previous request in the same conversation. The same
   conversation then missed after 5 minutes idle and on two immediate retries. With a
   warm baseline this unreliable, a cold result at 2, 5, 10 or 20 minutes says
   nothing about expiry. The timed arms were stopped after their 30 s and 2 min
   points, which were both misses.
3. **Fork keep-warm: not testable, and probably moot [obs].** `agy` 1.2.2 has no
   CLI fork flag. The binary contains a language-server `ForkConversation` RPC
   (`source_cascade_id`, `fork_at_step_index`, `target_fork_workspace`), but print
   mode does not expose it. A sibling session cannot reproduce the parent's prefix:
   each user turn embeds `The current local time is: …` to the second. A fresh
   conversation started 30 s after the one hit read 0 tokens, so no shared
   system-prompt entry was seen. While the parent's own warm resumes miss,
   keep-warm cannot help.

**Practical reading for Agent Harbor.** On Antigravity with Gemini Flash, treat a
resume as **cold whatever the idle time**. Cache reads are rare and partial, so
cache warmth does not lower quota consumption in practice. This applies to
trivial turns with a prefix of about 14k tokens; see Caveats. Claude models on
the same CLI do cache (control row below), so the model choice matters more
than resume timing.

## Design

Each arm had a unique nonce in the user message,
`Reply with the single word OK. Do not use any tools. (arm <nonce>)`. Model,
cwd and flags were fixed within an arm. Δt is the time since the previous request
in the same conversation, taken from the `USER_INPUT` `created_at` in the
transcript mirror.

- **O (observability, Flash Low):** create, then 3 resumes 10 s, 31 s and 4 s apart.
- **K (control, Claude Sonnet 5.5 Low):** create, then resume 6 s later. This shows
  that the cache-read field works.
- **H (Flash High):** create, then 2 quick resumes. After 5:08 idle, one resume and
  two quick ones.
- **X (Flash High):** a fresh conversation 29 s after H's hit, to look for a shared
  cross-conversation entry.
- **A, B (Flash High, run concurrently, offset 14 s):** create, a priming resume,
  then resumes with idle gaps of 30 s, 2 min, 5 min, 10 min and 20 min. Each probe
  also refreshes the entry. They were stopped after the 2 min probe because the warm
  probes all missed.

## Results

"Prompt" is uncached + cached input for that request, from `gen_metadata`.

| Start (UTC) | Arm | Kind                | Model                 | Δt   | Prompt tokens | Cached tokens |
| ----------- | --- | ------------------- | --------------------- | ---- | ------------: | ------------: |
| 22:45:05    | O   | create              | gemini-3.8-flash-low  | 0:00 |        13,268 |             0 |
| 22:45:15    | O   | resume              | gemini-3.8-flash-low  | 0:10 |        13,495 |             0 |
| 22:45:46    | O   | resume              | gemini-3.8-flash-low  | 0:31 |        13,722 |             0 |
| 22:45:50    | O   | resume              | gemini-3.8-flash-low  | 0:04 |        13,949 |             0 |
| 22:46:25    | K   | create              | claude-sonnet-5-5-low | 0:00 |        20,616 |             0 |
| 22:46:31    | K   | resume              | claude-sonnet-5-5-low | 0:06 |        20,932 |    **20,313** |
| 22:46:52    | H   | create              | gemini-3.8-flash-high | 0:00 |        13,268 |             0 |
| 22:46:56    | H   | resume              | gemini-3.8-flash-high | 0:04 |        13,550 |             0 |
| 22:47:00    | H   | resume              | gemini-3.8-flash-high | 0:04 |        13,848 |     **8,118** |
| 22:47:29    | X   | create (fresh conv) | gemini-3.8-flash-high | —    |        13,268 |             0 |
| 22:48:10    | A   | create              | gemini-3.8-flash-high | 0:00 |        13,267 |             0 |
| 22:48:16    | A   | resume (prime)      | gemini-3.8-flash-high | 0:06 |        13,645 |             0 |
| 22:48:51    | A   | resume              | gemini-3.8-flash-high | 0:35 |        13,988 |             0 |
| 22:50:56    | A   | resume              | gemini-3.8-flash-high | 2:05 |        14,311 |             0 |
| 22:48:24    | B   | create              | gemini-3.8-flash-high | 0:00 |        13,265 |             0 |
| 22:48:29    | B   | resume (prime)      | gemini-3.8-flash-high | 0:05 |        13,584 |             0 |
| 22:49:03    | B   | resume              | gemini-3.8-flash-high | 0:34 |        13,913 |             0 |
| 22:51:09    | B   | resume              | gemini-3.8-flash-high | 2:06 |        14,220 |             0 |
| 22:52:08    | H   | resume after idle   | gemini-3.8-flash-high | 5:08 |        14,112 |             0 |
| 22:52:13    | H   | resume              | gemini-3.8-flash-high | 0:05 |        14,376 |             0 |
| 22:52:17    | H   | resume              | gemini-3.8-flash-high | 0:04 |        14,640 |             0 |

Reading the rows:

- **Gemini hit rate.** 1 hit in 19 Flash requests, and 1 in 11 resumes whose
  previous request was at most 35 s earlier. The one hit read 8,118 tokens, 59% of
  the prompt and less than the previous request's 13,550-token prompt. So even that
  hit did not cover the full previous prefix. The hit was not repeated: the
  same conversation missed on three later requests, two of them 4–5 s apart.
- **No cross-conversation sharing seen.** Every create read 0, including X, which ran
  29 s after H's hit with the same model and an identical system prompt
  (13,268-token first request in both).
- **Claude control.** The resume read everything except the new tail (619
  uncached), the same shape as Claude Code on the first-party API. So the
  low Gemini numbers come from the backend's implicit cache, not from how agy
  reports usage.
- **Per-turn growth.** Each resume adds about 230–380 tokens: the previous answer
  and the new user message with its metadata block. Earlier turns are replayed
  unchanged in size, so the prefix is not obviously rewritten between requests.
  The content was not inspected, because no traffic was captured.

## Caveats

- **Small prefix, trivial turns.** Prompts were about 13–15k tokens, above the
  documented 4,096-token minimum for Gemini 3.8 Flash on the Developer API
  and the 6,144-token Vertex implicit minimum. Larger, tool-heavy sessions such as
  the >100M-token report in
  [antigravity-cli#960](https://github.com/google-antigravity/antigravity-cli/issues/960)
  may cache very differently. That report claims a 95.6% hit rate. This experiment
  only shows that small print-mode conversations get almost no cache hits.
- **Tools were not disabled.** `agy` has no flag to drop its tool definitions, so
  the system prompt (about 13k tokens) includes them. The prompt asked the model not
  to use tools, and none were called.
- **Per-turn timestamps.** Each user turn carries `The current local time is: …`.
  That changes the new tail, not the replayed prefix, but it makes it impossible for
  a sibling session to reproduce a parent's prefix exactly.
- **Hidden extra request.** The first invocation of every conversation made two
  `streamGenerateContent` calls (CLI log). Only one appears in `gen_metadata`. The
  other is probably title generation, and its usage is not reported.
- **Unknown routing.** The requests carry a `sessionID` that is the same across all
  conversations of this installation (seen in `gen_metadata`). Whether Code Assist
  uses it for routing or cache affinity is unknown.
- **Field mapping is structural.** The `gen_metadata` field numbers come from
  wire-format decoding of `agy` 1.2.2, cross-checked against the CLI's cumulative
  JSON totals. They are not a stable contract.
- **Fork arm and long lifetime points not run.** See Verdict 2 and 3. The 5, 10
  and 20 min chain probes and their repeats were cancelled. The one later idle
  point, H at 5:08, missed, but so did immediate resumes.
- **Invocation count:** 23 `agy` runs. Two were malformed `--input-format
stream-json` attempts that made no model request. This left 21 model-bearing
  invocations: 19 Gemini and 2 Claude.
