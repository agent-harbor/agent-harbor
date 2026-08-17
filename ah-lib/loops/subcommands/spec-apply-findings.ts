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

  // The agent this editing session runs, threaded for the same reason every
  // other campaign session now threads it: a session that names no agent falls
  // back to the daemon's default, so `ah exec spec refine --agent codex
  // --apply-findings <doc>` would edit the suite with Claude and say nothing.
  //
  // `ah-lib/workflows/spec.ts` forwards `--agent` to THIS script (it is a
  // top-level option of the `spec` router, forwarded for every action), so the
  // name really does arrive here — and the native half of the same sub-tool,
  // `SpecRefineArgs::apply_findings_with_agent`, already launches its apply
  // agent as `self.agent`. The two halves must not disagree about which agent
  // edits the documents.
  //
  // Absent rather than empty when unset: the SDK treats an unknown agent name
  // as a 400, and `""` is an unknown name.
  const agent = flagString(args, 'agent', '').trim();

  await runSession(`apply findings for ${projectName}`, {
    ...(agent ? { agent } : {}),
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
