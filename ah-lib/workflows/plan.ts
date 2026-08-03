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
planWorkflow.addOption('--tracks <name>', 'Parallel tracks (can be repeated)');
planWorkflow.addOption('--stream', 'Enable streaming');
planWorkflow.addOption('--no-stream', 'Disable streaming');
planWorkflow.addOption('--review', 'Run feasibility review');
planWorkflow.addOption('--fix-format <file>', 'Fix org-mode formatting');
planWorkflow.addOption('--iterations <val>', 'Iteration mode');
planWorkflow.addOption('--no-final-review', 'Skip final review');
planWorkflow.addOption('--dry-run', 'Dry run');
planWorkflow.addOption('--related-spec <path>', 'Related spec');
planWorkflow.addOption('--directory <dir>', 'Output directory');
planWorkflow.addOption('--force', 'Force overwrite');
planWorkflow.addArgument('goal', 'Goal description');

const args = planWorkflow.parse(process.argv);

const forwardedArgs = [];
if (args.fromSpec) forwardedArgs.push(`--from-spec=${args.fromSpec}`);
if (args.fromFeatures) forwardedArgs.push(`--from-features=${args.fromFeatures}`);
if (args.output) forwardedArgs.push(`--output=${args.output}`);
if (args.milestones) forwardedArgs.push(`--milestones=${args.milestones}`);
if (args.service) forwardedArgs.push(`--service=${args.service}`);
if (args.all) forwardedArgs.push(`--all`);
if (args.withAgents) forwardedArgs.push(`--with-agents`);
if (args.onlyAgents) forwardedArgs.push(`--only-agents`);
if (args.include) forwardedArgs.push(`--include=${args.include}`);
if (args.exclude) forwardedArgs.push(`--exclude=${args.exclude}`);
if (args.allowLogin) forwardedArgs.push(`--allow-login`);
if (args.browserProfile) forwardedArgs.push(`--browser-profile=${args.browserProfile}`);
if (args.timeout) forwardedArgs.push(`--timeout=${args.timeout}`);
if (args.parallelTracks) forwardedArgs.push(`--parallel-tracks`);
if (args.tracks) {
  if (Array.isArray(args.tracks)) {
    args.tracks.forEach((t: string) => forwardedArgs.push(`--tracks=${t}`));
  } else {
    forwardedArgs.push(`--tracks=${args.tracks}`);
  }
}
if (args.stream) forwardedArgs.push(`--stream`);
if (args.noStream) forwardedArgs.push(`--no-stream`);
if (args.review) forwardedArgs.push(`--review`);
if (args.fixFormat) forwardedArgs.push(`--fix-format=${args.fixFormat}`);
if (args.iterations) forwardedArgs.push(`--iterations=${args.iterations}`);
if (args.noFinalReview) forwardedArgs.push(`--no-final-review`);
if (args.dryRun) forwardedArgs.push(`--dry-run`);
// Support multiple --related-spec (commander may pass an array or string)
if (args.relatedSpec) {
  if (Array.isArray(args.relatedSpec)) {
    args.relatedSpec.forEach((rs: string) => forwardedArgs.push(`--related-spec=${rs}`));
  } else {
    forwardedArgs.push(`--related-spec=${args.relatedSpec}`);
  }
}
if (args.directory) forwardedArgs.push(`--directory=${args.directory}`);
if (args.force) forwardedArgs.push(`--force`);
if (args.goal) {
  // If it's an array of positional args, join them.
  // In commander, defined arguments are passed directly. Wait, I should just take `process.argv.slice(2)` and grab trailing strings.
  // Actually, commander gives `args.goal`.
  const goal = Array.isArray(args.goal) ? args.goal.join(' ') : args.goal;
  forwardedArgs.push(`"${goal.replace(/"/g, '\\"')}"`);
}

const argsString = forwardedArgs.join(' ');
planWorkflow.emitRunScript(`ah-lib/dist/loops/rigid/plan.js ${argsString}`);
