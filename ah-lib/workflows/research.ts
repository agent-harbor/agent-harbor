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
researchWorkflow.addOption('--include <list>', 'Include service (repeatable)', {
  repeatable: true,
});
researchWorkflow.addOption('--exclude <list>', 'Exclude service (repeatable)', {
  repeatable: true,
});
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
researchWorkflow.addOption('--attach-bundle <name>', 'Attach context bundle (repeatable)', {
  repeatable: true,
});
researchWorkflow.addArgument('question', 'Project description');

const args = researchWorkflow.parse(process.argv);

const forwarded: string[] = [];
if (args.outputDir) forwarded.push(`--output-dir=${args.outputDir}`);
if (args.projectName) forwarded.push(`--project-name=${args.projectName}`);
if (args.service) forwarded.push(`--service=${args.service}`);
if (args.all) forwarded.push('--all');
if (args.withAgents) forwarded.push('--with-agents');
if (args.onlyAgents) forwarded.push('--only-agents');
for (const include of (args.include as string[] | undefined) ?? []) {
  forwarded.push(`--include=${include}`);
}
for (const exclude of (args.exclude as string[] | undefined) ?? []) {
  forwarded.push(`--exclude=${exclude}`);
}
if (args.allowLogin) forwarded.push('--allow-login');
if (args.model) forwarded.push(`--model=${args.model}`);
if (args.browserProfile) forwarded.push(`--browser-profile=${args.browserProfile}`);
if (args.timeout) forwarded.push(`--timeout=${args.timeout}`);
// `--stream` / `--no-stream` collapse onto one tri-state key.
if (args.stream === true) forwarded.push('--stream');
else if (args.stream === false) forwarded.push('--no-stream');
if (args.iterations !== undefined) forwarded.push(`--iterations=${args.iterations}`);
// Declared only in its negative form, so commander defaults the key to true.
if (args.autoHalt === false) forwarded.push('--no-auto-halt');
if (args.json) forwarded.push('--json');
if (args.verbose) forwarded.push('--verbose');
for (const bundle of (args.attachBundle as string[] | undefined) ?? []) {
  forwarded.push(`--attach-bundle=${bundle}`);
}

if (args.question) forwarded.push(String(args.question));

researchWorkflow.emitRunScript('ah-lib/dist/loops/rigid/research.js', forwarded);
