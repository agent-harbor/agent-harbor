/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The `/speculate` router: research every candidate answer of a question while
 * the user thinks, and prune on the reply. See `ah-lib/loops/rigid/speculate.ts`
 * and `specs/Design-First-Product-Development.md` § "Speculative research,
 * pruned by answers".
 */

import { Workflow } from '@agent-harbor/workflow-sdk';

const speculateWorkflow = new Workflow({
  name: '/speculate',
  description: 'Research every candidate answer of a pending question; prune on the reply',
});

speculateWorkflow.addArgument('brief', 'What the research is for');
speculateWorkflow.addOption('--question <text>', 'Raise this options question to speculate on');
speculateWorkflow.addOption(
  '--answer <id=label>',
  'A candidate answer (repeatable); with --feedback, narrows to these options',
  { repeatable: true },
);
speculateWorkflow.addOption('--feedback <id>', 'Speculate on a pending options request');
speculateWorkflow.addOption(
  '--max-concurrent <count>',
  'Most candidate answers explored at once; the rest are queued',
);
speculateWorkflow.addOption(
  '--working-copy <mode>',
  'Workspace each branch gets (isolated|worktree|cow-overlay|in-place)',
);
speculateWorkflow.addOption('--agent <name>', 'Agent that researches each branch');
speculateWorkflow.addOption('--poll-ms <ms>', 'How often the pending question is read');
speculateWorkflow.addOption('--dry-run', 'Render the branch prompt and exit');

const args = speculateWorkflow.parse(process.argv);

const forwarded: string[] = [];
if (args.question) forwarded.push(`--question=${args.question}`);
for (const answer of (args.answer as string[] | undefined) ?? []) {
  forwarded.push(`--answer=${answer}`);
}
if (args.feedback) forwarded.push(`--feedback=${args.feedback}`);
if (args.maxConcurrent) forwarded.push(`--max-concurrent=${args.maxConcurrent}`);
if (args.workingCopy) forwarded.push(`--working-copy=${args.workingCopy}`);
if (args.agent) forwarded.push(`--agent=${args.agent}`);
if (args.pollMs) forwarded.push(`--poll-ms=${args.pollMs}`);
if (args.dryRun) forwarded.push('--dry-run');
if (args.brief) forwarded.push(`--brief=${args.brief}`);

speculateWorkflow.emitRunScript('ah-lib/dist/loops/rigid/speculate.js', forwarded);
