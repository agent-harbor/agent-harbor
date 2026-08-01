/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { sdk } from '@agent-harbor/sdk';
import * as path from 'path';

/**
 * Connects to the SDK event stream to wait for session completion.
 */
export async function waitForSession(sessionId: string): Promise<void> {
  for await (const event of sdk.subscribeEvents(sessionId)) {
    const e = event as any;
    if (
      e.type === 'session_status_changed' ||
      e.type === 'session_completed' ||
      e.type === 'session_error'
    ) {
      if (e.status === 'completed' || e.type === 'session_completed') return;
      if (e.status === 'failed' || e.type === 'session_error')
        throw new Error(`Session ${sessionId} failed`);
    }
  }
}

export interface ParsedArgs {
  projectName: string;
  applyFindings: string;
  target: string;
}

/**
 * Parses process.argv to extract common properties used by loop scripts.
 */
export function parseArgs(): ParsedArgs {
  const args = process.argv.slice(2);
  let projectName = 'unknown';
  let applyFindings = '';
  const targetParts: string[] = [];

  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--project-name' && i + 1 < args.length) {
      projectName = args[i + 1];
      i++;
    } else if (args[i] === '--apply-findings' && i + 1 < args.length) {
      applyFindings = args[i + 1];
      i++;
    } else if (!args[i].startsWith('--')) {
      targetParts.push(args[i]);
    }
  }
  return { projectName, applyFindings, target: targetParts.join(' ') };
}

/**
 * Standardizes the location of the .spec-refinement ledger.
 */
export function getLedgerPath(projectName: string): string {
  return path.join(process.cwd(), '.spec-refinement', `${projectName}.milestones.org`);
}

/**
 * A higher-order function that handles try/catch and standardized logging.
 */
export function runLoop(name: string, fn: () => Promise<void> | void): void {
  try {
    const result = fn();
    if (result instanceof Promise) {
      result.catch(err => {
        console.error(`Error in ${name}:`, err);
        process.exit(1);
      });
    }
  } catch (err) {
    console.error(`Error in ${name}:`, err);
    process.exit(1);
  }
}
