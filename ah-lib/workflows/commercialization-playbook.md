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
the stages that use them. Stages declare a capability class
([capability: ...]); which model/service/mode actually handles each
stage is the user's configuration, never this playbook's choice.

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

STAGE 2 — COMPETITIVE RESEARCH [capability: deep-research]
Using `ah-lib/workflows/market-research-competitive.md`, launch
research agents for the product category (fill the competitor list
yourself from Stage 1 — it is the coverage contract). Audit the
returned briefs against the list, re-verify every load-bearing anchor
against its live source, and write
`Research/Competitive-Landscape.md` with (disclosed)/(estimate) tags
and observation dates.

--- STAGE ---

STAGE 3 — PRECEDENT RESEARCH [capability: deep-research]
Using `ah-lib/workflows/market-research-precedents.md`, research the
proven economics of comparable business models, failure cases
mandatory. Deliverable: `Research/Business-Model-Precedents.md`.

--- STAGE ---

STAGE 3R — RESEARCH REVIEW AND EXPANSION [capability: frontier-reasoning]
Agents don't get research right on the first try. Launch, in
parallel: (a) an adversarial reviewer per
`ah-lib/workflows/research-review.md` over both Research/ briefs
(factual spot-checks against live sources, consistency with the
product's own commercial specs, missing angles, inference quality);
(b) an expansion agent hunting for monetization options and market
angles the first pass missed, grounded in the product's full
capability inventory. Apply the fixes to the Research/ briefs
(corrections register for falsified claims) and record the expansion
candidates for Stage 4. Deliverable: updated briefs + a review log
appended to each.

--- STAGE ---

STAGE 4 — COMMERCIALIZATION OPTIONS [capability: frontier-reasoning]
Write `Marketing/Commercialization-Options.md`: each option with
market anchors, unit economics, the gate it monetizes
(identity/compliance, scale/HA, hosting, dual license, support),
constraint-alignment verdict against {{CONSTRAINTS_SPEC}}, a proven
precedent or an explicit "novel — no precedent" flag, plus a
rejection register. Sequence the surviving options (self-serve first
for tiny teams).

--- STAGE ---

STAGE 5 — PERSONAS [capability: frontier-reasoning]
Write `Marketing/Personas.md`: self-contained blind-test bios (person,
scars, tools, evaluation criteria — never the desired reaction, never
the product), one primary persona per offering plus at least one
hostile generalist for public-launch pages. Include the pairing table. Then launch one reviewer sub-agent to
check the bios against the `blind-persona-testing` skill rules
(self-containment, no product leakage, scars/tools/criteria present),
offering coverage, realism, and discriminative power — and apply its
fixes before this stage is complete.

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

STAGE 7 — BLIND TEST ROUND(S) — ITERATE TO CONVERGENCE
Per the `blind-persona-testing` skill and the
`ah-lib/workflows/persona-blind-test.md` template: launch one
isolated, web-armed agent per persona × pager pairing; synthesize
`Marketing/Blind-Test-Round1.md` (scoreboard, copy doctrine,
product-findings table routed to owning specs, convergence notes,
next-round criteria).
**One round is not enough — iterate the SAME hostile buyer to
convergence.** Objections migrate in a predictable order and you fix
each layer before the next surfaces: **round 1 = strategic mis-frame**
(wrong product led, wrong buyer, category error); **round 2 = economics**
(pricing UNIT wrong, not just the number — align it to the buyer's cost
driver AND your COGS); **round 3 = contract terms** (cap, SLA teeth,
exit, tenancy). Stop when the remaining objections are _negotiation_,
not _product_ — that is convergence (the CRA arc ran 3→6→8/10). Record
each round's before/after so fixed issues are not re-reported.

--- STAGE ---

STAGE 8 — FIXES, ROLLOUT ROADMAP, AND STAGE REGISTER
Apply the unambiguous copy fixes as v2 of the one-pagers; route
product-level findings to their owning specs as [status:proposed]
decisions; write `Marketing/Rollout.milestones.org` (+ optional
narrative `Marketing/Rollout-Roadmap.md`) per the
`ah-lib/templates/Rollout-Roadmap.md` template: launch phases each
GATED by a real product-fact/artifact from the round, sequenced by
**earliest-deadline / recurring-revenue first and by buyer segment**
(not feature completeness), legal-readiness items, and the validation
stage register. Close by listing what you changed and every decision
that awaits a human owner.

--- STAGE ---

STAGE 9 — WEBSITE INFORMATION ARCHITECTURE
Write `Marketing/Website-IA.md` per the
`ah-lib/templates/Website-Information-Architecture.md` template: the
public site as the one-pagers made navigable — a page map where **every
page traces to an offering, a persona, and a pager**, one primary
conversion per page, each leading with the differentiated wedge, with
trust/pricing/proof as first-class surfaces. **No claim on the site that
isn't already in a pager or spec** (Claims firewall). Mark product-fact
gates that must be real before a page ships.

--- STAGE ---

STAGE 10 — COMMERCIAL TERMS [only for contract-stage services/managed offerings]
Where an offering is a managed service or enterprise contract (not pure
self-serve), write `Marketing/Commercial-Terms.md` per the
`ah-lib/templates/Commercial-Terms-Quote-And-SLA.md` template: pricing on
the buyer's cost-driver UNIT (aligned to COGS), a flat all-in cap below
the buyer's documented status quo, a fixed/enumerated billing-unit
definition, an SLA with real penalties + human-sign-off invariant, a
clean-exit/portability guarantee, tenancy/residency, and a paid pilot
that proves the one load-bearing execution claim. Skip this stage for
offerings that are purely self-serve/usage-metered (their terms live in
the pricing page / Website-IA).
