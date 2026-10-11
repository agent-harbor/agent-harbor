/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The `/review` router: `ah review changes|codebase` on the workflow engine.
 *
 * `crates/ah-cli/src/review/dispatch.rs` hands every `ah review changes` and
 * `ah review codebase` here as `ah exec review <mode> --repo-root=… <flags>`
 * on a daemon-backed workflow task, the way `ah implement` hands its campaigns
 * to `workflows/implement.ts`; the loop launches every reviewer as a session
 * of that task through the orchestration SDK. This
 * router hands the terminal to the shipped review fan-out,
 * `ah-lib/loops/review-fan-out.ts`, which runs a project's own
 * `loops/review-fan-out.mjs` in its place when the dispatcher named one with
 * `--project-loop`. Whether a project loop may run is the dispatcher's
 * decision, not this script's: it is a question of trusting code from the
 * reviewed repository (`crates/ah-cli/src/review/dispatch.rs`, "Whose code
 * runs").
 *
 * `@exec-script` rather than `@run-script`: the loop's output is a reviewer's
 * console and prompts that quote the reviewed diff, and none of it may reach
 * the engine as a directive. The invocation travels as one encoded token, so
 * no argument — a multi-line `--focus` — can split the directive line either.
 *
 * The flags are not parsed here: they are the invocation's own, already
 * validated by the CLI, and the loop reads the ones it decides on; the
 * launcher flags reach every reviewer through the task's launch envelope.
 */

import { reviewRouterDirective } from '../loops/review-fan-out.js';

console.log(reviewRouterDirective(process.argv.slice(2)));
