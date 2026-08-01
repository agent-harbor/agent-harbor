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

const args = designWorkflow.parse(process.argv);

if (args.loop === 'rigid') {
  designWorkflow.emitRunScript('ah-lib/dist/loops/rigid/design.js');
} else {
  console.log(`
You are the Manager Agent orchestrating a design campaign for: ${args.target}
Prompt: ${args.prompt}
Please execute the design loop dynamically.
  `);
}
