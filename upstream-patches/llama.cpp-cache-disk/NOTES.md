# NOTES (for us only, not published)

- **Series position:** patch 2 of 4 in the llama.cpp patch series (Inference-Node.md § The llama.cpp patch series; IN-AREQ12's evict-and-reload through host storage). Approved by Zahary Karadjov, 2026-11-29 (questions 12 and 14).
- **Base:** ggml-org/llama.cpp master db1165480c21 (2026-11-29). Cut on the base alone, so it is **standalone**: it does not need patch 1, although SERIES.md had planned it on top of it.
- **With patch 1:** the two conflict in server-slot-sched.{h,cpp} (both edit find_better, has_better and load). Our fork branch `series-1-2` carries this patch, then patch 1 re-applied on it (commit 9722c6412 in the scratch clone). Its resolution threads the namespace through find_better_in, prompt_baseline and find_better_on_disk, so a state on disk is restored only for its own namespace. It adds test_a_disk_state_is_restored_only_for_its_cache_namespace, which fails without the namespace check in find_better_in. Whichever of the two PRs merges second upstream must carry that resolution and its test.
- **Evidence** (nixos-ci-bare-003, CPU build of llama-server, 2026-11-29):
  - with the patch: test_cache_disk.py 5/5. With test_completion, test_kv_keep_only_active, test_lora, test_rerank, test_slot_save, test_spec_methods and test_systemone: 182 passed, 3 skipped, 1 failed (commit e4828932d). The failure is test_completion_stream_with_openai_library_stops, whose Phi-3.5-mini model was never downloaded and which cannot start offline; it is unrelated (same as patch 1).
  - without the server change (options kept, ignored): 3 of the first 4 fail; the no-disk-tier test passes either way. The zero-limit test fails without its `disk_limit_mib == 0` check.
  - the combination (series-1-2): test_cache_disk.py and test_cache_namespace.py, 10/10.
- **A bug found while testing:** the first version wrote to disk only from update(); alloc()'s make-room loop, the common eviction path, still dropped states. Both now go through evict_oldest().
- **Not yet carried in the node's build.** Same as patch 1: the node runs llama.cpp 8983, before the server-slot-sched refactor.
- **Security note for the node:** the files hold KV state, i.e. a recoverable form of other tenants' prompts. The node must point --cache-disk at a directory only the engine's user can read, on local storage, and the node's own tests should check its mode.
- **Submission:** submit-prepared-pr by the operator, after a reviewer's --approve. Nothing has been sent upstream.
