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

## 5.1 `crates/ah-cli/src/spec.rs` reviewer-diversity/isolation work is build-clean again after fixing the targeted test closure captures and narrowing `test_reviews_run_isolated` to assert isolation on review dispatches only; next layer is completing serial targeted verification under the repo test harness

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

## 5.7 Finish the remaining M3 harness verification from a warmed cache / non-contended window: `just test-rust-single test_reviews_run_isolated` and `just test-rust-single test_refine_modality_passthrough` were still spending this session in shared prerequisite builds or lock waits before producing a clean targeted verdict

From milestone `M3` in `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`.
Keep `M3` unmarked until both targeted tests are clean through the official harness.
Leverage: high.

# Section 6 — Picker Heuristics

Work through deliverables in order. After completing one, check it [x] in the milestone file at `/home/zahary/ah/ah-in-the-browser/agent-harbor/specs/Public/Spec-Writing.milestones.org`, then move to the next.

# Iterations

## 1.1

- commits: `06b0f32`, `039ab8015` (`crates/ah-cli/src/spec.rs`, `.ah/backlog.md`)
- closed: partial implementation for `5.1` landed in `crates/ah-cli/src/spec.rs`; added reviewer-spec parsing, persona prompt population, isolated per-review dispatch, off-topic retry, and the four milestone-named tests.
- tests: before `0/4` targeted M3 tests run in this session; after `0/4` completed yet because `cargo check -p ah-cli --tests` / `just test-rust-single ...` are still build-bound and not finished cleanly in this session.
- new issues: serial verification is still required; avoid parallel `just test-rust-single ...` runs because the workspace build/test lock contention obscures signal.

## 1.2

- commits: `d63684c` (`crates/ah-cli/src/spec.rs`, `.ah/backlog.md`)
- closed: restored the missing closure-capture fixups in `crates/ah-cli/src/spec.rs` and narrowed `test_reviews_run_isolated` so it asserts `incognito`/single-provider isolation on the actual `# External Design Review` dispatches rather than every round query.
- tests: before `cargo check -p ah-cli --tests` was green only for the pre-patch tree and `test_reviews_run_isolated` still failed / rebuilt poorly under `just`; after `cargo check -p ah-cli --tests` is green again in this session, while `just test-rust-single test_reviews_run_isolated` and the direct `scripts/run-test-suite.sh cargo nextest run -p ah-cli ...` attempts remained harness-build-bound and did not finish with a clean targeted verdict.
- new issues: the official single-test harness still spends this environment in large prerequisite builds / artifact-lock waits, so `5.7` is to rerun the two remaining M3 targets in a warmed, non-contended window and only then mark the milestone deliverables [x].
