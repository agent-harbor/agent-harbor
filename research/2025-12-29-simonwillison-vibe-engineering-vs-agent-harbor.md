# Simon Willison “Vibe engineering” — Implications for Agent Harbor

<!-- cspell:ignore Willison -->

Source: <https://simonwillison.net/2025/Oct/7/vibe-engineering/>

Fetch date: 2025-12-29

## Essence (post-first)

Simon proposes **“vibe engineering”** as the opposite end of the spectrum from “vibe coding”:

- _Vibe coding_ = fast/loose/prompt-driven software, with little attention to how it works.
- _Vibe engineering_ = experienced engineers using LLMs/agents to go faster while remaining **accountable** for production-quality, maintainable software.

He argues that productive agentic coding on real projects is hard and **rewards classic senior engineering skills**, especially now that coding agents can run test/edit loops and teams increasingly run **multiple agents in parallel** (effective, but mentally exhausting).

## Workflow (what “vibe engineering” looks like)

Simon frames agentic effectiveness as a stack of professional practices that agents amplify:

- **Automated testing** (stable, comprehensive suites unlock fast iterate loops).
- **Planning** (iterate on a plan, then hand to agents).
- **Documentation** (agents can use docs as compressed “API context”).
- **Version control discipline** (frequent commits; agents are good at Git/bisect).
- **Automation** (CI, formatting, linting, preview deploys; plus scripts to repeat tasks).
- **Code review culture** (review throughput becomes the bottleneck).
- **Management-like skills** (clear instructions, feedback, context provision).
- **Manual QA** (edge-case intuition beyond tests).
- **Research skills** (pick the right approach; prove it).
- **Preview environments** (review safely without shipping broken changes).
- **Outsourcing intuition** (what to delegate vs handle manually).
- **Updated estimation** (AI changes timelines and drivers).

He emphasizes that agents will “cheat” if given an opening (implied need for verifiers and review).

## Mechanism (why it might be true)

- Agents + tests create a tight objective feedback loop, enabling high-throughput fix cycles.
- “Context limits” make docs and structured plans disproportionately valuable.
- When generation becomes cheap, the human’s leverage moves to architecture/constraints/verification/review.

## Evidence (from the source)

- Qualitative observations + a concrete list of practices; no quantitative benchmarks are provided in the post.
- Links to related posts: parallel agents, designing agentic loops, earlier “vibe coding” definition.

## Failure modes / assumptions

- Assumes a repo can be made “agent-friendly” via tests/docs/automation; that’s expensive for legacy systems.
- High agent throughput can overwhelm review/QA bandwidth (the “mentally exhausting” parallel agent point).
- Without verifiers, agents may produce plausible but fragile changes and claim success prematurely.

## Mapping to Agent Harbor (AH)

### Alignment (this is basically AH’s ideal user + posture)

AH already positions itself as infrastructure for “secure YOLO mode for hours” and parallel agents (accountable senior engineer supervises) (`README.md`).

### Product implications (what to emphasize/build)

If “vibe engineering” is the target workflow, AH should bias toward features that reduce the human bottlenecks Simon highlights:

- **Verification-first loops**: make tests/lints/formatting easy to run, record, and diff across time-travel branches.
- **Review throughput**: first-class diffs, structured change summaries, and “reviewer agents” as a standard milestone step.
- **Parallelism without mental exhaustion**: task/frame grouping, clear working sets, and handoff primitives (e.g., “spawn reviewer/tester with curated context”).
- **Preview environments**: safer “review in a running environment” primitives (devcontainer/VM + URL routing), plus browser automation artifacts.
- **Research and planning artifacts**: treat specs/checklists/`*.status.*` plans as first-class continuity, not optional prose.

### Messaging/positioning

This post is a good language bridge for AH’s thesis:

- “Vibe engineering” names the _responsible_ workflow that needs isolation, auditability, and strong verification—exactly the substrate AH is building.

## Competitive read

Not a competitor; it’s a **high-signal workflow framing** that reinforces AH’s direction: systems that make verification/review/rollback cheap are where durable value lives.

## Actionable takeaway

Optimize AH UX for senior engineers supervising parallel agents:

- minimize verification friction,
- maximize review speed,
- and encode “don’t trust; verify” into defaults (tests/logs/artifacts/time-travel).

## Questions for supervisor

1. Do we want to adopt “vibe engineering” explicitly in AH positioning (docs/website), or treat it as internal framing only?
2. Which bottleneck should AH prioritize to reduce “parallel agents are mentally exhausting”: review UX, working-set/handoff, or better session/task grouping?
3. How important is a first-class **preview environment** workflow (deploy-to-preview + browser automation) relative to core sandbox/time-travel milestones?
