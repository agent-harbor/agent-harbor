/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah spec refine --review-only` — the supervisor's review sub-tool.
 *
 * Dispatches the independent reviewers for one subsystem and stops: findings
 * are written, nothing is applied. This is the step the agentic driver calls
 * when it wants reviews without surrendering the apply decision.
 *
 * The reviewers run the same `ah-lib/workflows/spec-refinement/
 * external-design-review.md` prompt the full round uses, so a review dispatched
 * by hand and a review dispatched by the loop are the same review.
 */

import * as path from 'path';
import {
  flagList,
  flagString,
  goalOf,
  parseArgs,
  renderWorkflowTemplate,
  runLoop,
  runSessionsConcurrently,
} from '../utils.js';
import {
  DEFAULT_REVIEWER_LENSES,
  MIN_INDEPENDENT_REVIEWERS,
  bundleSubsystem,
  guidanceSection,
  parseReviewers,
} from '../refinement.js';

async function executeReviewOnly(): Promise<void> {
  const args = parseArgs();
  const projectName = flagString(args, 'project-name', 'unknown');
  const bundleName = flagString(args, 'bundles', args.positional[0] ?? projectName);
  const brief = goalOf(args);

  const reviewerSpecs = flagList(args, 'reviewers');
  const reviewers = parseReviewers(
    reviewerSpecs.length > 0
      ? reviewerSpecs
      : DEFAULT_REVIEWER_LENSES.slice(0, MIN_INDEPENDENT_REVIEWERS).map(lens => `claude:${lens}`),
  );
  if (reviewers.length < MIN_INDEPENDENT_REVIEWERS) {
    throw new Error(
      `Reviewing for a convergence claim needs at least ${MIN_INDEPENDENT_REVIEWERS} independent ` +
        `perspectives; got ${reviewers.length}.`,
    );
  }

  const workDir = path.resolve(
    flagString(args, 'work-dir', path.join('.ah', 'spec-refinement', projectName)),
  );
  const roundDir = path.join(workDir, bundleName, 'review-only');
  const posixRoundDir = roundDir.split(path.sep).join('/');
  const bundlePath = path.join(roundDir, `${bundleName}.md`);

  console.log(`Dispatching ${reviewers.length} independent reviewers for: ${bundleName}`);
  await bundleSubsystem(bundleName, bundlePath);

  await runSessionsConcurrently(
    reviewers.map(reviewer => ({
      label: `review ${bundleName} as ${reviewer.key}`,
      request: {
        role: 'reviewer' as const,
        prompt: renderWorkflowTemplate('spec-refinement/external-design-review.md', {
          REVIEWER_PERSONA: reviewer.persona,
          BUNDLE_PATH: bundlePath,
          OUTPUT_PATH: path.posix.join(
            posixRoundDir,
            `${reviewer.key.replace(/[^a-zA-Z0-9]+/g, '-')}.findings.md`,
          ),
          GUIDANCE: guidanceSection(brief || flagString(args, 'guidance', '')),
        }),
        metadata: { projectName, subsystem: bundleName, reviewer: reviewer.key, reviewOnly: true },
      },
    })),
  );

  console.log(`Reviews written under ${roundDir}`);
}

runLoop('review-only', executeReviewOnly);
