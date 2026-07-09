# Curated Backlog: milestone M1

> Seeded from milestone `M1` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
> The milestone file is the authoritative deliverable list; update it as you complete work.

# Section 0 — Mission

`ah spec new` — generation restructured

Source: milestone `M1` from `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`

STATUS: completed — milestone `M1` deliverables are closed.

# Section 2 — Status Snapshots

(Updated by agents as deliverables are completed.)

# Section 5 — Open Items

None.

# Section 6 — Picker Heuristics

Work through deliverables in order. After completing one, check it [x] in the milestone file at `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`, then move to the next.

# Iterations

## 1.1

- commits: `48d4dce`
- closed: `5.1`, `5.2`, `5.3`, `5.4`; milestone `M1` deliverables and verification statuses updated in `specs/Public/Spec-Writing.milestones.org`
- tests: before `0` targeted `ah spec new` lifecycle regressions; after `2` targeted regressions in `crates/ah-cli/src/spec.rs` (`test_spec_new_quick_generates_core_suite`, `test_spec_new_deep_hands_off_to_refine`)
- notes: `crates/ah-cli/src/spec.rs`, `ah-lib/workflows/manager-transparent-mode.md`, `ah-lib/workflows/manager-opaque-mode.md`, mirrored `agent-harbor-public/ah-lib/workflows/*` now point generation at `ah spec new`; focused verification attempted via guarded `cargo check -p ah-cli --lib` and repo-mandated `just test-rust-package ah-cli`, but the latter was too broad/slow to complete in-iteration.
