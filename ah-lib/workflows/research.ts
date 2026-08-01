/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { Workflow } from '@agent-harbor/workflow-sdk';

const researchWorkflow = new Workflow({
  name: '/research',
  description: 'Feature discovery for new projects',
});

researchWorkflow.addOption('--output-dir <dir>', 'Directory for output feature files');
researchWorkflow.addOption('--project-name <name>', 'Project name for directory naming');
researchWorkflow.addOption('--service <name>', 'Specific chat service');
researchWorkflow.addOption('--all', 'Fan out to all services');
researchWorkflow.addOption('--with-agents', 'Include local agents');
researchWorkflow.addOption('--only-agents', 'Only use local agents');
researchWorkflow.addOption('--include <list>', 'Include services');
researchWorkflow.addOption('--exclude <list>', 'Exclude services');
researchWorkflow.addOption('--allow-login', 'Allow login');
researchWorkflow.addOption('--model <name>', 'Specific model');
researchWorkflow.addOption('--browser-profile <name>', 'Browser profile');
researchWorkflow.addOption('--timeout <sec>', 'Timeout');
researchWorkflow.addOption('--stream', 'Enable streaming');
researchWorkflow.addOption('--no-stream', 'Disable streaming');
researchWorkflow.addOption('--iterations <count>', 'Number of iterations');
researchWorkflow.addOption('--no-auto-halt', 'Disable auto halt');
researchWorkflow.addOption('--json', 'JSON output');
researchWorkflow.addOption('--verbose', 'Verbose output');
researchWorkflow.addOption('--attach-bundle <name>', 'Attach context bundle');
researchWorkflow.addArgument('question', 'Project description');

const args = researchWorkflow.parse(process.argv);

let forwardedArgs = [];
if (args.outputDir) forwardedArgs.push(`--output-dir=${args.outputDir}`);
if (args.projectName) forwardedArgs.push(`--project-name=${args.projectName}`);
if (args.service) forwardedArgs.push(`--service=${args.service}`);
if (args.all) forwardedArgs.push(`--all`);
if (args.withAgents) forwardedArgs.push(`--with-agents`);
if (args.onlyAgents) forwardedArgs.push(`--only-agents`);
if (args.include && args.include.length > 0)
  args.include.forEach((i: string) => forwardedArgs.push(`--include=${i}`));
if (args.exclude && args.exclude.length > 0)
  args.exclude.forEach((e: string) => forwardedArgs.push(`--exclude=${e}`));
if (args.allowLogin) forwardedArgs.push(`--allow-login`);
if (args.model) forwardedArgs.push(`--model=${args.model}`);
if (args.browserProfile) forwardedArgs.push(`--browser-profile=${args.browserProfile}`);
if (args.timeout) forwardedArgs.push(`--timeout=${args.timeout}`);
if (args.stream) forwardedArgs.push(`--stream`);
if (args.noStream) forwardedArgs.push(`--no-stream`);
if (args.iterations !== undefined) forwardedArgs.push(`--iterations=${args.iterations}`);
if (args.noAutoHalt) forwardedArgs.push(`--no-auto-halt`);
if (args.json) forwardedArgs.push(`--json`);
if (args.verbose) forwardedArgs.push(`--verbose`);
if (args.attachBundle && args.attachBundle.length > 0) {
  args.attachBundle.forEach((b: string) => forwardedArgs.push(`--attach-bundle=${b}`));
}

if (args.question) {
  let q = Array.isArray(args.question) ? args.question.join(' ') : args.question;
  forwardedArgs.push(`"${q.replace(/"/g, '\\"')}"`);
}

const argsString = forwardedArgs.join(' ');
researchWorkflow.emitRunScript(`ah-lib/dist/loops/rigid/research.js ${argsString}`);
