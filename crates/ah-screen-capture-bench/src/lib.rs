// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS14: what screen capture costs.
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Capture cost" (the measured
//! results and the defaults chosen from them); milestone SDS14 of
//! `milestones/2026-10-16-Sensitive-Data-Sources.milestones.org`.
//!
//! The benchmark replays a scripted hour of desktop activity ([`fixture`]) in
//! a private agent desktop session and measures, for each capture pipeline,
//! CPU, GPU, memory, battery and bytes per hour ([`runner`], [`measure`]):
//!
//! - `a11y`: accessibility snapshots on change ([`a11y`]);
//! - `ssim`: SSIM-gated keyframes plus diffs ([`keyframes`], with the
//!   archive's own `ah_screen_activity::ChangeDetector` as the gate);
//! - `video` and `video-hw`: continuous video, software and hardware encoded.
//!
//! It also probes the cost of a GuiAssert verb over the CLI and over
//! `guiassert serve`, the evidence for the GuiAssert integration decision.
//! The result is a per-platform report ([`report`]), JSON and Markdown.
//!
//! Run it with `just bench-screen-capture` (`--duration 2m` for a shortened
//! run). Linux is implemented; on other platforms every pipeline is reported
//! as pending measurement, never with a number.

pub mod a11y;
pub mod fixture;
pub mod keyframes;
pub mod measure;
pub mod pipelines;
pub mod report;
pub mod runner;
