# TL;DR — Mechanize (RL environments + replication training) vs Agent Harbor
- Mechanize builds RL work environments, benchmarks, and data to automate labor at scale.
- They predict RL’s “GPT‑3 moment” = massive RL across thousands of diverse environments.
- Bottleneck is creating huge volumes of automatically scoreable tasks (“model-facing task-years” scale).
- “Replication training”: spec + reference implementation; grade by behavioral equivalence.
- This is RLVR-friendly: verifiability/tests become the reward function.
- Relation to AH: mostly upstream/complementary (training/evals vs execution/orchestration).
- Shared primitives: cheap resets/branching, strong verifiers, and traceability for long runs.
- Competitive only if they ship an end-user runtime/sandbox/session platform.
- AH takeaway: make verifiability a first-class UX; treat environment engineering + eval design as moats.
