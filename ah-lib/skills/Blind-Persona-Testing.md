---
name: blind-persona-testing
description: Simulate hostile buyer reactions to product positioning artifacts (one-pagers, landing copy, pricing pages) using isolated, web-armed persona sub-agents. Use when the user wants to pressure-test messaging, evaluate product-market fit of an offer, or run a review round on marketing artifacts before any real launch — and to know when to STOP simulating and switch to real-world validation.
---

## Blind Persona Testing — Method Guide

Blind persona testing puts a positioning artifact (a product one-pager,
landing page draft, pricing table) in front of sub-agents who role-play
specific buyer personas — without access to the product's specs,
strategy documents, or the coordinator's context. Each persona judges
interest, credibility, and next actions under a realistic time budget,
exactly the way a skeptical buyer skims a page. The output is a
scoreboard, a findings list routed to copy vs product owners, and —
critically — a convergence verdict that says when simulation has told
you everything it can.

This method was developed and validated over multiple rounds on a real
product portfolio. Every rule below was learned from a failure.

### Roles

- **Coordinator** (you, or a dedicated session): designs the round,
  launches persona agents, synthesizes results, applies fixes.
- **Persona agents**: fresh sub-agents, one per persona × product
  pairing, that see ONLY their persona bio and the artifact text.

### Coordinator prerequisites

Persona agents are deliberately ignorant; the coordinator must be the
opposite. Change decisions are portfolio decisions, not copy edits — an
under-informed coordinator "fixes" a page by breaking a product
commitment or contradicting a sibling offer. Before synthesizing a
round, the coordinator must have read (not skimmed):

1. The positioning source of truth for the product portfolio.
2. The offering set and its economics (pricing anchors, unit-economics
   constraints, sequencing decisions).
3. The current artifacts under test and **all prior round reports**
   (finding regressions requires knowing what earlier rounds
   established).
4. Enough of the product specs to judge technical claims. When a claim
   is outside the coordinator's certain knowledge, route it to
   engineering review rather than guessing.

### Rules (each learned the hard way)

1. **One persona × one product per agent.** Multiple pagers in one
   prompt create halo/contrast effects between offers. Isolation also
   lets the same persona judge multiple products via independent
   instances with no cross-memory.
2. **Fresh agents every round.** No agent carries memory of a prior
   round or the strategy context; agents must NOT read repo files or be
   given links into the spec corpus.
3. **Test artifacts must be placeholder-free.** Resolve every
   benchmark/decision marker to a concrete draft value before testing
   (a reviewer reacts to a placeholder, not the offer), and strip
   internal banners from the pasted artifact text.
4. **Arm personas with web search** (a few searches, e.g. up to 4):
   they check what alternatives cost and claim, exactly as a real buyer
   skims. Forbid searching for the vendor itself when its site is not
   live — absence would dominate the judgment; they judge solely from
   the page and assume referenced pages exist.
5. **Demand hostility.** The prompt must say "be honestly skeptical the
   way real buyers are — do not be agreeable." Sub-agents drift
   agreeable without it.
6. **Persona bios describe the person, not the desired reaction.**
   Context, scars, constraints, current tools, evaluation criteria —
   never hints about the product under test.
7. **No fabricated-perfect statistics.** Detection/quality stats
   require a published frozen-baseline methodology and at least one
   honestly listed miss — or no stat at all. Web-armed personas
   demolish answer-key numbers instantly ("testing on the answer key").
8. **Engineering review before persona review.** One technically
   backwards sentence re-taints an entire honest page.
9. **One real artifact per page.** Every product page ships a
   downloadable/clickable sample (trace, report, certificate, demo).
   Personas don't upvote claims of honesty; they upvote the artifact
   that proves it.
10. **The free tier must let evaluators measure the headline claim.**
    If the number you sell is only observable on paid tiers, provide
    trial credits or fail the page.
11. **No strawman openers.** Don't lead with a competitor deficiency
    one search can falsify; lead with the differentiator.
12. **Score gates.** A page ships only if its primary persona's score
    did not degrade vs the prior round and no blocking finding
    (credibility failure, wrong ICP, false claim) is open.
13. **Market anchors rot — re-verify every priced/dated claim each
    round.** Competitor prices and fees change between rounds; a page
    that survives on accuracy dies by one rotten anchor. The
    coordinator re-checks every external price, fee, and regulation
    date against the live source before each round.
