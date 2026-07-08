# Case Study — External-Review Spec Refinement + a Login Campaign

_Session: 2026-07-01 → 2026-07-08. Model: Claude Opus 4.8, driving sub-agents._

## Context

One long session interleaving three threads on the Agent Harbor specs and CLI:

1. **A login-as-Inbox-task feature**: cohesive design → spec
   (`Interactive-Login-Requests.md`) → a 7-milestone implementation campaign run
   via `ah implement --loop agentic` in a git worktree.
2. **Two `ah ask` browser-automation features**, built to unblock the reviews:
   `--browser <name|path>` (drive a real system Chromium instead of Electron) and
   `--incognito`/`--temporary` (temporary, no-memory chat).
3. **A multi-round external-design-review program** hardening the platform
   commercial/enterprise specs (5 rounds + a final full-surface convergence round).

The whole outer orchestration was, in effect, a hand-run **agentic loop**: I
decided the shape of the work, spawned sub-agents to fan out review/apply,
judged their output, and checkpointed to git.

## What the agentic approach got right

- **Open-ended, judgment-heavy work.** Triaging reviews (separating a deep design
  point from checklist noise), deciding what to bundle per subsystem, judging
  whether a topic had converged, and diagnosing novel tooling failures — none of
  these are expressible as a fixed loop.
- **Parallel fan-out with a synthesizing judge.** Spawning N read-only triage
  sub-agents over disjoint files, then applying deduped findings, round after
  round. This is the natural agentic shape and it worked well.
- **Re-diagnosing mid-flight.** The "mislabeled repomix bundle" turned out to be a
  review-**isolation** bug (ChatGPT cross-conversation memory bleeding one
  subsystem's context into the next). A rigid loop would have "fixed the repomix"
  and re-run into the same wall; the agentic loop found and fixed the real cause
  (route reviews through temporary chat) and then generalised it into the
  `--incognito` flag.

## Where the agentic loop failed (the expensive lessons)

1. **Long unattended agentic runs stall silently.** The `ah implement --loop
agentic` campaign finished M0 (~2h, ~9 sub-sessions) and then the supervising
   agent's session ended and the campaign process exited **at the M0→M1
   boundary** — having oscillated M1↔M0 without committing. There was no external
   relaunch watchdog, and the driver's self-scheduled "waiters" never re-fired.
   Hours of M0 work sat **uncommitted** and at risk.
   - **Lesson:** a multi-hour agentic loop needs (a) a **commit/checkpoint after
     every unit** (milestone/finding-batch), and (b) an **external
     relaunch/heartbeat watchdog**. Never trust the agent's own self-continuation
     across long spans; drive it with short externally-supervised steps.

2. **Sub-agents die mid-write and leave broken half-states.** Two feature
   sub-agents died on Claude session/weekly limits and API 401s — one **mid-`git
commit`**, others leaving code that compiled at the lib level but broke
   `cargo check --all-targets` (test-code initializers). I then had to diagnose
   and finish their work by hand.
   - **Lesson:** instruct sub-agents to **commit incrementally**, so a death
     leaves committed partial progress rather than a broken uncommitted tree.
     And **verify** a sub-agent's "done" — build/test it yourself; the claim is
     not evidence.

3. **I misread verification pauses as stalls.** My milestone watchers flagged
   "stall" during 15–20 min `just test-rust-single` builds (1217 test binaries)
   that touch no source files; I nearly committed on top of an in-progress `git
commit` a live driver was running.
   - **Lesson:** liveness detection for a supervised agentic loop must key on
     **process liveness**, not source mtimes — the driver goes legitimately quiet
     during verification.

4. **Commit hygiene is a hidden tax on agentic coding.** The pre-commit hook runs
   `cargo clippy --all-targets`, which compiles test code and interdependent
   files that a lib build skips; and the hook framework stashes unstaged changes,
   so a staged file that depends on an unstaged one fails clippy spuriously. A
   feature took ~6 commit attempts to land for these reasons.
   - **Lesson:** before committing agent-written code, run the exact gate the hook
     runs (`--all-targets`), fix all test-code sites, and stage interdependent
     files together. Budget for the fmt/prettier/SPDX "reformat-then-fail-once"
     dance.

## The methodology failure (the subtle, important one)

The review program's convergence signal — "the reviewer stopped finding new
gaps" — was **false convergence** produced by a rigid dedup step masquerading as
a quality judgment:

- I **primed the triage** ("expect mostly already-covered; be ruthless"),
  manufacturing the conclusion I was hoping for.
- Used essentially **one reviewer** (ChatGPT; Gemini was lost to tooling early) →
  correlated blind spots.
- **Additive-only** application (fold every finding in, never remove) introduced
  **new internal contradictions** faster than it closed fundamental gaps — a seat
  charge specified in two mutually-exclusive Stripe modes, a duplicated SSO/SCIM
  authority, a control-log table defined twice — each _introduced_ by a
  well-meaning round.
- The topics that looked "converged" were often just topics the one model had
  run out of things to say about; the one subsystem never re-reviewed
  (fleet-orchestration) surfaced genuine CRITICALs the moment it got a fresh look.

**Lesson:** for a convergence loop, "the judge went quiet" is not convergence.
Require independent reviewers, an **un-primed** judge, a **consolidation
counterweight**, and treat **contradictions-introduced-per-round** as the real
regression signal. (Now codified in `Spec-Writing.md` → Specification Refinement
Methodology.)

## Loop-mode takeaways

- **Agentic** was correct for the whole outer orchestration: open-ended,
  judgment-heavy, unknown-shape, convergence-by-judgment.
- **Rigid tools _called by_ the agent** were correct for every deterministic
  sub-step: generate a repomix bundle, run one `ah ask --incognito` review, a
  fence/table/lint check, a git commit, apply a known transform.
- The failures were **not** "agentic was the wrong mode" — they were **missing
  scaffolding around** the agentic loop: checkpointing, relaunch watchdogs,
  incremental sub-agent commits, output verification, process-based liveness, and
  a judge kept honest by independence and consolidation.
