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
 * external-design-review.md` prompt the full round uses, dispatched the same
 * way — one provider per reviewer, each in its own incognito chat — so a review
 * dispatched by hand and a review dispatched by the loop are the same review.
 */

import * as fs from 'fs';
import * as path from 'path';
import {
  domainFraming,
  flagString,
  goalOf,
  parseArgs,
  refinementDomainFromArgs,
  renderWorkflowTemplate,
  runLoop,
} from '../utils.js';
import {
  bundleSubsystem,
  campaignContextFromArgs,
  guidanceSection,
  resolveReviewers,
} from '../refinement.js';
import { askOne } from '../ask.js';

async function executeReviewOnly(): Promise<void> {
  const args = parseArgs();
  const ctx = campaignContextFromArgs(args, refinementDomainFromArgs(args));
  const bundleName = flagString(args, 'bundles', args.positional[0] ?? ctx.projectName);
  const brief = goalOf(args);
  const reviewers = resolveReviewers(args);

  const roundDir = path.join(ctx.workDir, bundleName, 'review-only');

  console.log(`Dispatching ${reviewers.length} independent reviewers for: ${bundleName}`);
  const bundlePath = await bundleSubsystem(ctx, bundleName, roundDir);

  const prompt = (persona: string) =>
    renderWorkflowTemplate('spec-refinement/external-design-review.md', {
      REVIEWER_PERSONA: persona,
      BUNDLE_PATH: bundlePath,
      DOMAIN_FRAMING: domainFraming(ctx.domain, 'review'),
      GUIDANCE: guidanceSection(brief || ctx.guidance),
    });

  await Promise.all(
    reviewers.map(async reviewer => {
      const result = await askOne(prompt(reviewer.persona), `the ${reviewer.key} review`, {
        ...ctx.ask,
        include: [reviewer.provider],
        incognito: true,
      });
      const outPath = path.join(
        roundDir,
        `${reviewer.key.replace(/[^a-zA-Z0-9]+/g, '-')}.findings.md`,
      );
      fs.writeFileSync(outPath, result.content ?? '');
      console.log(`  -> ${reviewer.key}: ${outPath}`);
    }),
  );

  console.log(`Reviews written under ${roundDir}`);
}

runLoop('review-only', executeReviewOnly);
