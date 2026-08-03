/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { Workflow } from '@agent-harbor/workflow-sdk';

const specWorkflow = new Workflow({
  name: '/spec',
  description: 'Specification lifecycle command',
});

specWorkflow.addArgument('action', 'The spec action (new|refine|consolidate|status)');
specWorkflow.addArgument('target', 'Description or bundle glob');
specWorkflow.addOption('--deep', 'Deep generation mode');
specWorkflow.addOption('--quick', 'Quick generation mode');
specWorkflow.addOption('--output-dir <dir>', 'Output directory');
specWorkflow.addOption('--project-name <name>', 'Project name');
specWorkflow.addOption('--service <name>', 'Specific chat service');
specWorkflow.addOption('--all', 'Fan out to all services');
specWorkflow.addOption('--with-agents', 'Include local agents');
specWorkflow.addOption('--only-agents', 'Only use local agents');
specWorkflow.addOption('--include <list>', 'Include services');
specWorkflow.addOption('--exclude <list>', 'Exclude services');
specWorkflow.addOption('--allow-login', 'Allow login');
specWorkflow.addOption('--browser-profile <name>', 'Browser profile');
specWorkflow.addOption('--timeout <sec>', 'Timeout');
specWorkflow.addOption('--stream', 'Enable streaming');
specWorkflow.addOption('--no-stream', 'Disable streaming');
specWorkflow.addOption('--loop <mode>', 'Loop mode (rigid|smart|agentic)');
specWorkflow.addOption('--review-only', 'Review only flag');
specWorkflow.addOption('--apply-findings <file>', 'Apply findings file path');

const parsed = specWorkflow.parse(process.argv);
const args = parsed.args || parsed;
const action = args.action || parsed.action;

const forwardedArgs = [];
if (args.deep) forwardedArgs.push(`--deep`);
if (args.quick) forwardedArgs.push(`--quick`);
if (args.outputDir) forwardedArgs.push(`--output-dir=${args.outputDir}`);
if (args.projectName) forwardedArgs.push(`--project-name=${args.projectName}`);
if (args.service) forwardedArgs.push(`--service=${args.service}`);
if (args.all) forwardedArgs.push(`--all`);
if (args.withAgents) forwardedArgs.push(`--with-agents`);
if (args.onlyAgents) forwardedArgs.push(`--only-agents`);
if (args.include) forwardedArgs.push(`--include=${args.include}`);
if (args.exclude) forwardedArgs.push(`--exclude=${args.exclude}`);
if (args.allowLogin) forwardedArgs.push(`--allow-login`);
if (args.browserProfile) forwardedArgs.push(`--browser-profile=${args.browserProfile}`);
if (args.timeout) forwardedArgs.push(`--timeout=${args.timeout}`);
if (args.stream) forwardedArgs.push(`--stream`);
if (args.noStream) forwardedArgs.push(`--no-stream`);
if (args.loop) forwardedArgs.push(`--loop=${args.loop}`);
if (args.reviewOnly) forwardedArgs.push(`--review-only`);
if (args.applyFindings) forwardedArgs.push(`--apply-findings=${args.applyFindings}`);

if (args.target) {
  forwardedArgs.push(`"${args.target.replace(/"/g, '\\"')}"`);
}

const argsString = forwardedArgs.join(' ');

if (action === 'new') {
  specWorkflow.emitRunScript(`ah-lib/dist/loops/rigid/spec-new.js ${argsString}`.trim());
} else if (action === 'refine') {
  if (args.reviewOnly) {
    specWorkflow.emitRunScript(
      `ah-lib/dist/loops/subcommands/spec-review-only.js ${argsString}`.trim(),
    );
  } else if (args.applyFindings) {
    specWorkflow.emitRunScript(
      `ah-lib/dist/loops/subcommands/spec-apply-findings.js ${argsString}`.trim(),
    );
  } else if (args.loop === 'rigid') {
    specWorkflow.emitRunScript(`ah-lib/dist/loops/rigid/spec-refine.js ${argsString}`.trim());
  } else if (args.loop === 'smart') {
    specWorkflow.emitRunScript(`ah-lib/dist/loops/smart/spec-refine.js ${argsString}`.trim());
  } else {
    specWorkflow.emitRunScript(`ah-lib/dist/loops/agentic/spec-refine.js ${argsString}`.trim());
  }
} else if (action === 'status') {
  specWorkflow.emitRunScript(`ah-lib/dist/loops/subcommands/spec-status.js ${argsString}`.trim());
} else {
  console.error(`Unknown spec action: ${action}`);
  process.exit(1);
}
