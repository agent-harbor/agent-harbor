---
name: commercialization-research
description: Research and evaluate business/monetization options for a product with verifiable evidence discipline. Use when the user asks how a product could make money, wants competitive pricing research, a commercialization roadmap, or scrutiny of proposed business models against proven precedents.
---

## Commercialization Research — Evidence Discipline

Commercialization research produces decisions with long-lived
financial consequences from claims that are easy to get wrong (prices
change, revenue figures are rumors, "everyone knows" facts are stale).
This skill encodes the discipline that keeps such research decision-
grade and re-checkable months later.

### The verified-anchor rule

Every number that supports a conclusion — a competitor's price, a
market size, a revenue figure, a regulation deadline — carries an
explicit provenance tag at the point of use:

- **(disclosed)** — from a primary source: the company's own pricing
  page, an annual report or filing, the regulation text, a first-party
  engineering blog. Link it.
- **(estimate)** — a media report, analyst guess, or your own
  inference. Say whose estimate and why it's plausible.

An untagged number is a defect. Readers (human or agent) must be able
to tell at a glance which parts of the analysis stand on rock and
which on sand.

**Anchors rot.** Prices and fees change between research passes; a fee
can be announced and then suspended within weeks. Re-verify every
anchor against the live source before it is used in a new decision,
publication, or review round. Record the check date next to the anchor.

### Precedent-economics scrutiny

Every proposed business model must be scrutinized against the _proven
economics of the products it would disrupt or replace_ — not against
its own optimistic narrative:

1. Identify the incumbent(s) whose budget line the offer would claim.
2. Establish what customers actually pay them today (disclosed
   pricing, disclosed revenue, gross margins where public).
3. Ask: at our price, is the buyer's switch payback obvious inside one
   budget cycle? If parity-priced, what carries the differentiation?
4. Ask: did anyone try this model and fail? Name them and state the
   failure cause; check whether the same cause applies.
5. Record rejected options with reasons — a rejection register
   prevents re-litigating the same idea every quarter.

Keep a **corrections register**: when scrutiny falsifies one of your
own earlier claims, log the claim, the correction, and the source.
Failed claims are method feedback, not embarrassments to delete.

### Constraint alignment

Ground every recommendation in the organization's standing operating
constraints (team size, capital posture, ops model) — read them from
the org's specs, don't assume. For bootstrap-style organizations
(tiny human team, agent-heavy operations, profitable from day one),
apply these gates to every option:

- **Unit-economics gate**: no offering ships whose marginal cost per
  paying unit is not measured and below price; no idle/warm compute
  ahead of paid usage.
- **Cash gate**: discretionary spend (certifications, audits, paid
  listings) unlocks only from revenue of the option it serves, with an
  explicit envelope.
- **Human-hours guardrail**: any motion requiring recurring
  founder/human time (outbound sales, partner management) is scored
  against its displacement of product work; prefer self-serve and
  inbound-only motions where agentic development outpaces
  human-driven partnerships.

### Process shape

Research sub-agents use the standard prompt templates —
`ah-lib/workflows/market-research-competitive.md` (current landscape
and pricing; the competitor list you fill in is the coverage contract
you later audit the brief against) and
`ah-lib/workflows/market-research-precedents.md` (proven economics of
comparable models, failure cases mandatory) — so the evidence
discipline is in the prompt, not re-derived per session.

1. **Broad sweep**: parallel research agents, one per market angle
   (incumbent pricing, adjacent-market monetization, regulatory demand
   drivers, failed precedents, novel capability-driven models).
2. **Deep verification**: every load-bearing claim from the sweep gets
   a primary-source check before it enters the options document.
3. **Options document**: each option gets market anchors, unit
   economics, constraint-alignment verdict, and a
   proven-precedent citation or an explicit "novel — no precedent"
   flag.
4. **Adversarial scrutiny pass**: a separate pass (or agent) whose job
   is to falsify each option's economics. Findings go to the
   corrections register and the rejection register.
5. **Roadmap**: sequence surviving options by constraint fit
   (self-serve first for tiny teams), with explicit gates for when a
   simulated/planned assumption must flip to an empirical one.

All outputs are versioned spec documents in the project repo — never
private agent memory. A future session must be able to rebuild the
full decision context from the documents alone.

### Companion method

Once options produce concrete positioning artifacts (one-pagers,
pricing pages), validate them with the `blind-persona-testing` skill,
and track each offering's validation stage so simulation retires in
favor of real-world data as products launch.
