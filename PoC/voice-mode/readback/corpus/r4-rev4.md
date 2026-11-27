# VUC-R4 prompt revision 4: compact output

<!-- cspell:ignore ubatch prefill prefills GBNF Qwen pretty-print -->

Approved 2026-11-26 by Zahary Karadjov (decision R4-1 (a)): one 4th prompt
revision, a fresh pre-registration, and one measured run. The first run
(revision 3, [r4-manifest.json](r4-manifest.json),
[its FAIL](../results/2026-11-25-m4-r4-fallback.md)) stays on record
unchanged.

## What changed

[r4-rev4-manifest.json](r4-rev4-manifest.json) differs from
[r4-manifest.json](r4-manifest.json) only in `prompt` and `prompt_sha256`
(`e997a235…`, was `906af4fc…`). Inside `prompt`, two keys differ:

- `grammar` (new): a GBNF grammar, sent in llama.cpp's `grammar` request
  field in place of the JSON schema (`response_format`). It admits the
  schema's reply, `{"kind":…,"edits":[…]}` with at most 3 `{old, new}`
  edits, with no whitespace outside strings. Nothing else in the request
  changes.
- `system`: one sentence. "Reply with JSON {…}" becomes "Reply with compact
  JSON on one line, with no spaces outside strings: {…}", so the
  instruction agrees with the grammar.

The 40 held-out answers and their keys, the read-backs, the warm-up call,
the scoring, the threshold, the user-message template, the token limit and
the model settings (temperature 0, top_p 1, seed 1234, thinking off) are
the same. The reply decodes as before (`fallback.decode`).

## Why

In the first run llama.cpp's schema grammar let the model pretty-print its
JSON: a confirm or cancel took 19-21 generated tokens, a correction about 49. Generation was most of a call's time, and latency p90 (1.96 s) was the
only failed check. Compact JSON takes 10 tokens for a confirm or cancel and
about 23 for a one-edit correction.

## The prompt cache

The shared text still comes first (the system prompt, about 317 of the
391-442 prompt tokens) and the per-answer text last (the user message,
ending with the answer), and `cache_prompt` is still set. But llama.cpp
b8983 reuses no part of the prompt for this model, so `timings.cache_n` is
0 on every call (all 5 development calls).

Qwen3.6-35B-A3B is a hybrid model, and its recurrent state cannot be rolled
back to a shorter shared prefix. Only a saved context checkpoint can be
restored. The server
([tools/server/server-context.cpp](https://github.com/ggml-org/llama.cpp/blob/b8983/tools/server/server-context.cpp),
`checkpoint_offsets`) saves checkpoints 4 tokens and 4 + n_ubatch (512)
tokens before the end of a prompt. Mid-prompt checkpoints come every 8192
tokens. A checkpoint inside the shared prefix therefore needs a prompt of
more than about 576 tokens. Even then a call would still prefill the last
512 tokens, more than the whole of this prompt. No prompt layout makes the
cache save time on this server's configuration.

## Development

5 calls, on development answers only (ledger
`~/vuc-work.noindex/r4b/dev-calls.jsonl`): 4 of 5 right. The miss, r4d004
("Okay but make it FTS5 instead of BM25"), repeated the same edit twice. The
second `old` no longer occurs in the read-back, so it became an `ask`, not a
wrong commit. Generated tokens: 10 (confirm, cancel), 23 (one edit), 35 (two
edits). The 4 warm calls took 0.44-0.67 s and the first (cold) call 7.9 s;
`cache_n` was 0 on all 5.
