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
implementWorkflow.addOption('--file <path>', 'Path to milestones file', {
  completion: async (_current: string) => ['plan.milestones.org'],
});

implementWorkflow.addArgument('milestones', 'Milestones to implement (e.g., M1, M3-M5)');
implementWorkflow.addArgument('guidance', 'Extra guidance for a single-milestone run');

// The same two values are also accepted as flags, so a caller that does not
// want to depend on positional order can name them.
implementWorkflow.addOption('--milestones <selector>', 'Milestones to implement (e.g., M1, M3-M5)');
implementWorkflow.addOption('--guidance <text>', 'Extra guidance for a single-milestone run');
implementWorkflow.addOption('--reviewers <count>', 'Independent reviewers per review round');
implementWorkflow.addOption('--work-dir <dir>', 'Directory for per-iteration review artifacts');

implementWorkflow.addOption('--loop <mode>', 'Outer-loop mode (rigid|smart|agentic|program)');
implementWorkflow.addOption(
  '--milestone-strategy <strategy>',
  'Inner strategy (single|backlog|auto)',
);
implementWorkflow.addOption('--agent <name>', 'Specific agent to use');
implementWorkflow.addOption('--model <name>', 'Model override');
implementWorkflow.addOption('--working-copy <mode>', 'Working copy mode (in-place|branch|share)');
implementWorkflow.addOption('--pin-agent', 'Force the agent for all roles');
implementWorkflow.addOption('--dry-run', 'Render prompt and exit');
implementWorkflow.addOption('--no-sandbox', 'Disable sandbox');
implementWorkflow.addOption('--non-interactive', 'Non-interactive mode');
implementWorkflow.addOption('--mode <mode>', 'Driver mode (opaque|transparent)');
implementWorkflow.addOption('--remote-server <url>', 'Remote REST API server URL');
implementWorkflow.addOption('--max-retries <n>', 'Max implement/review iterations per milestone');
implementWorkflow.addOption('--timeout <ms>', 'Per-session timeout in milliseconds');
implementWorkflow.addOption('--auto-answer <set>', 'Manager consent boundary');

// Main Execution
const args = implementWorkflow.parse(process.argv);

const loopMode = (args.loop as string | undefined) ?? 'rigid';

// Forwarding all known arguments
const forwarded: string[] = [];
if (args.file) forwarded.push(`--file=${args.file}`);
if (args.milestones) forwarded.push(`--milestones=${args.milestones}`);
if (args.guidance) forwarded.push(`--guidance=${args.guidance}`);
if (args.agent) forwarded.push(`--agent=${args.agent}`);
if (args.model) forwarded.push(`--model=${args.model}`);
if (args.workingCopy) forwarded.push(`--working-copy=${args.workingCopy}`);
if (args.milestoneStrategy) forwarded.push(`--milestone-strategy=${args.milestoneStrategy}`);
if (args.pinAgent) forwarded.push('--pin-agent');
if (args.dryRun) forwarded.push('--dry-run');
// Declared only in its negative form, so commander defaults the key to true.
if (args.sandbox === false) forwarded.push('--no-sandbox');
if (args.nonInteractive) forwarded.push('--non-interactive');
if (args.mode) forwarded.push(`--mode=${args.mode}`);
if (args.remoteServer) forwarded.push(`--remote-server=${args.remoteServer}`);
if (args.maxRetries) forwarded.push(`--max-retries=${args.maxRetries}`);
if (args.timeout) forwarded.push(`--timeout=${args.timeout}`);
if (args.autoAnswer) forwarded.push(`--auto-answer=${args.autoAnswer}`);

// Switch on loop mode and emit the corresponding @run-script directive
if (loopMode === 'rigid') {
  implementWorkflow.emitRunScript('ah-lib/dist/loops/rigid/implement.js', forwarded);
} else if (loopMode === 'agentic') {
  implementWorkflow.emitRunScript('ah-lib/dist/loops/agentic/implement.js', forwarded);
} else if (loopMode === 'smart') {
  // M4: the SMART outer loop is driven by the TypeScript loop driver
  // (`packages/loop-driver`, `--strategy SMART`), which `ah implement` invokes
  // natively. There is no workflow-engine script for it yet.
  console.error(
    'The smart outer loop is not available through the workflow engine yet; ' +
      'run `ah implement --loop=smart` instead.',
  );
  process.exit(1);
} else if (loopMode === 'program') {
  console.log(
    'Please author a custom deterministic loop script to .ah/task-loop.ts, then we will execute it.',
  );
} else {
  console.error(`Unknown loop mode: ${loopMode} (expected rigid|smart|agentic|program)`);
  process.exit(1);
}