14. **One artifact per audience, not just per page.** The same factual
    sentence can be the engineer persona's most compelling element and
    the executive persona's forward-test failure. When a page serves a
    technical evaluator and a forwarding-to-decision-maker buyer,
    split it into separate artifacts, each blind-tested with its own
    persona.
15. **The flagship-persona bias is systematic — audit for it.**
    Whoever writes the offering map will reverse-engineer its
    differentiators into the primary buyer's evaluation criteria
    (observed as an identical BLOCKER across three consecutive
    product portfolios). A persona whose rubric mirrors the pitch
    cannot fail the page — the round measures the offering map's
    internal consistency, not buyer reality. Rules: criteria must be
    outcome-shaped ("time-to-understanding on an incident in code
    nobody wrote"), never mechanism-shaped ("runtime context",
    "MCP"); every primary persona carries at least two axes the
    product might genuinely fail; the persona-review gate explicitly
    diffs criteria against the offering map's differentiator list.
16. **Persona bios rot like market anchors do.** A bio that embeds a
    competitor-capability claim ("X can't do Y") is one persona web
    search away from arguing from a false world — and a win against
    a false world is invalid. The persona-review gate verifies
    embedded market facts against live sources, same as rule 13
    does for pagers.
17. **Objection migration is the convergence signal.** Rounds converge
    when objections shift from copy defects → claim defects →
    artifact/product-fact demands. Once a page's remaining objections
    all require artifacts or product decisions, further copy-only
    rounds measure noise — stop and promote per the stage ladder.
18. **The round-1 payoff is usually a strategic mis-frame, not copy
    polish** (observed identically across four product portfolios).
    A hostile outsider sees, in one skim, that the page is aimed at
    _lost ground_ while the real wedge sits buried — a framework
    selling adoption when the bet is agent-maintenance; a workspace
    selling data-custody (a graveyard category) when the wedge is
    safe-agent-edits; a debugger selling agent-autofix when the buyers
    want the autopsy. In every case the product was fine and the
    positioning was wrong. So the synthesis question is not "which
    sentences to fix" but **"is this page fighting on the wrong
    ground, and what did every persona name as the buried real
    thing?"** — that finding is worth more than all the copy edits
    combined, and it is exactly what one-time pre-launch simulation is
    for. Corollary: when 2+ personas independently quote the _same_
    buried element as most-compelling, that element is the new
    headline.
