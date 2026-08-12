/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah spec consolidate` — the consolidation-only pass (`Spec-Writing.md`
 * §"Consolidation is not optional"). No new requirements are added: the pass
 * removes redundancy, establishes a single source of truth per concept, and
 * resolves contradictions. A pass that *introduces* a contradiction is a
 * regression and is reported as one.
 */

import * as fs from 'fs';
import * as path from 'path';
import { parseRefinementLedger } from '@agent-harbor/workflow-sdk';
import {
  flagList,
  flagString,
  ledgerPathFromArgs,
  parseArgs,
  renderWorkflowTemplate,
  runLoop,
  runSession,
} from '../utils.js';
import { bundleSubsystem } from '../refinement.js';

function selectSubsystems(explicit: string[], ledgerPath: string, fallback: string): string[] {
  if (explicit.length > 0) return explicit;
  if (fs.existsSync(ledgerPath)) {
    const names = parseRefinementLedger(fs.readFileSync(ledgerPath, 'utf8')).subsystems.map(
      subsystem => subsystem.bundleName,
    );
    if (names.length > 0) return names;
  }
  return [fallback];
}

async function executeConsolidate(): Promise<void> {
  const args = parseArgs();
  const projectName = flagString(args, 'project-name', 'unknown');
  const ledgerPath = ledgerPathFromArgs(args, 'spec');
  const workDir = path.resolve(
    flagString(args, 'work-dir', path.join('.ah', 'spec-refinement', projectName)),
  );

  const subsystems = selectSubsystems(flagList(args, 'bundles'), ledgerPath, projectName);
  console.log(`Consolidating ${subsystems.length} subsystem(s) for ${projectName}`);

  let regressions = 0;

  for (const bundleName of subsystems) {
    const roundDir = path.join(workDir, bundleName, 'consolidate');
    const bundlePath = path.join(roundDir, `${bundleName}.md`);
    const reportPath = path.posix.join(roundDir.split(path.sep).join('/'), 'consolidation.json');

    await bundleSubsystem(bundleName, bundlePath);

    await runSession(`consolidate ${bundleName}`, {
      role: 'implementation',
      prompt: renderWorkflowTemplate('spec-refinement/consolidation.md', {
        SUBSYSTEM: bundleName,
        BUNDLE_PATH: bundlePath,
        OUTPUT_PATH: reportPath,
      }),
      metadata: { projectName, subsystem: bundleName, phase: 'consolidate' },
    });

    const reportFile = path.join(roundDir, 'consolidation.json');
    if (fs.existsSync(reportFile)) {
      try {
        const report = JSON.parse(fs.readFileSync(reportFile, 'utf8')) as {
          contradictionsIntroduced?: number;
          notes?: string[];
        };
        const introduced = Number(report.contradictionsIntroduced ?? 0);
        regressions += introduced;
        console.log(`  ${bundleName}: ${introduced} contradiction(s) introduced`);
        for (const note of report.notes ?? []) console.log(`    - ${note}`);
      } catch {
        console.warn(`  !! ${bundleName}: consolidation report was not valid JSON`);
      }
    } else {
      console.warn(`  !! ${bundleName}: no consolidation report written`);
    }
  }

  if (regressions > 0) {
    throw new Error(
      `Consolidation introduced ${regressions} contradiction(s) — that is a regression, not a pass.`,
    );
  }
}

runLoop('spec-consolidate', executeConsolidate);
