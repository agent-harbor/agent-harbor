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
implementWorkflow.addOption(
  '--working-copy <mode>',
  'Working copy mode (in-place|worktree|cow-overlay|auto)',
);
// Absent means "let --working-copy decide": one active reviewer in place, all of
// them when each has its own workspace. Naming it on an in-place run is the
// deliberate shared-checkout opt-in `Long-Horizon-Task-Execution.md` describes.
implementWorkflow.addOption('--review-jobs <n>', 'Reviewer sessions to run at once');
implementWorkflow.addOption('--pin-agent', 'Force the agent for all roles');
implementWorkflow.addOption('--dry-run', 'Render prompt and exit');
implementWorkflow.addOption('--no-sandbox', 'Disable sandbox');
implementWorkflow.addOption('--non-interactive', 'Non-interactive mode');
implementWorkflow.addOption('--mode <mode>', 'Driver mode (opaque|transparent)');
implementWorkflow.addOption('--remote-server <url>', 'Remote REST API server URL');
implementWorkflow.addOption('--max-retries <n>', 'Max implement/review iterations per milestone');
implementWorkflow.addOption(
  '--timeout <ms>',
  'Optional per-session deadline in milliseconds (default: no deadline)',
);
implementWorkflow.addOption('--auto-answer <set>', 'Manager consent boundary');
implementWorkflow.addOption('--workspace <dir>', 'Working copy the campaign runs in');
implementWorkflow.addOption(
  '--max-relaunches <n>',
  'Relaunches an agentic supervisor gets after an unclean exit',
);
implementWorkflow.addOption(
  '--allow-unverified-program',
  'Run a `--loop program` artifact this campaign did not author',
);
implementWorkflow.addOption(
  '--graph',
  'Run --loop rigid|smart as its versioned shipped graph, executed as one workflow run',
);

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
if (args.reviewJobs) forwarded.push(`--review-jobs=${args.reviewJobs}`);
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
if (args.reviewers) forwarded.push(`--reviewers=${args.reviewers}`);
if (args.workDir) forwarded.push(`--work-dir=${args.workDir}`);
if (args.workspace) forwarded.push(`--workspace=${args.workspace}`);
if (args.maxRelaunches) forwarded.push(`--max-relaunches=${args.maxRelaunches}`);
if (args.allowUnverifiedProgram) forwarded.push('--allow-unverified-program');
// The loop mode is part of a loop's own context — the banner it prints, and what
// the Manager is told it is supervising — so it travels rather than being
// inferred from which script happened to be started.
forwarded.push(`--loop=${loopMode}`);

// Switch on loop mode and emit the corresponding @run-script directive.
//
// Axis A of `milestones/Adaptive-Execution-Loops.milestones.org` (line 18-22).
// All four modes are implemented here: `rigid` and `smart` share one fixed body
// and differ in what the Manager injects between iterations, `agentic` renders
// the driver playbook and hands the launch back through `@launch-supervisor`,
// and `program` has the Manager author a deterministic loop that the engine then
// runs as a script in its own right.
const LOOP_SCRIPTS: Record<string, string> = {
  rigid: 'ah-lib/dist/loops/rigid/implement.js',
  smart: 'ah-lib/dist/loops/smart/implement.js',
  agentic: 'ah-lib/dist/loops/agentic/implement.js',
  program: 'ah-lib/dist/loops/program/implement.js',
};

// `--graph` selects the graph-backed adapter of a fixed loop: the same mode,
// run as its versioned shipped graph template (`ah-lib/loops/graph/`,
// `specs/Graph-Workflows.md` §"Loop modes and shipped graphs"). The script
// loops above stay the default and stay available — the legacy adapters are
// retained beside the graph-backed one. `agentic` and `program` have no
// shipped graph, so asking for one is refused before anything starts.
const GRAPH_LOOP_SCRIPT = 'ah-lib/dist/loops/graph/implement.js';

const script = args.graph ? GRAPH_LOOP_SCRIPT : LOOP_SCRIPTS[loopMode];
if (!LOOP_SCRIPTS[loopMode]) {
  console.error(`Unknown loop mode: ${loopMode} (expected rigid|smart|agentic|program)`);
  process.exit(1);
}
if (args.graph && loopMode !== 'rigid' && loopMode !== 'smart') {
  console.error(
    `--graph runs the shipped graph of --loop rigid or --loop smart; --loop ${loopMode} has none`,
  );
  process.exit(1);
}
implementWorkflow.emitRunScript(script, forwarded);
