# TL;DR — Stanford CS230 Lecture 8 (Agents, Prompts, RAG) vs Agent Harbor
- Base-model limits: domain gaps, staleness, controllability, and context/attention (“needle in a haystack”).
- Prompting wins first: clearer constraints, role/templates, reflection, few-shot alignment.
- Prefer **chains** (multi-prompt pipelines) when you need control/debug; trade quality vs latency.
- Long interactions drift; split into chapters and use explicit memory tiers (working vs archival).
- RAG = grounding + sources: embeddings → vector DB → retrieval → “answer from docs or say I don’t know”; improve with chunking/HyDE.
- “Agentic workflows” = prompts + tools/resources + memory; choose autonomy level (steps vs tools vs fully autonomous).
- Evals are mandatory: objective vs subjective; component vs end-to-end; quantitative vs qualitative; LLM judges w/ rubrics; traces make debugging possible.
- Multi-agent helps via parallelism + specialization; hierarchical “orchestrator” is UX-friendly.
- AH takeaway: couple safe long-horizon sandbox + time-travel with step-level traces, eval harnesses, and durable memory artifacts.
