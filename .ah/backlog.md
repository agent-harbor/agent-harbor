# Curated Backlog: milestone M3

> Seeded from milestone `M3` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
> The milestone file is the authoritative deliverable list; update it as you complete work.

# Section 0 — Mission

Reviewer diversity + isolation + on-topic verification

Source: milestone `M3` from `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`

STATUS: in_progress — work on the deliverables listed in Section 5.

# Section 2 — Status Snapshots

(Updated by agents as deliverables are completed.)

# Section 5 — Open Items

## 5.1 `crates/ah-cli/src/spec.rs` now carries the reviewer-spec CLI surface (`--reviewers`, `--with-agents`, `--only-agents`) plus persona prompt wiring, clean-round ≥2-distinct-reviewer gating, and agent web-research prompt augmentation; next layer is compile/serial-target verification plus any fixups the ah-cli test build exposes

From milestone `M3` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Mark [x] in the milestone file when done.
Leverage: high.

## 5.2 Query modality knob (`--deep-research` | `--deep-think` | `--instant`, default deep-research), orthogonal to reviewer identity

From milestone `M3` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Mark [x] in the milestone file when done.
Leverage: high.

## 5.3 All reviews run in an isolated session (browser `--incognito` temporary chat, or a fresh local-agent session); refuse a convergence claim from a single reviewer

From milestone `M3` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Mark [x] in the milestone file when done.
Leverage: high.

## 5.4 Per-review on-topic verification: reject + retry any review whose output references the wrong subsystem (topic-keyword / wrong-bundle check)

From milestone `M3` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Mark [x] in the milestone file when done.
Leverage: high.

## 5.5 `{{REVIEWER_PERSONA}}` slot populated per persona reviewer

From milestone `M3` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Mark [x] in the milestone file when done.
Leverage: high.

## 5.6 Finish the targeted M3 verification loop for `crates/ah-cli/src/spec.rs`: get `cargo check -p ah-cli --tests` clean, then run `just test-rust-single` serially for `test_refine_requires_two_distinct_reviewers`, `test_refine_rejects_off_topic_review`, `test_reviews_run_isolated`, and `test_refine_modality_passthrough`

From milestone `M3` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Do this before marking any M3 deliverable [x].
Leverage: high.

# Section 6 — Picker Heuristics

Work through deliverables in order. After completing one, check it [x] in the milestone file at `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`, then move to the next.

# Iterations

## 1.1

- commits: `06b0f32`, `039ab8015` (`crates/ah-cli/src/spec.rs`, `.ah/backlog.md`)
- closed: partial implementation for `5.1` landed in `crates/ah-cli/src/spec.rs`; added reviewer-spec parsing, persona prompt population, isolated per-review dispatch, off-topic retry, and the four milestone-named tests.
- tests: before `0/4` targeted M3 tests run in this session; after `0/4` completed yet because `cargo check -p ah-cli --tests` / `just test-rust-single ...` are still build-bound and not finished cleanly in this session.
- new issues: serial verification is still required; avoid parallel `just test-rust-single ...` runs because the workspace build/test lock contention obscures signal.
