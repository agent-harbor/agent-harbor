# server : add cache_namespace so cached prompts are reused per namespace

## Summary

A server shared by several clients reuses cached state across all of them: a slot's previous prompt (`cache_prompt`) and the host-memory prompt cache (`--cache-ram`). One client's request can therefore reuse another client's prefix. That reuse is visible in `timings.cache_n`, in `usage.prompt_tokens_details.cached_tokens` and in the time to first token, so it tells a client whether someone else sent a given prefix.

This PR adds an optional per-request string, `cache_namespace`. Cached state is reused only by requests with the same namespace. Requests without one share the default (empty) namespace, so nothing changes for them.

## The change

The namespace follows the prompt the way its LoRA configuration already does:

- `server_prompt` carries `cache_ns`, which follows the state to the prompt cache and back (`server-slot-sched.h`).
- `server_prompt_cache::find_better` skips states of another namespace, and counts the slot's own state as empty when it belongs to another one, exactly as it does for another LoRA configuration. `alloc` neither merges nor drops states across namespaces.
- `server_slot_sched::select` doesn't pick a slot by prompt similarity when the slot's state belongs to another namespace.
- `launch_slot_with_task` clears a slot launched for another namespace, so not even the common prefix is reused.
- The request field is declared in `server-schema.cpp` like the other per-request fields.

Slot files don't store the namespace yet, as they don't store the LoRA configuration either (the existing TODO in `server_prompt`).

**Alternatives considered:**

- **Mixing the namespace into the token comparison (a salt):** this would have touched every prefix comparison.
- **One namespace per slot:** this would tie namespaces to `--parallel`.

Following the LoRA path keeps the change small and in the places that already decide whether a state may be reused.

## Tests

`tools/server/tests/unit/test_cache_namespace.py` (one slot, `--cache-ram 100`):

- `test_same_namespace_reuses_the_prefix`: a repeated prompt in one namespace reuses the prefix.
- `test_another_namespace_reuses_nothing`: the same prompt in another namespace reuses nothing (`cache_n == 0`).
- `test_the_prompt_cache_keeps_namespaces_apart`: a state moved to the prompt cache is never restored for another namespace, and is restored for its own.
- `test_no_namespace_behaves_as_before`: requests without a namespace reuse as before, and don't share the default namespace with a named one.

```
cd tools/server/tests
LLAMA_SERVER_BIN_PATH=../../../build/bin/llama-server python -m pytest -q unit/test_cache_namespace.py
```

On the base commit, three of the four fail; the same-namespace test passes either way. With the change, all four pass, and so do `test_kv_keep_only_active.py`, `test_lora.py`, `test_slot_save.py` and `test_completion.py`.

<!-- PR: https://github.com/ggml-org/llama.cpp/pull/XXXX -->
