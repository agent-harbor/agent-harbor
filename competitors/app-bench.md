# App-Bench (`appbench.ai`) — Benchmark Notes

<!-- cspell:ignore appbench -->

Sources inspected (fetched `2025-12-13`):

- Overview page (`https://appbench.ai/`)
- Full analysis / methodology (`https://appbench.ai/blog`)
- Public prompt+rubric example repo `AfterQuery/appbench.ai-docs` @ `678a9a65632e3f146efcd879074e52f0c0e9622e` (cloned to `/tmp/appbench_docs_repo`)
- Dataset listing (Hugging Face): `https://huggingface.co/datasets/AfterQuery/App-Bench`

## What it is

App-Bench is a benchmark for **AI-driven web app builders** (web “prompt-to-app” platforms and CLI/IDE coding agents) focused on whether they can **one-shot generate full-stack web applications** that match explicit functional requirements.

It’s meant to measure “build an app” capability (auth + DB + realtime + integrations) rather than isolated algorithmic tasks.

## Tasks (6 full-stack apps)

Each task is a complete app spec in an “economically important domain” with 20–40 binary-scored requirements.

From `https://appbench.ai/`:

- Financial Dashboard (Bloomberg-like): realtime stocks, charts, news, AI chat w/ web search, public realtime forum.
- Hospital Dashboard: multi-role (admin/nurse/physician), realtime bed status, presence, alerts, shared chat.
- Legal Assistant: AI assistant w/ RAG over documents, voice dictation, @-references, web search.
- Pharmacy System: patient+pharmacist roles, inventory+orders, private realtime messaging, notifications.
- Drawing Game: multiplayer drawing, realtime canvas sync, lobbies, scoring, replays.
- Rental Booking: Airbnb-like marketplace, booking flow w/ payments, media uploads.

## Prompt format (what tools receive)

Each prompt includes:

- A short app description.
- A constraint like: **no follow-up questions**; tool must pick all technical decisions.
- A numbered list of functional requirements (each maps to one rubric point).
- Note that API keys will be provided if the tool requests them.

Example prompt + rubric are published in `AfterQuery/appbench.ai-docs` (Financial Dashboard).

## Evaluation / scoring (how it’s graded)

From `https://appbench.ai/blog`:

- **3 attempts per tool per task**, **best run counts**.
- **One-shot generation**: no iterative debugging, no “fix probes”, no step-by-step assistance during generation.
- **Human grading**: 2 experienced full-stack developers manually test each deployed app against the rubric.
  - Disagreements are re-evaluated to reach consensus.
- **Binary scoring**: each rubric item is **pass (1) / fail (0)**, no partial credit.
- Total score is sum across all apps’ rubric items; reported score is total earned / total possible.
- Scale cited: **151 rubric items** across the 6 apps; with 3 attempts × 10 tools → **4,530 pass/fail judgments**.

## Standardized setup (coding assistants vs web builders)

From `https://appbench.ai/blog`:

- **Coding assistants**:
  - Given a pre-initialized **Next.js** project template.
  - Run in isolated Docker containers with Node.
  - Supabase URL + keys provided; other service creds provided on request (Stripe, Resend, etc.).
- **Web builders**:
  - No starter template; builders deploy to their own infra.
  - Supabase + other service creds provided on request if needed.

## Why this benchmark matters for “single complex task” evaluation

App-Bench tasks are “capstone-style”: each is a single multi-feature app that forces long-horizon planning, integration work, and correctness across many requirements.

Main limitation: scoring is **manual**, so it’s expensive to reproduce at scale unless you build automated acceptance tests (E2E + API checks) for the rubric items.

## Notes for Agent Harbor leverage

If we want a similar benchmark but cheaper to run:

- Use a single “capstone” prompt + starter repo + **hidden Playwright/DB-based acceptance tests** mapping to rubric points.
- Score “pass if all tests pass” + telemetry (time, tool calls, cost) instead of manual grading.
