/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { Workflow } from '@agent-harbor/workflow-sdk';

const planWorkflow = new Workflow({
  name: '/plan',
  description: 'Milestone plan generation',
});

planWorkflow.addOption('--from-spec <dir>', 'Path to specs directory');
planWorkflow.addOption('--from-features <dir>', 'Path to features directory');
planWorkflow.addOption('--output <file>', 'Output path');
planWorkflow.addOption('--milestones <count>', 'Number of milestones to generate');
planWorkflow.addOption('--service <name>', 'Specific chat service');
planWorkflow.addOption('--all', 'Fan out to all services');
planWorkflow.addOption('--with-agents', 'Include local agents');
planWorkflow.addOption('--only-agents', 'Only use local agents');
planWorkflow.addOption('--include <list>', 'Include services');
planWorkflow.addOption('--exclude <list>', 'Exclude services');
planWorkflow.addOption('--allow-login', 'Allow login');
planWorkflow.addOption('--browser-profile <name>', 'Browser profile');
planWorkflow.addOption('--timeout <sec>', 'Timeout');
planWorkflow.addOption('--parallel-tracks', 'Run in parallel tracks');
planWorkflow.addOption('--tracks <name>', 'Parallel track (repeatable)', { repeatable: true });
planWorkflow.addOption('--stream', 'Enable streaming');
planWorkflow.addOption('--no-stream', 'Disable streaming');
planWorkflow.addOption('--review', 'Run feasibility review');
planWorkflow.addOption('--fix-format <file>', 'Fix org-mode formatting');
planWorkflow.addOption('--iterations <val>', 'Iteration mode');
planWorkflow.addOption('--no-final-review', 'Skip final review');
planWorkflow.addOption('--dry-run', 'Dry run');
planWorkflow.addOption('--related-spec <path>', 'Related spec (repeatable)', { repeatable: true });
planWorkflow.addOption('--directory <dir>', 'Output directory');
planWorkflow.addOption('--force', 'Force overwrite');
planWorkflow.addOption('--skip-gate', 'Bypass the build-from-scratch phase gate');
planWorkflow.addOption('--auto-answer <set>', 'Manager consent boundary');
planWorkflow.addArgument('goal', 'Goal description');

const args = planWorkflow.parse(process.argv);

const forwarded: string[] = [];
if (args.fromSpec) forwarded.push(`--from-spec=${args.fromSpec}`);
if (args.fromFeatures) forwarded.push(`--from-features=${args.fromFeatures}`);
if (args.output) forwarded.push(`--output=${args.output}`);
if (args.milestones) forwarded.push(`--milestones=${args.milestones}`);
if (args.service) forwarded.push(`--service=${args.service}`);
if (args.all) forwarded.push('--all');
if (args.withAgents) forwarded.push('--with-agents');
if (args.onlyAgents) forwarded.push('--only-agents');
if (args.include) forwarded.push(`--include=${args.include}`);
if (args.exclude) forwarded.push(`--exclude=${args.exclude}`);
if (args.allowLogin) forwarded.push('--allow-login');
if (args.browserProfile) forwarded.push(`--browser-profile=${args.browserProfile}`);
if (args.timeout) forwarded.push(`--timeout=${args.timeout}`);
if (args.parallelTracks) forwarded.push('--parallel-tracks');
for (const track of (args.tracks as string[] | undefined) ?? []) {
  forwarded.push(`--tracks=${track}`);
}
// `--stream` / `--no-stream` collapse onto one tri-state key.
if (args.stream === true) forwarded.push('--stream');
else if (args.stream === false) forwarded.push('--no-stream');
if (args.review) forwarded.push('--review');
if (args.fixFormat) forwarded.push(`--fix-format=${args.fixFormat}`);
if (args.iterations) forwarded.push(`--iterations=${args.iterations}`);
// Declared only in its negative form, so commander defaults the key to true.
if (args.finalReview === false) forwarded.push('--no-final-review');
if (args.dryRun) forwarded.push('--dry-run');
for (const spec of (args.relatedSpec as string[] | undefined) ?? []) {
  forwarded.push(`--related-spec=${spec}`);
}
if (args.directory) forwarded.push(`--directory=${args.directory}`);
if (args.force) forwarded.push('--force');
if (args.skipGate) forwarded.push('--skip-gate');
if (args.autoAnswer) forwarded.push(`--auto-answer=${args.autoAnswer}`);

if (args.goal) forwarded.push(String(args.goal));

planWorkflow.emitRunScript('ah-lib/dist/loops/rigid/plan.js', forwarded);
