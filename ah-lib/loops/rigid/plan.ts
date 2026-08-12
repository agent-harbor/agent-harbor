/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid plan-generation loop: render the canonical
 * `ah-lib/workflows/milestone-planning.md` template with the campaign's
 * context and drive one planning session to produce the `.milestones.org`
 * file.
 */

import * as path from 'path';
import {
  emitDryRunPrompt,
  flagBool,
  flagNumber,
  flagOptional,
  flagString,
  goalOf,
  parseArgs,
  readContextDir,
  renderWorkflowTemplate,
  runLoop,
  runSession,
} from '../utils.js';

/** Default target milestone count, matching `ah plan --milestones`. */
const DEFAULT_MILESTONES = 5;

async function executeLoop(): Promise<void> {
  const args = parseArgs();

  const description = goalOf(args);
  if (!description) {
    throw new Error('No goal given. Usage: ah exec plan [options] "<what to plan>"');
  }

  const featureContext = readContextDir(flagOptional(args, 'from-features'));
  const specContext = readContextDir(flagOptional(args, 'from-spec'));
  const milestoneCount = flagNumber(args, 'milestones', DEFAULT_MILESTONES);

  const directory = flagString(args, 'directory', path.join('specs', 'Public'));
  const output = path.resolve(
    flagOptional(args, 'output') ?? path.join(directory, 'plan.milestones.org'),
  );

  const prompt = [
    renderWorkflowTemplate('milestone-planning.md', {
      PROJECT_DESCRIPTION: description,
      FEATURE_CONTEXT: featureContext || '(no feature catalog supplied)',
      SPEC_CONTEXT: specContext || '(no specification suite supplied)',
      MILESTONE_COUNT: String(milestoneCount),
    }),
    renderWorkflowTemplate('fragments/write-output.md', {
      OUTPUT_DESCRIPTION: 'the milestone plan',
      OUTPUT_PATH: output,
    }),
  ].join('\n\n');

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: rigid');
    console.log(`Output: ${output}`);
    console.log(`Milestones: ${milestoneCount}`);
    emitDryRunPrompt(prompt);
    return;
  }

  console.log(`Planning ${milestoneCount} milestone(s) into ${output}`);
  await runSession('generate the milestone plan', {
    role: 'planning',
    prompt,
    metadata: { phase: 'plan', output, milestones: milestoneCount, loopMode: 'rigid' },
  });
  console.log('Plan generation complete.');
}

runLoop('rigid plan loop', executeLoop);
