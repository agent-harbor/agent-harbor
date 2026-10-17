# Prompt-Cache Lifetime and Resume Cost

This directory holds the evidence behind the cache-warmth model of
[Inbox Prioritization](../../../specs/Inbox-Prioritization.md). For each provider
surface it records how long a cached prompt prefix stays usable after the last
request, what a warm and a cold resume cost, and whether an observer of the traffic
can predict the expiry. The normative summary, one row per surface, is in
[Prompt Caching → Cache Lifetime by Surface](../../../specs/3rd-Party-Agents/Prompt-Caching.md#cache-lifetime-by-surface).

All four dossiers were researched on 2026-10-13 from provider documentation and
source code. No live inference was run for them. Every claim carries an evidence
label and a source.

| Dossier                                                         | Surfaces                                                                                                     |
| --------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| [Anthropic](Anthropic.md)                                       | Claude API, Bedrock and Vertex (Claude models), Claude Code on a subscription and on an API key              |
| [OpenAI, Azure, xAI, Groq](OpenAI-Azure-xAI-Groq.md)            | OpenAI API (GPT-5.6+ and older), Codex on a ChatGPT plan, Azure OpenAI and Foundry, xAI, Groq                |
| [Google and other model APIs](Google-and-Other-Model-APIs.md)   | Gemini API, Vertex AI, Gemini CLI, Antigravity, DeepSeek, Alibaba Model Studio, Kimi, Z.ai, MiniMax, Mistral |
| [Routers, subscriptions, local](Routers-Subscriptions-Local.md) | OpenRouter, GitHub Copilot, Cursor, Amp, Z.ai and Kimi plans, Qwen Code, Bedrock Nova, local inference       |
| [Fork keep-warm](Fork-Keep-Warm.md)                             | Whether a fork's turn keeps its stopped parent's cache warm, per surface and agent                           |

## Experiments

Controlled live runs on the user's subscriptions, 2026-10-13 and 2026-10-14:

- [Fork Keep-Warm](Fork-Keep-Warm.md) — whether a fork's turn keeps its parent's
  cache warm, per agent and surface (desk study, updated with the results below).
- [Claude Code](Claude-Code-Fork-Keep-Warm-Experiment.md) — a process fork keeps
  the parent warm; forks write 1-hour entries on a subscription.
- [Codex](Codex-Fork-Keep-Warm-Experiment.md) — only the ephemeral fork reads the
  parent's prefix; keep-warm is unreliable; the plan's cache lasts 3 to 6 minutes.
- [Antigravity](Antigravity-Cache-Experiment.md) — Gemini Flash requests almost
  never hit the cache; Claude models through the same CLI do.

## What has not been measured

These dossiers are `docs_only` and `source_only` in the vocabulary of the
[Active Proxy evidence rules](../Active-Proxy/README.md#evidence-rules). The
following need a controlled experiment before the cache-warmth model treats them as
more than defaults:

- The lifetime on surfaces that publish none: xAI, Gemini implicit caching, Z.ai,
  Mistral, MiniMax passive caching, Kimi K2, Alibaba implicit caching.
- Codex on a ChatGPT plan: the exact lifetime between 3 and 6 minutes, whether it
  differs by model, and how cached tokens count against the included limits.
- Claude Code on a subscription: a capture showing `"ttl":"1h"` on the wire (the
  repo's fixtures were recorded with an API key and carry the 5-minute default).
- OpenRouter: whether an Anthropic 1-hour cache misses after 10 idle minutes when
  sticky routing lapses.
- Antigravity: whether its "work done" quota discounts cached tokens, and whether
  Gemini caching hits on large sessions (it did not on small ones; see the
  [Antigravity experiment](Antigravity-Cache-Experiment.md)).
