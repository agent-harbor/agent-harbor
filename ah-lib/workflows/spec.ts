/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The `/spec` router. `new` runs the generation pipeline; `refine`,
 * `consolidate` and `status` are the SHARED refinement lifecycle, whose flag
 * surface and loop-script table live in `@agent-harbor/workflow-sdk`
 * (`refinement-cli.ts`) and are the same ones `/research` and `/plan` use.
 * `bootstrap-index` hands the native Workspace Index generator its
 * `--workspace` / `--output` (`specs/Spec-Index-Agent.md`
 * § "ah spec bootstrap-index"); it takes no campaign flags and no domain.
 */

import {
  addRefinementCampaignOptions,
  domainFlag,
  forwardRefinementCampaignFlags,
  refinementLoopScript,
  Workflow,
} from '@agent-harbor/workflow-sdk';

const specWorkflow = new Workflow({
  name: '/spec',
  description: 'Specification lifecycle command',
});

specWorkflow.addArgument(
  'action',
  'The spec action (new|refine|consolidate|status|bootstrap-index)',
);
specWorkflow.addArgument('target', 'Description or bundle glob');

// Generation-only knobs.
specWorkflow.addOption('--deep', 'Deep generation mode');
specWorkflow.addOption('--quick', 'Quick generation mode');
specWorkflow.addOption('--from-features <dir>', 'Feature catalog directory to seed the suite');

// Provider fan-out, shared with `spec new`.
specWorkflow.addOption('--service <name>', 'Specific chat service');
specWorkflow.addOption('--all', 'Fan out to all services');
specWorkflow.addOption('--include <list>', 'Include services');
specWorkflow.addOption('--exclude <list>', 'Exclude services');
specWorkflow.addOption('--allow-login', 'Allow login');
specWorkflow.addOption('--browser-profile <name>', 'Browser profile');
specWorkflow.addOption('--timeout <sec>', 'Timeout');
specWorkflow.addOption('--stream', 'Enable streaming');
specWorkflow.addOption('--no-stream', 'Disable streaming');

// `bootstrap-index` only. Its `--workspace <path>` is the campaign surface's
// `--workspace` declared below: one option, read by whichever action runs.
specWorkflow.addOption('--output <path>', 'Workspace Index output file (bootstrap-index)');

// The refinement lifecycle's surface, declared once for all three domains.
addRefinementCampaignOptions(specWorkflow);

const args = specWorkflow.parse(process.argv);
const action = args.action as string | undefined;

const forwarded: string[] = [];
if (args.deep) forwarded.push('--deep');
if (args.quick) forwarded.push('--quick');
if (args.fromFeatures) forwarded.push(`--from-features=${args.fromFeatures}`);
if (args.service) forwarded.push(`--service=${args.service}`);
if (args.all) forwarded.push('--all');
if (args.include) forwarded.push(`--include=${args.include}`);
if (args.exclude) forwarded.push(`--exclude=${args.exclude}`);
if (args.allowLogin) forwarded.push('--allow-login');
if (args.browserProfile) forwarded.push(`--browser-profile=${args.browserProfile}`);
if (args.timeout) forwarded.push(`--timeout=${args.timeout}`);
// `--stream` / `--no-stream` collapse onto one tri-state key; forward the
// explicit choice and stay silent when the user made none.
if (args.stream === true) forwarded.push('--stream');
else if (args.stream === false) forwarded.push('--no-stream');

forwarded.push(...forwardRefinementCampaignFlags(args));

// The router NAMES its domain rather than letting the loop default one.
//
// The three refinement domains share one engine, so the scripts
// `refinementLoopScript` returns below are the same scripts `ah research refine`
// and `ah plan refine` reach; what tells them apart is this token. It is emitted
// here — by the router that knows which command it IS — rather than defaulted
// inside the loop, because a loop that guessed would refine one artifact and
// record into another domain's ledger while every visible signal said the
// campaign was healthy.
forwarded.push(domainFlag('spec'));

if (args.target) forwarded.push(String(args.target));

if (action === 'bootstrap-index') {
  // The native generator takes only these two flags, never the campaign
  // surface or a domain.
  const bootstrap: string[] = [];
  if (args.workspace) bootstrap.push(`--workspace=${String(args.workspace)}`);
  if (args.output) bootstrap.push(`--output=${String(args.output)}`);
  specWorkflow.emitRunScript('ah-lib/dist/loops/subcommands/spec-bootstrap-index.js', bootstrap);
} else if (action === 'new') {
  specWorkflow.emitRunScript('ah-lib/dist/loops/rigid/spec-new.js', forwarded);
} else {
  const script = refinementLoopScript(action ?? '', args);
  if (!script) {
    console.error(
      `Unknown spec action: ${action ?? '<missing>'} (expected new|refine|consolidate|status|bootstrap-index)`,
    );
    process.exit(1);
  }
  specWorkflow.emitRunScript(script, forwarded);
}
