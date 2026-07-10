# Commercialization & Marketing — The Repeatable Process

> A guide for agents (and the humans directing them) running the
> full arc from "the software exists" to "it sells and markets
> itself." Distilled from running the process end-to-end across four
> products (Agent Harbor, IsoNim, VivaFolio, CodeTracer). It names
> **what is universal (lives in ah-lib) and what is project-specific
> (lives in the product's spec repo)** — the boundary that keeps the
> engine reusable and the fuel per-product.

## The arc (and which skill/template drives each stage)

1. **Understand** the product → `Marketing/Offering-Map.md` (per repo).
2. **Research** the market → `commercialization-research` skill +
   `market-research-competitive.md` / `market-research-precedents.md`
   templates → `Research/Competitive-Landscape.md`,
   `Business-Model-Precedents.md` (per repo).
3. **Review** the research → `research-review.md` template
   (adversarial) + an expansion pass (find missed options).
4. **Options** → `Marketing/Commercialization-Options.md` (per repo),
   with a rejection register and founder decisions.
5. **Personas** → `Marketing/Personas.md` (per repo), **gated by an
   independent persona-method review** before use.
6. **One-pagers** → `Marketing/Product-One-Pagers.md` (per repo).
7. **Blind test** → `blind-persona-testing` skill +
   `persona-blind-test.md` template → `Blind-Test-Round1.md` (per repo).
8. **Fixes + rollout** → v2 pagers, product-findings routed to owning
   specs as `[status:proposed]` decisions, `Rollout.milestones.org`.
9. **Ongoing marketing** → `marketing-operations` skill +
   `marketing-ops-cycle.md` template, run against the per-product
   `Marketing/Ops/` knowledge base.

The whole arc ships as the multi-turn
`commercialization-playbook.md`, delivered one deliverable per turn
via `ah session prompt` (Workflows.md §Multi-Turn Playbooks).

## The universal / project-specific boundary

**Universal — lives in ah-lib** (the engine; do not fork per product):

- Skills: `commercialization-research`, `blind-persona-testing`,
  `marketing-operations`.
- Workflow templates: `market-research-competitive`,
  `market-research-precedents`, `research-review`,
  `persona-blind-test`, `marketing-ops-cycle`,
  `commercialization-playbook`.
- Method rules and doctrine (evidence discipline, the stage ladder,
  the copy doctrine, the persona-method rules, the marketing-ops
  approval loop). These are _how_ the work is done and are identical
  across products.

**Project-specific — lives in the product's spec repo** (the fuel):

- `Marketing/Offering-Map.md`, `Research/*`,
  `Commercialization-Options.md`, `Personas.md`,
  `Product-One-Pagers.md`, `Blind-Test-Round*.md`,
  `Rollout.milestones.org`.
- `Marketing/Ops/` knowledge base: `Thesis.md`, `Positioning.md`
  (incl. the per-product **voice** rule), `Claims.md` (evidence
  firewall), `Do-Not-Say.md`, `Channels.md`, `Competitors.md`,
  `Campaigns/`, `FAQ.md`, `Ops-Log.md`, `tools/`.
- Founder decisions and their rationale.

Test for the boundary: if a fact would be _the same sentence_ for a
different product, it's universal (ah-lib). If it names the product,
its buyers, its prices, its channels, or its claims, it's the fuel
(product repo).

## Hard-won lessons the process encodes

These are why the templates and rules are shaped as they are:

- **Sub-agents are gatherers; judgment stays with the coordinator.**
  Encode discipline in the prompt (coverage contracts, (disclosed)/
  (estimate) tags, re-verification), then verify load-bearing outputs
  yourself. Research anchors rot — re-verify every priced/dated claim
  each round.
- **First-pass work is reliably incomplete — gate it with independent
  review + an expansion pass.** The review caught the same class of
  bug in every product: the flagship persona's criteria
  reverse-engineered from the offering's own differentiators (a
  rigged jury), and stale market facts embedded in bios.
- **The blind round's real payoff is a strategic mis-frame, not copy
  polish** (skill rule 18) — the product is usually fine; the
  positioning is aimed at lost ground. Run it before launch spend.
- **Voice is per-buyer** (skill rule 19); **metered pricing needs a
  ceiling** (skill rule 20); **audience splits must not delete a
  sibling page's headline fact** (skill rule 14).
- **Deliver long processes as multi-turn playbooks, not crammed
  prompts** — agents under-deliver on one giant prompt; one
  deliverable per turn via `ah session prompt` yields full depth
  (Workflows.md).
- **Verify a deliverable's _content_, not just that a file changed,
  before advancing a stage** — a crashed edit script can leave a file
  half-written while a commit message claims the whole change; assert
  the expected text is on disk.
- **Recover stuck sub-agents with an escalation ladder:** check
  (non-blocking) → resume-with-feedback (SendMessage / `ah session
prompt`) → narrow-restart (fresh agent scoped to the gap) →
  log-salvage (a recovery agent reads the stuck agent's transcript
  and finishes). All four were needed at least once.
- **Model/mode is the user's choice** — stages declare a capability
  class (`deep-research`, `frontier-reasoning`, `mechanical`); the
  user's config maps it to a concrete service (e.g. ChatGPT Pro /
  Gemini Deep Research). Playbooks never hardcode a vendor.
- **Capture insights in versioned specs, never private agent memory**
  — a fresh session must be able to re-run the whole process from the
  specs alone.

## Cross-references

- Skills: `commercialization-research`, `blind-persona-testing`,
  `marketing-operations`.
- [Spec-Writing.md](../../specs/Public/Spec-Writing.md) — the document
  pipeline and stage ladder.
- [Workflows.md](../../specs/Public/Workflows.md) — multi-turn playbooks.
- [Organizational-Context.md](../../specs/Public/Organizational-Context.md)
  — the `publication.approve` authority the marketing engine runs under.
