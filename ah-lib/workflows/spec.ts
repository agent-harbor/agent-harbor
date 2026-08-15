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
specWorkflow.addOption('--from-features <dir>', 'Feature catalog directory to seed the suite');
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
specWorkflow.addOption('--reviewers <spec>', 'Reviewer as provider[:persona] (repeatable)', {
  repeatable: true,
});
specWorkflow.addOption('--bundles <name>', 'Subsystem bundle to refine (repeatable)', {
  repeatable: true,
});
specWorkflow.addOption('--rounds <n>', 'Cap the campaign at N rounds per subsystem');
specWorkflow.addOption('--until-converged', 'Run to the convergence gate (default)');
specWorkflow.addOption('--guidance <text>', 'Operator steering guidance for the campaign');
specWorkflow.addOption('--work-dir <dir>', 'Directory for bundles, reviews and round artifacts');
specWorkflow.addOption('--project-dir <dir>', 'Directory the specification documents live in');
specWorkflow.addOption(
  '--delivery <mode>',
  'How applied edits reach you (commit|no-commit|branch|pr)',
);
specWorkflow.addOption('--deep-research', 'Dispatch reviews in deep-research modality');
specWorkflow.addOption('--deep-think', 'Dispatch reviews in deep-think modality (default)');
specWorkflow.addOption('--instant', 'Dispatch reviews in instant modality');
specWorkflow.addOption('--ledger-root <dir>', 'Directory holding the refinement ledger');
specWorkflow.addOption('--agent <name>', 'Campaign agent for the agentic supervisor');
specWorkflow.addOption('--pin-agent', 'Force the campaign agent for every role');
specWorkflow.addOption('--workspace <dir>', 'Repository working copy the campaign runs in');
specWorkflow.addOption('--model <name>', 'Model override for the supervising agent');
specWorkflow.addOption('--working-copy <mode>', 'Working-copy isolation for the supervisor');
specWorkflow.addOption('--max-relaunches <n>', 'Relaunch budget for the crash watchdog');
specWorkflow.addOption('--auto-answer <set>', 'Manager consent boundary for the campaign');
specWorkflow.addOption('--remote-server <url>', 'Campaign REST server (skips auto-start)');
specWorkflow.addOption('--dry-run', 'Render the driver prompt and exit');
specWorkflow.addOption('--json', 'Machine-readable status output');

const args = specWorkflow.parse(process.argv);
const action = args.action as string | undefined;

const forwarded: string[] = [];
if (args.deep) forwarded.push('--deep');
if (args.quick) forwarded.push('--quick');
if (args.outputDir) forwarded.push(`--output-dir=${args.outputDir}`);
if (args.projectName) forwarded.push(`--project-name=${args.projectName}`);
if (args.fromFeatures) forwarded.push(`--from-features=${args.fromFeatures}`);
if (args.service) forwarded.push(`--service=${args.service}`);
if (args.all) forwarded.push('--all');
if (args.withAgents) forwarded.push('--with-agents');
if (args.onlyAgents) forwarded.push('--only-agents');
if (args.include) forwarded.push(`--include=${args.include}`);
if (args.exclude) forwarded.push(`--exclude=${args.exclude}`);
if (args.allowLogin) forwarded.push('--allow-login');
if (args.browserProfile) forwarded.push(`--browser-profile=${args.browserProfile}`);
if (args.timeout) forwarded.push(`--timeout=${args.timeout}`);
// `--stream` / `--no-stream` collapse onto one tri-state key; forward the
// explicit choice and stay silent when the user made none.
if (args.stream === true) forwarded.push('--stream');
else if (args.stream === false) forwarded.push('--no-stream');
if (args.loop) forwarded.push(`--loop=${args.loop}`);
if (args.reviewOnly) forwarded.push('--review-only');
if (args.applyFindings) forwarded.push(`--apply-findings=${args.applyFindings}`);
for (const reviewer of (args.reviewers as string[] | undefined) ?? []) {
  forwarded.push(`--reviewers=${reviewer}`);
}
for (const bundle of (args.bundles as string[] | undefined) ?? []) {
  forwarded.push(`--bundles=${bundle}`);
}
if (args.rounds) forwarded.push(`--rounds=${args.rounds}`);
if (args.untilConverged) forwarded.push('--until-converged');
if (args.guidance) forwarded.push(`--guidance=${args.guidance}`);
if (args.workDir) forwarded.push(`--work-dir=${args.workDir}`);
if (args.projectDir) forwarded.push(`--project-dir=${args.projectDir}`);
if (args.delivery) forwarded.push(`--delivery=${args.delivery}`);
if (args.deepResearch) forwarded.push('--deep-research');
if (args.deepThink) forwarded.push('--deep-think');
if (args.instant) forwarded.push('--instant');
if (args.ledgerRoot) forwarded.push(`--ledger-root=${args.ledgerRoot}`);
if (args.agent) forwarded.push(`--agent=${args.agent}`);
if (args.pinAgent) forwarded.push('--pin-agent');
if (args.workspace) forwarded.push(`--workspace=${args.workspace}`);
if (args.model) forwarded.push(`--model=${args.model}`);
if (args.workingCopy) forwarded.push(`--working-copy=${args.workingCopy}`);
if (args.maxRelaunches) forwarded.push(`--max-relaunches=${args.maxRelaunches}`);
if (args.autoAnswer) forwarded.push(`--auto-answer=${args.autoAnswer}`);
if (args.remoteServer) forwarded.push(`--remote-server=${args.remoteServer}`);
if (args.dryRun) forwarded.push('--dry-run');
if (args.json) forwarded.push('--json');

if (args.target) forwarded.push(String(args.target));

if (action === 'new') {
  specWorkflow.emitRunScript('ah-lib/dist/loops/rigid/spec-new.js', forwarded);
} else if (action === 'refine') {
  if (args.reviewOnly) {
    specWorkflow.emitRunScript('ah-lib/dist/loops/subcommands/spec-review-only.js', forwarded);
  } else if (args.applyFindings) {
    specWorkflow.emitRunScript('ah-lib/dist/loops/subcommands/spec-apply-findings.js', forwarded);
  } else if (args.loop === 'rigid') {
    specWorkflow.emitRunScript('ah-lib/dist/loops/rigid/spec-refine.js', forwarded);
  } else if (args.loop === 'smart') {
    specWorkflow.emitRunScript('ah-lib/dist/loops/smart/spec-refine.js', forwarded);
  } else {
    // The supervising-agent campaign. The script reads `--loop` and picks the
    // watchdog's completion contract from it (see `completionProbeFor`), so a
    // gate-driven mode routed here keeps its deterministic stop.
    specWorkflow.emitRunScript('ah-lib/dist/loops/agentic/spec-refine.js', forwarded);
  }
} else if (action === 'consolidate') {
  specWorkflow.emitRunScript('ah-lib/dist/loops/smart/spec-consolidate.js', forwarded);
} else if (action === 'status') {
  specWorkflow.emitRunScript('ah-lib/dist/loops/subcommands/spec-status.js', forwarded);
} else {
  console.error(
    `Unknown spec action: ${action ?? '<missing>'} (expected new|refine|consolidate|status)`,
  );
  process.exit(1);
}
