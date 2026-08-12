/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah spec refine --apply-findings <file>` — the supervisor's apply sub-tool.
 *
 * Folds accepted findings into the spec suite via an in-place editing session.
 * The editing agent never re-emits whole documents: a chat model asked to
 * regenerate a 2500-line spec has been observed returning a two-line summary
 * that destroyed the file, which is why this is an EDIT task with surgical
 * rules rather than a rewrite.
 */

import * as fs from 'fs';
import * as path from 'path';
import { flagString, parseArgs, renderWorkflowTemplate, runLoop, runSession } from '../utils.js';
import { guidanceSection } from '../refinement.js';

async function executeApplyFindings(): Promise<void> {
  const args = parseArgs();
  const findingsFile = flagString(args, 'apply-findings', '');

  if (!findingsFile) {
    throw new Error('Missing --apply-findings argument');
  }
  const findingsPath = path.resolve(findingsFile);
  if (!fs.existsSync(findingsPath)) {
    throw new Error(`Findings file not found: ${findingsPath}`);
  }

  const projectName = flagString(args, 'project-name', 'unknown');
  console.log(`Applying findings from: ${findingsPath}`);

  await runSession(`apply findings for ${projectName}`, {
    role: 'implementation',
    prompt: renderWorkflowTemplate('spec-refinement/apply-findings.md', {
      FINDINGS_PATH: findingsPath,
      GUIDANCE: guidanceSection(flagString(args, 'guidance', '')),
    }),
    metadata: { projectName, findingsFile: findingsPath, phase: 'apply' },
  });

  console.log('Findings applied.');
}

runLoop('apply-findings', executeApplyFindings);
