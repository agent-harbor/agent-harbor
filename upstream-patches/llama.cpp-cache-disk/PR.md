# server : add a disk tier to the prompt cache (--cache-disk)

## Summary

The host-memory prompt cache (`--cache-ram`) drops its oldest state when it reaches its size or token limit. A long prompt that falls out of RAM must then be processed again in full, although writing its state to disk and reading it back costs far less than recomputing it. This matters most for long shared prefixes (system prompts, documents, agent transcripts) on servers whose RAM limit holds only a few of them.

This PR adds `--cache-disk PATH`. States evicted from RAM are written to files in `PATH` instead of being dropped. A request whose prompt is best served by one of them reads it back into RAM and restores it like any cached state. `--cache-disk-max N` bounds the directory in MiB (default 16384, `-1` for no limit, `0` to disable); the oldest files are removed first.

Nothing changes without `--cache-disk`.

## The change

All in `server_prompt_cache` (`server-slot-sched.{h,cpp}`):

- **One eviction path.** `alloc()` (making room before a new state) and `update()` (the size and token limits) both evict through a new `evict_oldest()`, which writes the state to the disk tier when there is one.
- **What stays in memory.** A disk state keeps its `server_prompt` (tokens and LoRA configuration) in memory so it can be matched. Its state data and context checkpoints are in the file.
- **File format.** A 4-byte magic and a version, then length-prefixed blocks: main state, draft state, and per checkpoint its positions and three blocks. On reading, every block length is checked against the size the file was written with. A file that is missing, short or malformed is dropped with a warning.
- **Matching.** `find_better_on_disk()` uses the same similarity rule as `find_better()`, factored into a shared `find_better_in()`. A disk state is used only when it beats both the slot's own prompt and the best state in RAM, which is cheaper to restore. `has_better()` asks both tiers, so the scheduler saves the outgoing slot state when only the disk holds a better start.
- **Restoring.** `load()` reads the disk winner back into RAM (removing its file), then restores it through the existing path. The usual limits apply to it afterwards.
- **Start-up.** The index lives in memory only, so `prompt-cache-*.bin` files left in `PATH` by a previous run are removed. Other files in the directory are left alone. If the directory cannot be created, the server warns and runs without a disk tier. The files hold the KV state of other requests' prompts and are created with the process's umask, so the directory should be one only the server's user can read. This PR doesn't force a file mode.
- **Logging.** The cache-state trace line also reports the disk tier's count and size.

`common/arg.cpp` and `common/common.h` add the two options (and their `LLAMA_ARG_CACHE_DISK` and `LLAMA_ARG_CACHE_DISK_MAX` environment variables); `tools/server/README.md` is regenerated with `llama-gen-docs`.

**Alternatives considered:**

- **Memory-mapping the states:** this would tie the format to the in-memory layout and keep file descriptors open per state, with no gain for states that are read back whole.
- **Persisting the index across restarts:** this needs the model and context parameters in the file to be safe. Starting empty keeps this PR small; a persistent index can follow on top of the same file format.
- **Reusing slot files (`/slots?action=save`):** those are explicit, per-slot and named by the client. This tier is automatic and is managed by the cache's limits.

## Tests

`tools/server/tests/unit/test_cache_disk.py` (one slot, `--cache-ram 1`, eight prompts of about 340 tokens, so the first is pushed out of RAM):

- `test_an_evicted_prompt_is_restored_from_disk`: the first prompt is written to disk, and repeating it restores it from there (`cache_n` above half the prompt).
- `test_without_a_disk_tier_the_evicted_prompt_is_gone`: the same sequence without `--cache-disk` reuses only the common prefix.
- `test_the_disk_tier_keeps_within_its_limit`: with `--cache-disk-max 1` and twenty prompts, the directory stays within 1 MiB and is not empty.
- `test_a_zero_limit_disables_the_disk_tier`: `--cache-disk-max 0` writes nothing.
- `test_files_of_a_previous_run_are_removed`: a stale `prompt-cache-*.bin` is removed at start-up, and an unrelated file is kept.

```
cd tools/server/tests
LLAMA_SERVER_BIN_PATH=../../../build/bin/llama-server python -m pytest -q unit/test_cache_disk.py
```

On the base commit, four of the five fail; the test without a disk tier passes either way. With the server change reverted but the options kept (accepted and ignored), three of the first four fail as well, as does the zero-limit test without its check. With the change, all five pass, and so do `test_completion.py`, `test_kv_keep_only_active.py`, `test_lora.py`, `test_rerank.py`, `test_slot_save.py`, `test_spec_methods.py` and `test_systemone.py`.

<!-- PR: https://github.com/ggml-org/llama.cpp/pull/XXXX -->
