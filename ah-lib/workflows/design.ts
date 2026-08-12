/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { Workflow } from '@agent-harbor/workflow-sdk';

const designWorkflow = new Workflow({
  name: '/design',
  description: 'Design visual assets and websites via a Manager Agent',
});

designWorkflow.addArgument('target', 'What to design (e.g. logo, website)');
designWorkflow.addArgument('prompt', 'Design prompt or requirements');
designWorkflow.addOption('--loop <mode>', 'Loop mode (rigid|agentic)');
designWorkflow.addOption('--agent <name>', 'Implementation agent (repeatable)', {
  repeatable: true,
});
designWorkflow.addOption('--manager <name>', 'Agent to run the design campaign');
designWorkflow.addOption('--model <name>', 'Model override for the manager');
designWorkflow.addOption('--workspace <path>', 'Workspace path');
designWorkflow.addOption('--working-copy <mode>', 'Working copy mode');
designWorkflow.addOption('--fs-snapshots <provider>', 'Filesystem snapshots provider');
designWorkflow.addOption('--dry-run', 'Render the campaign prompt and exit');
designWorkflow.addOption('--non-interactive', 'Non-interactive mode');
designWorkflow.addOption('--styles <name>', 'Style direction to explore (repeatable)', {
  repeatable: true,
});
designWorkflow.addOption('--concepts <count>', 'How many concepts to explore concurrently');
designWorkflow.addOption('--max-rounds <count>', 'Visual-iteration rounds per concept');
designWorkflow.addOption('--score-threshold <score>', 'Review score a concept must reach (1-10)');
designWorkflow.addOption('--content-dir <dir>', 'Directory the concept previews are served from');

const args = designWorkflow.parse(process.argv);

const target = args.target as string | undefined;
if (!target) {
  console.error('No design target given (expected e.g. `logo` or `website`).');
  process.exit(1);
}

const forwarded: string[] = [`--target=${target}`];
if (args.prompt) forwarded.push(`--prompt=${args.prompt}`);
for (const agent of (args.agent as string[] | undefined) ?? []) {
  forwarded.push(`--agent=${agent}`);
}
if (args.manager) forwarded.push(`--manager=${args.manager}`);
if (args.model) forwarded.push(`--model=${args.model}`);
if (args.workspace) forwarded.push(`--workspace=${args.workspace}`);
if (args.workingCopy) forwarded.push(`--working-copy=${args.workingCopy}`);
if (args.fsSnapshots) forwarded.push(`--fs-snapshots=${args.fsSnapshots}`);
if (args.dryRun) forwarded.push('--dry-run');
if (args.nonInteractive) forwarded.push('--non-interactive');
for (const style of (args.styles as string[] | undefined) ?? []) {
  forwarded.push(`--styles=${style}`);
}
if (args.concepts) forwarded.push(`--concepts=${args.concepts}`);
if (args.maxRounds) forwarded.push(`--max-rounds=${args.maxRounds}`);
if (args.scoreThreshold) forwarded.push(`--score-threshold=${args.scoreThreshold}`);
if (args.contentDir) forwarded.push(`--content-dir=${args.contentDir}`);

const loopMode = (args.loop as string | undefined) ?? 'agentic';

if (loopMode === 'rigid') {
  designWorkflow.emitRunScript('ah-lib/dist/loops/rigid/design.js', forwarded);
} else if (loopMode === 'agentic') {
  designWorkflow.emitRunScript('ah-lib/dist/loops/agentic/design.js', forwarded);
} else {
  console.error(`Unknown loop mode: ${loopMode} (expected rigid|agentic)`);
  process.exit(1);
}
