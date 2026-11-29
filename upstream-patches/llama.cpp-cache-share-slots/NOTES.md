# NOTES (for us only, not published)

- **Series position:** patch 3 of 4 in the llama.cpp patch series (Inference-Node.md § The llama.cpp patch series; IN-AREQ12's prefix reuse and fan-out of forks). Approved by Zahary Karadjov, 2026-11-29 (questions 12 and 14).
- **Base:** ggml-org/llama.cpp master db1165480c21 (2026-11-29). Standalone, like patch 2.
- **With patches 1 and 2:** the fork branch `series-1-2-3` (scratch clone, d41ff4435) is patch 2, then patch 1 (resolved, see llama.cpp-cache-disk/NOTES.md), then this patch. It applies without a conflict, but on its own **it would share cells across namespaces**, so the series commit adds a `prompt.cache_ns` comparison in share_prefix_from_other_slot and test_a_prefix_is_shared_only_within_its_cache_namespace (red without the check). Whichever of patches 1 and 3 merges second upstream must carry that check and test. All three test files pass together: 17/17.
- **Evidence** (nixos-ci-bare-003, CPU build, 2026-11-29):
  - with the patch: test_cache_share_slots.py 6/6. With the eight other files listed in PR.md: 153 passed, 2 skipped, 1 failed (test_completion_stream_with_openai_library_stops: its model cannot load offline, unrelated, as in patches 1 and 2).
  - without the share call: 3 of 6 fail (shared prefix, same output, busy slot).
  - sharing forced on everywhere (env): 149 passed; the 5 extra failures (test_ctx_shift x3, test_context_size_exceeded x2) are the same with LLAMA_ARG_KV_UNIFIED=1 alone.
- **Not covered by a test:** the seq_pos_max cap during another slot's prompt processing (the busy-slot test shares while the other slot is generating, not prefilling). The cap is what keeps that case correct; a test needs a way to pause a slot mid-prefill.
- **For the node:** the fleet's Qwen3.6 is hybrid, so this patch does not apply to it; patch 4 (hybrid models: sharing from context checkpoints) is what the fleet needs. Non-hybrid models on the node benefit now.
- **Submission:** submit-prepared-pr by the operator, after a reviewer's --approve. Nothing has been sent upstream.
