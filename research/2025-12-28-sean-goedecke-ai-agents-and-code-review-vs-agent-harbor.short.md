# TL;DR — Sean Goedecke on AI agents + code review vs Agent Harbor

<!-- cspell:ignore Goedecke -->

- Thesis: using coding agents well is mostly **code review**; agents can write lots of code but lack engineering judgement.
- Failure mode: agents eagerly build “big systems” (scraping pipelines, job infrastructure) unless a human pushes for simpler approaches.
- “Vibe coding” stalls because bad architecture compounds into token/time waste + codebase complexity until the agent can’t proceed.
- Best reviews are **structural**: ask what _could have been_ built, reuse existing systems, and avoid architectural dead ends (not line-by-line nitpicking).
- AH implication: productize **structural review** (review packets, reviewer agents, simplicity gates) and make steering cheap (fork/revert, best-of-N, verification-driven selection).
