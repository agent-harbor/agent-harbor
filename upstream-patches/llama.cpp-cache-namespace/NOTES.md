# NOTES (for us only, not published)

- **Series position:** patch 1 of 4 in the llama.cpp patch series (Inference-Node.md § The llama.cpp patch series; IN-AREQ12's tenant isolation). Approved by Zahary Karadjov, 2026-11-29 (questions 12 and 14).
- **Base:** ggml-org/llama.cpp master db1165480c21 (2026-11-29). The change follows the LoRA cache-isolation path upstream added in server-slot-sched.
- **Evidence** (nixos-ci-bare-003, CPU build of llama-server, 2026-11-29):
  - with the patch: test_cache_namespace.py 4/4. With test_kv_keep_only_active, test_lora, test_slot_save and test_completion: 80 passed, 2 skipped, 1 failed. The failure is test_completion_stream_with_openai_library_stops: its server cannot start offline, because its model (Phi-3.5-mini) was not downloaded in the session; it is unrelated.
  - without the patch (base): 3 of 4 fail (another_namespace, prompt_cache_keeps_namespaces_apart, no_namespace_behaves_as_before).
- **Not yet carried in the node's build.** The node runs llama.cpp 8983, where this code lived in server-task.cpp before upstream's server-slot-sched refactor. Carrying the series means moving the node's llama.cpp to a release past db1165480 first (the series' rebase cadence).
- **Related upstream issue:** 27148 (a RAM-cache cross-conversation restore). This patch does not fix it, but it bounds any such restore to one namespace.
- **Submission:** submit-prepared-pr by the operator, after a reviewer's --approve. Nothing has been sent upstream.
