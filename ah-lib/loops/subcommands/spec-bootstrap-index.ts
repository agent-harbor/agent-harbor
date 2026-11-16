/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `/spec bootstrap-index` — generate or refresh the deterministic Workspace
 * Index and initialize the Manager Journal standing state.
 *
 * The generator has ONE implementation, the native `ah spec bootstrap-index`
 * (`crates/ah-cli/src/spec/bootstrap_index.rs`; contract in
 * `specs/Spec-Index-Agent.md` § "ah spec bootstrap-index"). This loop only
 * hands it the two flags the router accepted, so a workflow run and a CLI run
 * write the same bytes. It needs no daemon, provider or session.
 */

import { runAh } from '../ask.js';
import { flagOptional, parseArgs, runLoop } from '../utils.js';

/** The native command line for the parsed router flags. */
function bootstrapIndexCommand(argv: string[]): string[] {
  const args = parseArgs(argv);
  const command = ['spec', 'bootstrap-index'];
  const workspace = flagOptional(args, 'workspace');
  if (workspace !== undefined) command.push(`--workspace=${workspace}`);
  const output = flagOptional(args, 'output');
  if (output !== undefined) command.push(`--output=${output}`);
  return command;
}

async function executeBootstrapIndex(): Promise<void> {
  const stdout = await runAh(bootstrapIndexCommand(process.argv.slice(2)));
  process.stdout.write(stdout);
}

runLoop('spec-bootstrap-index', executeBootstrapIndex);
