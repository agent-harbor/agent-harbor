/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The `/design-first` router: research a new product with the first mockup put
 * to the user concurrently with Phase 1, ahead of Phase 4, and a plan that
 * keeps the durable design workspace. See `ah-lib/loops/rigid/design-first.ts`.
 */

import { Workflow } from '@agent-harbor/workflow-sdk';

const designFirstWorkflow = new Workflow({
  name: '/design-first',
  description: 'Research a product with the first mockup asked before the feature catalog',
});

designFirstWorkflow.addArgument('description', 'What the user asked for');
designFirstWorkflow.addOption('--facets <name>', 'Phase 1 discovery facet (repeatable)', {
  repeatable: true,
});
designFirstWorkflow.addOption('--project-name <name>', 'Project name for directory naming');
designFirstWorkflow.addOption('--output-dir <dir>', 'Where the research and the plan are written');
designFirstWorkflow.addOption('--mockup-dir <dir>', 'Where the first mockup is written');
designFirstWorkflow.addOption('--agent <name>', 'Agent every phase runs');
designFirstWorkflow.addOption('--poll-ms <ms>', 'How often pending questions are read');
designFirstWorkflow.addOption('--dry-run', 'Render the first-mockup prompt and exit');

const args = designFirstWorkflow.parse(process.argv);

const forwarded: string[] = [];
for (const facet of (args.facets as string[] | undefined) ?? []) {
  forwarded.push(`--facets=${facet}`);
}
if (args.projectName) forwarded.push(`--project-name=${args.projectName}`);
if (args.outputDir) forwarded.push(`--output-dir=${args.outputDir}`);
if (args.mockupDir) forwarded.push(`--mockup-dir=${args.mockupDir}`);
if (args.agent) forwarded.push(`--agent=${args.agent}`);
if (args.pollMs) forwarded.push(`--poll-ms=${args.pollMs}`);
if (args.dryRun) forwarded.push('--dry-run');
if (args.description) forwarded.push(String(args.description));

designFirstWorkflow.emitRunScript('ah-lib/dist/loops/rigid/design-first.js', forwarded);
