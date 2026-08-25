/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The `/plan` router. The bare form GENERATES a milestone plan; `refine`,
 * `consolidate` and `status` are the shared refinement lifecycle, reaching the
 * SAME loop scripts `/spec` and `/research` reach, told apart only by
 * `--domain`. The flag surface and the script table both come from
 * `@agent-harbor/workflow-sdk` (`refinement-cli.ts`), so a plan campaign is the
 * spec campaign with a coherence framing and its own ledger — not a second
 * implementation of one.
 */

import {
  addRefinementCampaignOptions,
  domainFlag,
  forwardRefinementCampaignFlags,
  refinementLoopScript,
  Workflow,
} from '@agent-harbor/workflow-sdk';

const planWorkflow = new Workflow({
  name: '/plan',
  description: 'Milestone plan generation and coherence refinement',
});

planWorkflow.addOption('--from-spec <dir>', 'Path to specs directory');
planWorkflow.addOption('--from-features <dir>', 'Path to features directory');
planWorkflow.addOption('--output <file>', 'Output path');
planWorkflow.addOption('--milestones <count>', 'Number of milestones to generate');
planWorkflow.addOption('--service <name>', 'Specific chat service');
planWorkflow.addOption('--all', 'Fan out to all services');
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
planWorkflow.addOption('--related-spec <path>', 'Related spec (repeatable)', { repeatable: true });
planWorkflow.addOption('--directory <dir>', 'Output directory');
planWorkflow.addOption('--force', 'Force overwrite');
planWorkflow.addOption('--skip-gate', 'Bypass the build-from-scratch phase gate');
planWorkflow.addOption('--no-gate', 'Do not run `ah milestone check` on the generated plan');

// The refinement lifecycle's surface, declared once for all three domains. The
// three names skipped are ones the generation pipeline already owns.
addRefinementCampaignOptions(planWorkflow, [
  'with-agents',
  'only-agents',
  'dry-run',
  'auto-answer',
]);
planWorkflow.addOption('--with-agents', 'Include local agents');
planWorkflow.addOption('--only-agents', 'Only use local agents');
planWorkflow.addOption('--dry-run', 'Dry run');
planWorkflow.addOption('--auto-answer <set>', 'Manager consent boundary');

planWorkflow.addArgument('action', 'The plan action (new|refine|consolidate|status)');
planWorkflow.addArgument('goal', 'Goal description');

const args = planWorkflow.parse(process.argv);

// `ah plan "ship the thing"` has no action token, and it must keep working: an
// unrecognised first positional IS the goal. Only the lifecycle actions and the
// explicit `new` are read as actions, so generation stays the default rather
// than a fallback nobody declared.
const PLAN_ACTIONS = ['new', 'refine', 'consolidate', 'status'];
const first = args.action as string | undefined;
const isAction = first !== undefined && PLAN_ACTIONS.includes(first);
const action = isAction ? first : 'new';
const target = isAction ? (args.goal as string | undefined) : first;

const forwarded: string[] = [];
if (args.fromSpec) forwarded.push(`--from-spec=${args.fromSpec}`);
if (args.fromFeatures) forwarded.push(`--from-features=${args.fromFeatures}`);
if (args.output) forwarded.push(`--output=${args.output}`);
if (args.milestones) forwarded.push(`--milestones=${args.milestones}`);
if (args.service) forwarded.push(`--service=${args.service}`);
if (args.all) forwarded.push('--all');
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
for (const spec of (args.relatedSpec as string[] | undefined) ?? []) {
  forwarded.push(`--related-spec=${spec}`);
}
if (args.directory) forwarded.push(`--directory=${args.directory}`);
if (args.force) forwarded.push('--force');
if (args.skipGate) forwarded.push('--skip-gate');
// Declared only in its negative form, so commander defaults the key to true —
// the same tri-state as `--no-final-review` above. Testing truthiness here
// would forward the flag on every run.
if (args.gate === false) forwarded.push('--no-gate');

// Every flag in the shared table is forwarded by the shared forwarder — including
// the four this router DECLARES itself. Skipping a declaration is about who owns
// the wording, not about who forwards the value; forwarding one twice here would
// be the duplication the table exists to remove, one layer down.
forwarded.push(...forwardRefinementCampaignFlags(args));

// The router names its own domain; the loop refuses to guess one. See
// `refinementDomainFromArgs`.
forwarded.push(domainFlag('plan'));

if (target) forwarded.push(String(target));

if (action === 'new') {
  planWorkflow.emitRunScript('ah-lib/dist/loops/rigid/plan.js', forwarded);
} else {
  const script = refinementLoopScript(action, args);
  if (!script) {
    console.error(`Unknown plan action: ${action} (expected new|refine|consolidate|status)`);
    process.exit(1);
  }
  planWorkflow.emitRunScript(script, forwarded);
}
