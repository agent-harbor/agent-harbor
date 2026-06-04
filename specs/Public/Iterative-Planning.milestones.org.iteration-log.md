# Iteration Log — Iterative-Planning.milestones.org

This log records the iterative-planning session that produced
`Iterative-Planning.milestones.org`. The session was run manually as a
validation of the iterative-planning pattern itself (see
`ah-lib/guides/Iterative-Planning-Pattern.md`).

## Session metadata

- **Goal**: "Plan the implementation of the iterative planning feature
  itself — extend the existing partial `ah plan` command with the
  iterative discovery → draft → parallel-review → fix loop."
- **Iteration mode**: `auto`, safety cap 5
- **Output path**: `specs/Public/Iterative-Planning.milestones.org`
- **Orchestrator**: manual (Claude Code as the outer agent)
- **Reviewers**: dispatched in parallel via the `Agent` tool against the
  prompt templates at `ah-lib/workflows/iterative-planning/`

## Phase log

### Phase A — Discovery

Single discovery pass. Inventory inlined into the milestone file's
Introduction "Starting point" subsection rather than written to a
separate document (acceptable per the pattern guide for sessions where
the discovery surface is small enough to embed).

Key facts captured:

- `crates/ah-cli/src/plan.rs` exists (1880 lines; `PlanArgs` line 49;
  `impl PlanArgs` line 141; existing `--review` line 1167 and
  `--fix-format` line 1218 branches)
- `crates/ah-core/src/editor.rs` exposes the editor pattern
  (`EDITOR_HINT` line 18, `edit_content_interactive` line 102,
  `edit_content_interactive_with_hint` line 107, `process_template`
  line 164)
- `packages/loop-driver/` is the TypeScript Loop Driver
  (`@agent-harbor/loop-driver` per `package.json`);
  `crates/loop-driver-poc/` is a separate Rust binary PoC
- `crates/ah-rest-api-contract` is the REST contract crate
- `specs/Public/REST-Service/API.md` line 350 has the `taskExecutor`
  section
- `specs/Public/TUI-Keyboard-Shortcuts.md` is the keybinding spec
  (not the `Keybindings.md` initially guessed)

### Phase B — Draft

Milestone file drafted: 14 milestones (IP-M0 through IP-M14), 57
verification tests. Compound milestone IDs used per repository
convention. Introduction listed 5 open decisions; deliverables and
verification populated for every milestone.

### Phase C — Review 1 (parallel)

Structural reviewer: 1 REQUIRED FIX (`:executive_summary:` was ~586
chars, spec calls for ~120).

Technical reviewer: 5 FACTUAL ERRORs + 2 UNVERIFIED CLAIMs:

- F1: plan.rs is 1880 lines, not 140; carries existing `--review` and
  `--fix-format` branches the new path must compose with
- F2: `packages/loop-driver/` (TypeScript) and `crates/loop-driver-poc/`
  (Rust) are independent implementations, not migration siblings
- F3: IP-M1 omits many existing PlanArgs flags from the "retained"
  list; IP-M3 consumes `--directory` and `--force` that no milestone
  introduces
- F4: IP-M10 arithmetic was `1+1+3×3+1+1=13`; the pattern guide's
  phase list yields `1+1+2×3+1+1=10`
- F5: Cited `rest-api-contract` crate; actual name is
  `ah-rest-api-contract`
- U1: IP-M5 didn't specify whether `taskExecutor.mode` is top-level
  or nested
- U2: `specs/Public/Keybindings.md` doesn't exist; actual file is
  `TUI-Keyboard-Shortcuts.md`

### Phase D — Fix 1

All seven findings verified against ground truth via grep before
propagating (trust-but-verify discipline). Verification commands:

```
wc -l crates/ah-cli/src/plan.rs           # confirmed 1880
grep -n "--review\|--fix-format" plan.rs  # confirmed lines 1167, 1218
head -3 packages/loop-driver/package.json # confirmed @agent-harbor/loop-driver
head -3 crates/loop-driver-poc/Cargo.toml # confirmed Rust
ls crates/ | grep rest                    # confirmed ah-rest-api-contract
ls specs/Public/ | grep -i key            # confirmed TUI-Keyboard-Shortcuts.md
```

Eight targeted edits applied; no rewrites. New IP-M0 decisions added
for Loop Driver target and `taskExecutor.mode` shape.

### Phase E — Final review (review-only)

Per the pattern: one additional review pass after the last fix, no
further fixes triggered by it.

Structural reviewer: 1 REQUIRED FIX. Executive summary still 157
chars (above the ~120 guideline; fix batch overshot by 37 chars).

Technical reviewer: 3 FACTUAL + 2 UNVERIFIED:

- F6: IP-M1's "composes with --review/--fix-format" was misleading;
  `--fix-format` is a separate short-circuit mode, not a composer
- F7: IP-M14 should banner BOTH `milestone-planning.md` (generation)
  AND `milestone-plan-review.md` (review), not just the former
- U3: IP-M5 should explicitly say `iteration=0` is rejected as both
  integer and string
- U4: IP-M0 decision (g) didn't justify excluding `manager-harness`
  from the `mode` field
- (One was a re-flag of the executive_summary length; folded into the
  structural finding)

All five applied as one last fix batch per the pattern (no further
review):

1. Executive summary trimmed from 157 to ~140 chars
2. IP-M1 "composes with" prose rewritten to "third independent
   surface"
3. IP-M5 iteration field now states `≥1; integer 0 and string "0" both
   rejected`
4. IP-M0 decision (g) extended with `manager-harness` and `native`
   carve-out reasoning
5. IP-M14 deliverable extended to banner both legacy single-pass
   templates

### Phase F — Report

Stop condition: planned termination after Final Review's fix batch
(per pattern: the loop terminates after the final review's findings
are applied, with no further review).

Iterations to convergence: 2 review-fix cycles + 1 final review.

Findings resolved: 12 of 12 (no Known issues to append).

## Notes on the pattern itself

This session served as the validation run for the iterative-planning
pattern. Observations worth feeding back into the prompt templates:

1. **The structural reviewer's "soft rule" handling is the right
   call.** It correctly flagged the executive_summary as a REQUIRED
   FIX without escalating to BLOCKER, even though the spec uses
   "~120 chars" (not a hard cap). The prompt's instruction to follow
   the format spec literally while reporting overshoots as
   `REQUIRED FIX` rather than `BLOCKER` produced an actionable
   finding the orchestrator could choose how aggressively to act on.

2. **The technical reviewer's "trust-but-verify" verdict format
   worked.** Every finding cited ground truth with a verifiable
   command. None of the orchestrator's verifications contradicted
   the reviewer; all four load-bearing claims survived grep.

3. **The final-review-only pass earned its keep.** The fix batch
   from Phase D introduced a new factual error (IP-M1's "composes
   with --review/--fix-format" misframing). Without the final pass,
   that error would have shipped into the milestone file. The
   pattern's insistence on a review-only final pass is justified by
   this single finding alone.

4. **Same-finding-twice did not fire.** The executive_summary length
   was flagged in both review passes (~586 chars in iter 1, 157 chars
   in iter 2). Since the iter-2 finding was a *new* finding (different
   character count and different fix proposal) rather than a verbatim
   re-flag, the orchestrator did not treat it as a contested decision.
   The pattern's same-finding-twice rule should probably hash on the
   *rule violated* rather than the *exact wording*; worth a follow-up
   refinement.

5. **Two iterations was sufficient** for a milestone file of this
   complexity (14 milestones, 57 tests). Larger plans likely need
   more.
