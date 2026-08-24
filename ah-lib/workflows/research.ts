/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The `/research` router. The bare form runs feature DISCOVERY; `refine`,
 * `consolidate` and `status` are the shared refinement lifecycle, reaching the
 * SAME loop scripts `/spec` and `/plan` reach, told apart only by `--domain`.
 * The flag surface and the script table both come from
 * `@agent-harbor/workflow-sdk` (`refinement-cli.ts`), so a research campaign is
 * the spec campaign with a different framing and a different ledger — not a
 * second implementation of one.
 */

import {
  addRefinementCampaignOptions,
  domainFlag,
  forwardRefinementCampaignFlags,
  refinementLoopScript,
  Workflow,
} from '@agent-harbor/workflow-sdk';

const researchWorkflow = new Workflow({
  name: '/research',
  description: 'Feature discovery and completeness refinement',
});

researchWorkflow.addOption('--service <name>', 'Specific chat service');
researchWorkflow.addOption('--all', 'Fan out to all services');
researchWorkflow.addOption('--include <list>', 'Include service (repeatable)', {
  repeatable: true,
});
researchWorkflow.addOption('--exclude <list>', 'Exclude service (repeatable)', {
  repeatable: true,
});
researchWorkflow.addOption('--allow-login', 'Allow login');
researchWorkflow.addOption('--browser-profile <name>', 'Browser profile');
researchWorkflow.addOption('--timeout <sec>', 'Timeout');
researchWorkflow.addOption('--stream', 'Enable streaming');
researchWorkflow.addOption('--no-stream', 'Disable streaming');
researchWorkflow.addOption('--iterations <count>', 'Number of iterations');
researchWorkflow.addOption('--no-auto-halt', 'Disable auto halt');
researchWorkflow.addOption('--verbose', 'Verbose output');
researchWorkflow.addOption('--attach-bundle <name>', 'Attach context bundle (repeatable)', {
  repeatable: true,
});

researchWorkflow.addOption('--output-dir <dir>', 'Directory for output feature files');
researchWorkflow.addOption('--project-name <name>', 'Project name for directory naming');
researchWorkflow.addOption('--with-agents', 'Include local agents');
researchWorkflow.addOption('--only-agents', 'Only use local agents');
researchWorkflow.addOption('--model <name>', 'Specific model');
researchWorkflow.addOption('--json', 'JSON output');

// The refinement lifecycle's surface, declared once for all three domains. The
// six names skipped are ones the discovery pipeline already owns with its own
// wording; commander refuses a duplicate, and silently redefining a router's
// own flag from the shared table would be a worse cure than the disease.
addRefinementCampaignOptions(researchWorkflow, [
  'output-dir',
  'project-name',
  'with-agents',
  'only-agents',
  'model',
  'json',
]);

researchWorkflow.addArgument('action', 'The research action (new|refine|consolidate|status)');
researchWorkflow.addArgument('question', 'Project description');

const args = researchWorkflow.parse(process.argv);

// `ah research "build a task app"` has no action token, and it must keep
// working: an unrecognised first positional IS the description. Only the
// lifecycle actions and the explicit `new` are read as actions, so the
// discovery pipeline stays the default rather than a fallback nobody declared.
const RESEARCH_ACTIONS = ['new', 'refine', 'consolidate', 'status'];
const first = args.action as string | undefined;
const isAction = first !== undefined && RESEARCH_ACTIONS.includes(first);
const action = isAction ? first : 'new';
const target = isAction ? (args.question as string | undefined) : first;

const forwarded: string[] = [];
if (args.service) forwarded.push(`--service=${args.service}`);
if (args.all) forwarded.push('--all');
for (const include of (args.include as string[] | undefined) ?? []) {
  forwarded.push(`--include=${include}`);
}
for (const exclude of (args.exclude as string[] | undefined) ?? []) {
  forwarded.push(`--exclude=${exclude}`);
}
if (args.allowLogin) forwarded.push('--allow-login');
if (args.browserProfile) forwarded.push(`--browser-profile=${args.browserProfile}`);
if (args.timeout) forwarded.push(`--timeout=${args.timeout}`);
// `--stream` / `--no-stream` collapse onto one tri-state key.
if (args.stream === true) forwarded.push('--stream');
else if (args.stream === false) forwarded.push('--no-stream');
if (args.iterations !== undefined) forwarded.push(`--iterations=${args.iterations}`);
// Declared only in its negative form, so commander defaults the key to true.
if (args.autoHalt === false) forwarded.push('--no-auto-halt');
if (args.verbose) forwarded.push('--verbose');
for (const bundle of (args.attachBundle as string[] | undefined) ?? []) {
  forwarded.push(`--attach-bundle=${bundle}`);
}

forwarded.push(...forwardRefinementCampaignFlags(args));

// The router names its own domain; the loop refuses to guess one. See
// `refinementDomainFromArgs`.
forwarded.push(domainFlag('research'));

if (target) forwarded.push(String(target));

if (action === 'new') {
  researchWorkflow.emitRunScript('ah-lib/dist/loops/rigid/research.js', forwarded);
} else {
  const script = refinementLoopScript(action, args);
  if (!script) {
    console.error(`Unknown research action: ${action} (expected new|refine|consolidate|status)`);
    process.exit(1);
  }
  researchWorkflow.emitRunScript(script, forwarded);
}
