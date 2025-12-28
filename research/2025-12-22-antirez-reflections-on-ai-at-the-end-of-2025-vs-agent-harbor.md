# antirez “Reflections on AI at the end of 2025” — Implications for Agent Harbor

Source: https://antirez.com/news/157

This note summarizes antirez’s main claims (post-first), then maps them to Agent Harbor (what’s useful, what to watch, and what it implies about our thesis).

## Post-first: what antirez is trying to convey

### Core claims (high signal)

1) **RL with verifiable rewards removes a key “scaling is limited by tokens” constraint**
- The post argues “we’re not limited by the number of tokens we have” because **reinforcement learning with verifiable rewards** can keep driving progress in domains with clear reward signals.
- Example given: improving a program for speed can, in principle, provide a very clear reward signal for a long time; he expects **RL applied to LLMs** to be “the next big thing”.

2) **Chain-of-thought (CoT) as search + learned token-by-token convergence**
- CoT helps because it acts like (a) sampling/search over internal representations after relevant concepts are brought into context, and (b) with RL, the model can learn to place tokens that change the internal state to converge on useful outputs.

3) **AI-assisted programming adoption crossed the “worth it” threshold**
- Programmer resistance dropped; even with mistakes, ROI is good enough that many skeptics use LLMs.
- He frames a split between using LLMs as “colleagues” (chat/web interface) vs “independent coding agents”.

4) **Benchmarks/claims about “LLM nature” have shifted, but the underlying model is still next-token**
- He pushes back on narratives that CoT “changed the nature” of LLMs: it’s still next-token prediction, token after token.
- Notes ARC feels less “anti-LLM” now (small specialized models + large CoT-heavy models show strong results).

5) **Meta note**
- Ends with a view that the fundamental challenge for the next decades is avoiding extinction (existential risk), i.e., capability progress is not the only axis.

## Mapping to Agent Harbor

### Why this reinforces AH’s direction

1) **RLVR implies “verifiers” become the center of capability and workflow**
- If RLVR keeps amplifying code capabilities, the practical winners will be systems that:
  - define what “good” means (tests/benchmarks/contracts),
  - run verification tight loops cheaply and safely, and
  - keep outputs auditable.
- This directly matches AH’s SDD posture: tests-as-spec + iterate-to-green.

2) **Longer loops (CoT + RLVR + test-time compute) increase the need for safe autonomy scaffolding**
- If models do longer internal/external search, they will run longer tool loops.
- AH’s sandboxing + anti-halting + time-travel/branching are exactly the “control surfaces” that make long runs usable even when failures remain jagged.

3) **“Colleague vs agent” maps to an autonomy slider**
- AH should support both:
  - interactive workflows (“colleague” mode) and
  - autonomous runs (“agent” mode),
  with the ability to intervene precisely (time-travel forks) rather than restarting from scratch.

### Actionable takeaways for AH (concrete)

- Treat **performance** as a first-class verifier when relevant: RLVR-style improvements will target objectives like speed/cost; correctness-only testing is not enough for many repos.
- Make it cheap to attach and replay verifiers (tests, lint, perf benches) inside sessions and across OSes, so “reward signals” are always available to the agent.

## Competitive read

This post is not a product competitor; it’s a capability + workflow forecast. The strategic implication for AH is that as RLVR makes agents stronger in verifiable domains, the value shifts even more to:

- the quality of verifiers (tests/benchmarks),
- the quality of environment isolation,
- and the quality of observability + rollback.

