/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The rigid feature-discovery loop: render
 * `ah-lib/workflows/feature-discovery.md` for the first pass, then run
 * `ah-lib/workflows/feature-discovery-expand.md` for each additional
 * iteration. Discovery is explicitly iterative — the first pass goes for
 * breadth and later passes fill gaps and add depth.
 */

import * as path from 'path';
import {
  emitDryRunPrompt,
  flagBool,
  flagNumber,
  flagString,
  goalOf,
  parseArgs,
  readContextDir,
  renderWorkflowTemplate,
  runLoop,
  runSession,
} from '../utils.js';

/** Discovery passes when `--iterations` is not given. */
const DEFAULT_ITERATIONS = 2;

async function executeLoop(): Promise<void> {
  const args = parseArgs();

  const description = goalOf(args);
  if (!description) {
    throw new Error('No project description given. Usage: ah exec research "<description>"');
  }

  const projectName = flagString(args, 'project-name', 'project');
  const outputDir = path.resolve(
    flagString(args, 'output-dir', path.join('specs', projectName, 'features')),
  );
  const iterations = Math.max(1, flagNumber(args, 'iterations', DEFAULT_ITERATIONS));

  const firstPass = renderWorkflowTemplate('feature-discovery.md', {
    PROJECT_DESCRIPTION: description,
    OUTPUT_DIR: outputDir,
  });

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: rigid');
    console.log(`Output directory: ${outputDir}`);
    console.log(`Iterations: ${iterations}`);
    emitDryRunPrompt(firstPass);
    return;
  }

  console.log(`Discovering features for ${projectName} into ${outputDir}`);
  await runSession('feature discovery (pass 1)', {
    role: 'research',
    prompt: firstPass,
    metadata: { projectName, phase: 'discover', pass: 1, outputDir, loopMode: 'rigid' },
  });

  // Later passes expand the catalog rather than regenerate it.
  for (let pass = 2; pass <= iterations; pass++) {
    const prompt = renderWorkflowTemplate('feature-discovery-expand.md', {
      PROJECT_DESCRIPTION: description,
      OUTPUT_DIR: outputDir,
      EXISTING_FEATURES:
        readContextDir(outputDir, { extensions: ['.org'] }) || '(the catalog is still empty)',
    });
    await runSession(`feature discovery (pass ${pass})`, {
      role: 'research',
      prompt,
      metadata: { projectName, phase: 'expand', pass, outputDir, loopMode: 'rigid' },
    });
  }

  console.log(`Feature discovery complete after ${iterations} pass(es).`);
}

runLoop('rigid research loop', executeLoop);
