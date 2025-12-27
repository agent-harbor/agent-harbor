# Orchids (`orchids.app`) — Competitor Notes

Sources inspected:

- `https://docs.orchids.app/llms.txt` + linked Markdown docs pages (fetched `2025-12-13`)
- App-Bench leaderboard (`https://appbench.ai`, fetched `2025-12-13`)
- UI-Bench leaderboard (`https://www.uibench.ai/`, fetched `2025-12-13`)

## Positioning (per docs)

Orchids positions itself as an **AI-powered IDE** for building “apps, games, tools, websites, UI, anything” via “vibe coding” with an agent-centric workflow (`index.md`, `features/orchids-agent.md`).

## Marketing-led angles (what they lead with)

### “Best tool to build with AI” + broad scope

They lean into “build anything” positioning (apps/games/tools/websites/UI/anything) to maximize top-of-funnel relevance, then back it with concrete “production” primitives (auth, payments, deploy, analytics) (`index.md`, `quickstart.md`, feature pages below).

### “Vibe coding” → “Full IDE” (not just chat)

They frame the product as a full IDE experience (code/test/ship) rather than a chat wrapper over an editor, implying an integrated dev loop with preview and tooling (`features/full-ide.md`).

### Social proof via benchmarks

They prominently associate with third-party benchmarks and “#1” claims:

- App-Bench leaderboard shows Orchids ranked #1 with a displayed score of `76.8%` (`https://appbench.ai`; methodology notes in `competitors/app-bench.md:1`).
- UI-Bench leaderboard shows Orchids ranked #1 with rating `30.08` and displayed win rate `67.5%` (`https://www.uibench.ai/`).

### UI-first manipulation (“select” and “grab”)

They lead with “select UI element → describe change → apply”, and extend this to a built-in browser for grabbing UI elements from the web (`features/select-to-edit.md`, `features/built-in-web-browser.md`).

### “Human-like” interaction (screen + voice)

They market an agent that can “see your screen and hear your voice” (record & listen) to differentiate on interaction mode and perceived capability (`features/record-and-listen.md`).

### Full-stack “one prompt” integrations

They sell an opinionated path to “real apps” by naming specific integrations users expect: Supabase for auth/db, Stripe for payments, Vercel deployment, GitHub sync, analytics (`features/database.md`, `features/payments-stripe.md`, `features/publishing-projects.md`, `features/github-sync.md`, `features/project-analytics.md`).

### Safety + iteration speed

Checkpointing is positioned as a “restore to any user message” safety/iteration feature (`features/checkpointing.md`).

### Competitive displacement (import from rivals)

Quickstart/import explicitly lists importing from competing builders (Lovable, v0, Replit, Bolt) as well as GitHub/local, framing Orchids as a “consolidate and continue” destination (`quickstart.md`, `features/import.md`).

## Tech stack angles (what they emphasize)

These are less “framework choices” and more “stack components we integrate so your app is real”:

- **Auth + database:** Supabase (“set up auth” / “set up a database”) (`features/database.md`).
- **Payments:** Stripe (“set up payments…”) (`features/payments-stripe.md`).
- **Hosting/deploy:** one-click deploy via Vercel (`features/publishing-projects.md`).
- **Source control:** two-way GitHub sync inside the product (`features/github-sync.md`).
- **Post-deploy telemetry:** built-in analytics for deployed projects (`features/project-analytics.md`).

On the “IDE product” side (not user-app stack), they also market:

- **Integrated web browser** for “grab UI element” flows (`features/built-in-web-browser.md`), implying an embedded browser engine.
- **Screen + audio capture** for “record & listen” (`features/record-and-listen.md`).

Docs do **not** specify a canonical generated-app framework (e.g. Next.js/React vs others) or where code runs (local vs cloud), beyond the named integrations above.

## Core workflow (what’s explicitly documented)

### “Chat to build” agent

The primary UI is an “Orchids Agent” that you chat with to build projects, implement features, fix bugs, plan, and upload reference files (images/videos/etc.) (`features/orchids-agent.md`).

### Start new or import

Quickstart describes two entry points:

- Start from scratch by prompting.
- Import an existing project from local or other tools (`quickstart.md`, `features/import.md`).

Import sources called out in docs: local computer, GitHub, Lovable, v0, Replit, Bolt (`quickstart.md`, `features/import.md`).

### Deploy

Docs claim one-click deployment “via Vercel” from inside the product (`features/publishing-projects.md`).

## Differentiating product surface area (vs “chat-only” builders)

### Full IDE (integrated dev loop)

Orchids claims an “end-to-end IDE experience” where you can code/test/ship without swapping tools (`features/full-ide.md`).

### UI-first editing + web cloning

Docs emphasize UI selection and web-based inspiration flows:

- “Select to Edit”: select UI elements and describe changes; Orchids applies updates (`features/select-to-edit.md`).
- “Built-in Web Browser”: open any website and “grab any UI element” (`features/built-in-web-browser.md`).

### Checkpointing / restore

Checkpointing is positioned as “restore snapshots … to any user message” (`features/checkpointing.md`).

### Multimodal interaction (screen + voice)

“Record and Listen” claims the agent can “see your screen and hear your voice” when recording is enabled (`features/record-and-listen.md`).

## Built-in full-stack integrations (opinionated path to “production”)

Docs call out native, prompt-driven setup for:

- Auth/DB via Supabase (`features/database.md`)
- Payments via Stripe (`features/payments-stripe.md`)
- GitHub two-way sync (`features/github-sync.md`)
- Analytics for deployed projects (`features/project-analytics.md`)

## Pricing model (token-based)

Orchids documents a monthly token allotment per plan and a cap on deployed sites (`plans-and-token-usage.md`):

- Free: $0, 500k tokens/month, 1 deployed site
- Pro: $25, 2M tokens/month, 10 deployed sites, “pay as you go”
- Premium: $50, 4M tokens/month, 25 deployed sites, priority support
- Ultra: $99, 12M tokens/month, unlimited deployed sites, priority access to new features

Docs describe tokens as “roughly a single english word”, with example task costs (“Edit this button” ~100–500; “mini mario game” ~20k; “clone of airbnb …” ~30k) and note token reset is monthly (`plans-and-token-usage.md`).

## What’s missing / open questions (not in current docs snapshot)

- Execution model: local vs cloud workers; where code runs; platform support; offline mode.
- Model/provider details: which models are used; user model selection; context limits; safety/permissions.
- “Grab UI element” implementation details (DOM-to-component mapping, CSS capture fidelity, etc.).
- Privacy/security details for screen+audio recording.
- Team/collaboration, enterprise controls, audit logs, SSO, etc.
