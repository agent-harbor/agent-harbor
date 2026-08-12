/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid spec-generation loop.
 *
 * Generation is a rigid pipeline (`Spec-Writing.md` §"Execution model"):
 * resolve the document set, generate it from the canonical
 * `ah-lib/workflows/spec-generation.md` template, and write it. `--quick`
 * stops there. `--deep` hands off to `ah spec refine --until-converged`, which
 * is the whole difference between the two modes.
 */

import * as path from 'path';
import { quoteArg } from '@agent-harbor/workflow-sdk';
import {
  emitDryRunPrompt,
  flagBool,
  flagOptional,
  flagString,
  goalOf,
  parseArgs,
  readContextDir,
  renderWorkflowTemplate,
  runLoop,
  runSession,
} from '../utils.js';

/** Derive a project directory name from a free-form description. */
function deriveProjectName(description: string): string {
  const slug = description
    .toLowerCase()
    .split(/\s+/)
    .slice(0, 5)
    .join('-')
    .replace(/[^a-z0-9-]/g, '')
    .replace(/-+/g, '-')
    .replace(/^-+|-+$/g, '');
  return slug.length > 0 ? slug : 'project';
}

async function executeLoop(): Promise<void> {
  const args = parseArgs();

  const description = goalOf(args);
  if (!description) {
    throw new Error(
      'No project description given.\n\nUsage:\n  ah exec spec new "Build a task app"\n  ' +
        'ah exec spec new --deep --project-name my-app "A task management application"',
    );
  }

  const projectName = flagString(args, 'project-name', deriveProjectName(description));
  const outputDir = flagString(args, 'output-dir', 'specs');
  const projectDir = path.resolve(outputDir, projectName);
  const featureContext = readContextDir(flagOptional(args, 'from-features'), {
    extensions: ['.org'],
  });
  const deep = flagBool(args, 'deep');

  const prompt = [
    renderWorkflowTemplate('spec-generation.md', {
      PROJECT_DESCRIPTION: description,
      FEATURE_CONTEXT: featureContext || '(no feature catalog supplied)',
    }),
    renderWorkflowTemplate('fragments/write-output.md', {
      OUTPUT_DESCRIPTION: 'the document suite',
      OUTPUT_PATH: `${projectDir}/`,
    }),
  ].join('\n\n');

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: rigid');
    console.log(`Mode: ${deep ? 'deep' : 'quick'}`);
    console.log(`Project: ${projectName}`);
    console.log(`Output: ${projectDir}`);
    emitDryRunPrompt(prompt);
    return;
  }

  console.log(`Generating the ${deep ? 'deep' : 'quick'} spec suite for ${projectName}`);
  await runSession('generate the specification suite', {
    role: 'planning',
    prompt,
    metadata: {
      projectName,
      phase: 'generate',
      mode: deep ? 'deep' : 'quick',
      outputDir: projectDir,
      loopMode: 'rigid',
    },
  });

  if (!deep) {
    console.log(`Quick suite written to ${projectDir}. Generation stops here by design.`);
    return;
  }

  // `--deep` is generation THEN refinement to the convergence gate; the
  // workflow engine runs the refinement loop as the next rigid step.
  console.log('Handing off to the refinement campaign (--deep runs to the convergence gate)...');
  const handoff = [
    'ah-lib/dist/loops/agentic/spec-refine.js',
    `--project-name=${projectName}`,
    `--output-dir=${projectDir}`,
    '--until-converged',
  ].map(quoteArg);
  console.log(`@run-script ${handoff.join(' ')}`);
}

runLoop('rigid spec-new loop', executeLoop);
