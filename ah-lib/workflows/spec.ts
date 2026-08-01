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

specWorkflow.addOption('--loop <mode>', 'Loop mode (rigid|smart|agentic)');
specWorkflow.addOption('--project-name <name>', 'Project name');
specWorkflow.addOption('--review-only', 'Review only flag');
specWorkflow.addOption('--apply-findings <file>', 'Apply findings file path');

const parsed = specWorkflow.parse(process.argv);
const args = parsed.args || parsed; // Fallback if workflow-sdk isn't updated
const options = parsed.options || parsed;
const action = args.action || parsed.action;
let forwardedArgs = [];
if (args.target || parsed.target) {
  forwardedArgs.push(`--project-name`);
  forwardedArgs.push(args.target || parsed.target);
} else if (options['project-name'] || options.projectName) {
  forwardedArgs.push(`--project-name`);
  forwardedArgs.push(options['project-name'] || options.projectName);
}
if (options['apply-findings'] || options.applyFindings) {
  forwardedArgs.push(`--apply-findings`);
  forwardedArgs.push(options['apply-findings'] || options.applyFindings);
}
if (options['loop'] || options.loop) {
  forwardedArgs.push(`--loop`);
  forwardedArgs.push(options['loop'] || options.loop);
}
const argsString = forwardedArgs.join(' ');

if (action === 'new') {
  specWorkflow.emitRunScript(`ah-lib/dist/loops/rigid/spec-new.js ${argsString}`.trim());
} else if (action === 'refine') {
  if (options['review-only'] || options.reviewOnly) {
    specWorkflow.emitRunScript(
      `ah-lib/dist/loops/subcommands/spec-review-only.js ${argsString}`.trim(),
    );
  } else if (options['apply-findings'] || options.applyFindings) {
    specWorkflow.emitRunScript(
      `ah-lib/dist/loops/subcommands/spec-apply-findings.js ${argsString}`.trim(),
    );
  } else if (options.loop === 'rigid') {
    specWorkflow.emitRunScript(`ah-lib/dist/loops/rigid/spec-refine.js ${argsString}`.trim());
  } else if (options.loop === 'smart') {
    specWorkflow.emitRunScript(`ah-lib/dist/loops/smart/spec-refine.js ${argsString}`.trim());
  } else {
    // Default to agentic loop
    specWorkflow.emitRunScript(`ah-lib/dist/loops/agentic/spec-refine.js ${argsString}`.trim());
  }
} else if (action === 'status') {
  specWorkflow.emitRunScript(`ah-lib/dist/loops/subcommands/spec-status.js ${argsString}`.trim());
} else {
  console.error(`Unknown spec action: ${action}`);
  process.exit(1);
}
