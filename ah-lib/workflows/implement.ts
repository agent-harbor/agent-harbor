/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { Workflow } from '@agent-harbor/workflow-sdk';

// Define the `/implement` workflow
const implementWorkflow = new Workflow({
  name: '/implement',
  description: 'Implement milestones from a plan file',
});

// Configure options and file-completion hooks
implementWorkflow.addOption('--file <path>', 'Path to milestones file', async (_current: string) => {
  return ['plan.milestones.org'];
});

implementWorkflow.addArgument('milestones', 'Milestones to implement (e.g., M1, M3-M5)');
implementWorkflow.addArgument('guidance', 'Extra guidance for a single-milestone run');

implementWorkflow.addOption('--loop <mode>', 'Outer-loop mode (rigid|smart|agentic|program)');
implementWorkflow.addOption(
  '--milestone-strategy <strategy>',
  'Inner strategy (single|backlog|auto)',
);
implementWorkflow.addOption('--agent <name>', 'Specific agent to use');
implementWorkflow.addOption('--working-copy <mode>', 'Working copy mode (in-place|branch|share)');
implementWorkflow.addOption('--pin-agent', 'Force the agent for all roles');
implementWorkflow.addOption('--dry-run', 'Render prompt and exit');
implementWorkflow.addOption('--no-sandbox', 'Disable sandbox');

// Main Execution
const args = implementWorkflow.parse(process.argv);

const loopMode = args.loop || 'rigid';

// Forwarding all known arguments
let forwardedArgs = [];
if (args.file) forwardedArgs.push(`--file=${args.file}`);
if (args.milestones) forwardedArgs.push(`--milestones=${args.milestones}`);
if (args.guidance) forwardedArgs.push(`--guidance=${args.guidance}`);
if (args.agent) forwardedArgs.push(`--agent=${args.agent}`);
if (args.workingCopy) forwardedArgs.push(`--working-copy=${args.workingCopy}`);
if (args.milestoneStrategy) forwardedArgs.push(`--milestone-strategy=${args.milestoneStrategy}`);
if (args.pinAgent) forwardedArgs.push(`--pin-agent`);
if (args.dryRun) forwardedArgs.push(`--dry-run`);
if (args.noSandbox) forwardedArgs.push(`--no-sandbox`);

const argsString = forwardedArgs.join(' ');

// Switch on loop mode and emit the corresponding @run-script directive
if (loopMode === 'rigid') {
  implementWorkflow.emitRunScript(`ah-lib/dist/loops/rigid/implement.js ${argsString}`);
} else if (loopMode === 'smart') {
  implementWorkflow.emitRunScript(`ah-lib/dist/loops/smart/implement.js ${argsString}`);
} else if (loopMode === 'agentic') {
  implementWorkflow.emitRunScript(`ah-lib/dist/loops/agentic/implement.js ${argsString}`);
} else if (loopMode === 'program') {
  console.log(`
Please author a custom deterministic loop script to .ah/task-loop.ts, 
then we will execute it.
  `);
} else {
  console.error(`Unknown loop mode: ${loopMode}`);
  process.exit(1);
}
