# server : start a slot from the prefix another slot holds (--cache-share-slots)

## Summary

With a unified KV cache (`--kv-unified`), all slots draw their cells from one pool. When several requests share a long prefix, such as a system prompt, a document, or the fork points of an agent's conversations, each slot still computes that prefix itself (unless it is the slot's own previous prompt) and holds its own copy of the cells.

This PR adds `--cache-share-slots` (default off). Before a slot processes a new prompt, the server looks for another slot whose cells cover a longer prefix of that prompt than the slot's own, and starts the slot from it with `llama_memory_seq_cp`. In a unified cache the cells are shared between the sequences rather than copied, so the prefix is neither recomputed nor duplicated; each slot then diverges on cells of its own.

Nothing changes without `--cache-share-slots`.

## The change

`share_prefix_from_other_slot()` in `server-context.cpp` runs where a slot starts a prompt, just before the slot's own common prefix (`n_past`) is computed, so everything after it (checkpoints, `n_cache_reuse`, the last-token rule) works as before:

- **Which slot.** The one with the longest common prefix with the new prompt, if it beats the slot's own. Ties keep the slot's own cells.
- **Only computed cells.** The prefix is capped at the other slot's `llama_memory_seq_pos_max() + 1`, so a busy slot shares what it has computed so far, and tokens still waiting in the batch are never shared.
- **What it copies.** `seq_rm` of the slot's own sequence, then `seq_cp(other, slot, 0, n)`. The slot's prompt tokens become the other slot's first `n`, and its own checkpoints are dropped.
- **What it refuses.** Cells made with another LoRA configuration, and requests with an aLoRA invocation. A child task (`n_tokens_shared`) keeps receiving its parent's shared prompt as before.
- **Where it applies.** `load_model()` enables it only with `--kv-unified`, and refuses it, with a warning that names the reason, for multimodal input (positions are not the token index), SWA (the prefix's cells may be gone), recurrent and hybrid models (their state cannot be copied in part), and speculative decoding (the draft's cells and state would need the same treatment).

`common/arg.cpp` and `common/common.h` add the option and its `LLAMA_ARG_CACHE_SHARE_SLOTS` environment variable; `tools/server/README.md` is regenerated with `llama-gen-docs`.

**Interaction with `--cache-idle-slots`.** With a unified cache, that option (on by default when `--cache-ram` is set) clears idle slots when a new task starts, so sharing then comes from busy slots: concurrent requests with a common prefix. To share from idle slots too, use `--no-cache-idle-slots` or `--cache-ram 0`.

**Alternatives considered:**

- **Choosing the slot by prefix in the scheduler:** this already happens through prompt similarity, but it only helps one request per slot. It does not let two concurrent requests use one computed prefix.
- **A block-level (paged) index of prefixes:** this is the general form, and it needs changes in the KV cache itself. Slot-to-slot sharing gets most of the benefit for the common case with no change below the server.

## Tests

`tools/server/tests/unit/test_cache_share_slots.py` (two slots, `--kv-unified`, `--cache-ram 0` so nothing can come from the RAM cache):

- `test_a_slot_starts_from_the_prefix_another_slot_holds`: a prompt on slot 1 extending slot 0's prompt reuses all of slot 0's prompt.
- `test_the_shared_prefix_gives_the_same_output_as_recomputing_it`: at temperature 0, the output from shared cells equals the output with the prompt recomputed (`cache_prompt: false`).
- `test_the_other_slot_keeps_its_prompt`: the source slot still holds its whole prompt afterwards.
- `test_a_busy_slot_shares_what_it_has_computed`: a request arriving while another slot is generating shares that slot's prompt.
- `test_disabled_by_default` and `test_without_a_unified_kv_cache_it_is_disabled`: no sharing without the option, and a warning and no sharing without `--kv-unified`.

```
cd tools/server/tests
LLAMA_SERVER_BIN_PATH=../../../build/bin/llama-server python -m pytest -q unit/test_cache_share_slots.py
```

On the base commit, the first, second and fourth fail; the other three pass either way. With the change, all six pass, and so do `test_completion.py`, `test_chat_completion.py`, `test_ctx_shift.py`, `test_infill.py`, `test_kv_keep_only_active.py`, `test_lora.py`, `test_slot_save.py` and `test_speculative.py`. The same files were also run with sharing forced on for every server (`LLAMA_ARG_KV_UNIFIED=1 LLAMA_ARG_CACHE_SHARE_SLOTS=1`): the only failures were five context-size tests that also fail with `LLAMA_ARG_KV_UNIFIED=1` alone, because they assume a per-slot context.

<!-- PR: https://github.com/ggml-org/llama.cpp/pull/XXXX -->