19. **Voice is per-buyer, and the wrong voice reads as a lie.** The
    same honest product needs a different register per audience: a
    non-technical founder rewards a narrative and a scar named back to
    them; a systems programmer / SRE / infra director treats narrative
    as evasion and wants **the spec — mechanism and measured numbers**
    ("lead with the spec, not my scar"; "'every language' is a
    marketing lie by construction"). Match the voice to the persona's
    world, and route a per-product "voice" rule into the product's
    marketing knowledge base (see the `marketing-operations` skill).
20. **Usage/metered pricing without a stated ceiling fails, every
    time** (found in every metered offer across the portfolio). Buyers
    love "no per-seat / pay for what you use" and then immediately
    demand a hard cap, a worst-case worked example, and the scary base
    unit named (GB-per-million-requests, CPU-hours on an emergency
    workflow). "Every rate is printed" is necessary but not
    sufficient; a meter with no cap is a liability, not a feature.
21. **Test pagers sequentially within a portfolio; propagate
    cross-cutting fixes before the next test.** Portfolio pagers share
    doctrine (trust footers, pricing model, voice, the lead-with-the-
    fresh-thing lesson). Running them in parallel makes every test
    independently re-discover the _same_ cross-cutting defect —
    wasted signal and duplicated findings (the metering-ceiling
    defect was re-reported four times this way). Instead: test one
    pager, apply its findings, then **before testing the next,
    pre-apply every already-known cross-cutting fix to it** (print
    the price, cap the meter, de-risk the trust footer, match the
    per-buyer voice, lead with the differentiated wedge). Each test
    then surfaces what is genuinely new to _that_ pager. Parallel
    testing is still fine for the very first pass of a fresh portfolio
    (to discover the cross-cutting set); after that, go sequential.

### Standard persona-agent prompt template

The canonical template is `ah-lib/workflows/persona-blind-test.md`
(placeholders: `PERSONA_BIO`, `EXTRA_ITEMS`, `ONE_PAGER_TEXT`) — use
it rather than re-deriving the prompt. For a fresh portfolio's first
pass, launch pairings in parallel; thereafter test sequentially
(rule 21). For reference, the template body:

```
Role-play exercise. Do NOT read any files. React purely as the
persona described, using only the text below plus general market
knowledge such a person would have. Be honestly skeptical the way
real buyers are — do not be agreeable.

YOU ARE: «PERSONA BIO»

You MAY use web search (up to 4 searches) exactly as this persona
would during a quick skim — e.g., to check what alternatives cost or
claim. Factor findings into your judgment and cite what you compared.
The vendor's own website is not live yet — do NOT search for the
vendor; judge it solely from the page text and assume pages it
references exist as described.

Below is one product pitch (imagine it as a landing page). Give:
1. 10-second gut reaction (one sentence)
2. Competitive check: what you searched, what you found, and where
   this offer sits vs the alternatives (price + capability)
3. Interest score 0-10
4. Under 5 minutes of attention: would you keep reading? What would
   you click first?
5. Most compelling element (quote it)
6. Biggest turn-off or red flag (quote it)
7. The ONE question you'd need answered before trying/buying
8. Price reaction (vs what you pay or would expect to pay today)
9. Verdict: what do you actually DO next (ignore / bookmark /
   forward-to-whom / trial / raise-with-team)?
```

### Synthesis procedure

1. Collect all agent outputs; write a round report containing: a
   scoreboard table (persona, score, verdict, delta vs prior round),
   cross-cutting copy doctrine, a product-level findings table routed
   to owning specs/decisions, a convergence verdict, and the
   next-round plan.
2. Apply unambiguous copy fixes as a new version of the artifact file;
   product-level findings get decision owners — they are resolved in
   product specs, not papered over in copy.
3. Persist durable doctrine into the project's persona/voice specs so
   downstream pages inherit them. **Capture learnings in versioned
   specs, never in an agent's private memory** — the method must be
   re-runnable by a fresh session from the specs alone.

### The stage ladder — when this method retires

Simulated personas are a **pre-launch instrument**. They are cheap and
catch positioning/ICP/credibility errors — but they are a model of a
buyer, and the moment real buyers are observable, real data outranks
simulation. **Simulated results never override empirical data once it
exists.** The method retires per product as it climbs:

| Stage | Product maturity                                        | Appropriate validation                                                                                         | This method's role                                                                    |
| ----- | ------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| S0    | Concept/spec only; no artifacts                         | Blind persona rounds, competitive research                                                                     | Primary instrument                                                                    |
| S1    | Artifacts exist (benchmarks, samples, demo); pre-launch | Persona rounds **with artifacts attached**; design-partner interviews (real humans, n≥3); waitlist smoke tests | Co-primary; every simulated finding gets a real-human confirmation before major spend |
| S2    | Page live, self-serve funnel running                    | Analytics funnels, A/B tests, user interviews, sales/support notes                                             | **Retired for validation**; allowed only as a cheap pre-flight draft check            |
| S3    | Established product with traffic                        | Full experimentation program                                                                                   | None                                                                                  |

Keep a stage register (derived from the rollout plan's launch state,
not separately tracked). Before proposing a persona round, check the
register: proposing a simulated round for an S2 product is an error —
run the A/B test instead.

### Cross-cutting copy doctrine (validated across personas)

- **Falsifiability is the winning move.** "Rerun our benchmarks
  yourself; a different result is a bug" is consistently the
  most-praised sentence shape. Recomputable claims beat adjectives.
- **Absolutes are the losing move.** "correct by construction",
  "never", "zero missed" draw the top red flag from every persona.
  Fix pattern: publish the boundary — a "what we don't catch/do"
  section converts the adjective into a checkable claim.
- **Hedges get detected instantly** ("typical", "on paid tiers",
  "at Enterprise tier" = quote-only in disguise).
- **Vendor trust posture is a page-level requirement**: a standard
  footer (open core, self-host escape hatch, open formats, what
  happens if the vendor disappears).
- **Mocking the buyer's current world backfires.** Empathy for the
  constraint, not contempt.
- **Honest per-segment concessions build trust**: "if a free
  alternative covers you, we'll say so" was repeatedly quoted back as
  the most credibility-building line — personas adopt it verbatim in
  their internal recommendation.
