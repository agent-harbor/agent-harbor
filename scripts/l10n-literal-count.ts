// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `just l10n-literal-count [--max N] [--json] <path>...`: the user-facing
 * literals left in an area (specs/Localization.md § Source-code checks).
 *
 * It runs the literal-string rule on every .ts/.tsx file under the paths,
 * whether or not the file imports the localization runtime, so it also counts
 * a file that renders text and has not been extracted yet, which the lint rule
 * alone does not see. An extraction task's acceptance test
 * (l10n_area_*_lint_clean in milestones/2026-12-10-Localization.milestones.org)
 * is `--max 0` over its area. The work is in tooling/literal-count.ts
 * (`runCli`, tested there); this file only runs it. It has no main-module
 * guard: one that compares paths can fail under a symlinked checkout and exit
 * 0 without counting anything (fleet-review-2, review-l10n-ah-webui-part4a).
 */

import { runCli } from '../webui/shared/src/l10n/tooling/literal-count';

process.exitCode = runCli(process.argv.slice(2), process.stdout);
