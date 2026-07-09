Run the commercialization process for {{PRODUCT_NAME}}. Its specs
repo is at {{SPECS_DIR}}; all outputs go there under `Marketing/`
(and `Research/` where noted). Operating constraints (team size,
capital posture) are defined in {{CONSTRAINTS_SPEC}} — read them
before any recommendation.

This is a MULTI-TURN playbook (see Workflows.md §Multi-Turn
Playbooks): stage prompts are delivered to your session one at a time
via `ah session prompt` — you only ever see the current stage, and the
next arrives after your deliverable lands. Each stage produces exactly
ONE deliverable. Do not run ahead to later stages. Load the
`commercialization-research` and `blind-persona-testing` skills before
the stages that use them.

STAGE 1 — PRODUCT UNDERSTANDING (this turn)
Read the product's specs, README, and any existing commercial/pricing
documents until you can state, without hedging: what the product does,
what is genuinely differentiated (with the mechanism, not adjectives),
what is open vs commercial today, and who the plausible buyers are.
Deliverable: `Marketing/Offering-Map.md` — the offering set (existing

- candidate), each with its capability basis, its open/commercial
  boundary, and the evidence you'd need to sell it. List the specs you
  read; a future coordinator must be able to rebuild your context from
  this file.

--- STAGE ---

STAGE 2 — COMPETITIVE RESEARCH
Using `ah-lib/workflows/market-research-competitive.md`, launch
research agents for the product category (fill the competitor list
yourself from Stage 1 — it is the coverage contract). Audit the
returned briefs against the list, re-verify every load-bearing anchor
against its live source, and write
`Research/Competitive-Landscape.md` with (disclosed)/(estimate) tags
and observation dates.

--- STAGE ---

STAGE 3 — PRECEDENT RESEARCH
Using `ah-lib/workflows/market-research-precedents.md`, research the
proven economics of comparable business models, failure cases
mandatory. Deliverable: `Research/Business-Model-Precedents.md`.

--- STAGE ---

STAGE 4 — COMMERCIALIZATION OPTIONS
Write `Marketing/Commercialization-Options.md`: each option with
market anchors, unit economics, the gate it monetizes
(identity/compliance, scale/HA, hosting, dual license, support),
constraint-alignment verdict against {{CONSTRAINTS_SPEC}}, a proven
precedent or an explicit "novel — no precedent" flag, plus a
rejection register. Sequence the surviving options (self-serve first
for tiny teams).

--- STAGE ---

STAGE 5 — PERSONAS
Write `Marketing/Personas.md`: self-contained blind-test bios (person,
scars, tools, evaluation criteria — never the desired reaction, never
the product), one primary persona per offering plus at least one
hostile generalist for public-launch pages. Include the pairing table.

--- STAGE ---

STAGE 6 — ONE-PAGERS
Write `Marketing/Product-One-Pagers.md`: one self-contained pitch per
offering. Placeholder-free (draft values allowed, marked as draft in
a header banner personas never see). Apply the copy doctrine from the
`blind-persona-testing` skill (falsifiable claims, published
boundaries, no absolutes, no strawman openers, trust footer, honest
free-tier measurability). Run your own engineering review of every
technical claim before the pagers are considered test-ready.

--- STAGE ---

STAGE 7 — BLIND TEST ROUND
Per the `blind-persona-testing` skill and the
`ah-lib/workflows/persona-blind-test.md` template: launch one
isolated, web-armed agent per persona × pager pairing; synthesize
`Marketing/Blind-Test-Round1.md` (scoreboard, copy doctrine,
product-findings table routed to owning specs, convergence notes,
next-round criteria).

--- STAGE ---

STAGE 8 — FIXES, ROLLOUT, AND STAGE REGISTER
Apply the unambiguous copy fixes as v2 of the one-pagers; route
product-level findings to their owning specs as [status:proposed]
decisions; write `Marketing/Rollout.milestones.org` (launch phases,
artifact gates from the round report, legal-readiness items, and the
validation stage register per the stage ladder). Close by listing
what you changed and every decision that awaits a human owner.
