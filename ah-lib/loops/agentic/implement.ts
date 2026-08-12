/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import * as fs from 'fs';
import * as path from 'path';
import { ahLibPath, parseArgs, runLoop } from '../utils.js';

/**
 * Extract the fenced prompt body under the `## Prompt` heading of a workflow
 * asset — the same convention the Rust `render_agentic_driver_prompt` reads.
 */
function extractFencedPrompt(markdown: string): string | null {
  let inPromptSection = false;
  let inFence = false;
  let prompt = '';

  for (const line of markdown.split('\n')) {
    if (line.startsWith('## Prompt')) {
      inPromptSection = true;
      continue;
    } else if (inPromptSection && line.startsWith('## ')) {
      break;
    }

    if (inPromptSection) {
      if (line.startsWith('```')) {
        if (inFence) {
          return prompt.trim();
        }
        inFence = true;
      } else if (inFence) {
        prompt += line + '\n';
      }
    }
  }
  return null;
}

function executeLoop() {
  const { flags } = parseArgs();

  const workspace = process.cwd();
  const milestoneFile = typeof flags['file'] === 'string' ? flags['file'] : 'plan.milestones.org';
  // The agent name is substituted verbatim, exactly as `ah implement
  // --loop=agentic` does — the driver prompt names an *agent*, and resolving it
  // to a concrete model is the agent launcher's job, not this script's.
  const agent = typeof flags['agent'] === 'string' ? flags['agent'] : 'claude';

  const agentPolicy = flags['pin-agent']
    ? `It is **pinned** (\`--pin-agent\`): use \`${agent}\` for every role — any \`--agent\` override is ignored (\`AH_FORCE_AGENT\` enforces this).`
    : "Only pass `--agent <name>` for a different agent, and only if the user's instructions explicitly ask for one in a given role.";

  const workflowPath = ahLibPath('workflows', 'subagent-milestone-execution.md');
  if (!fs.existsSync(workflowPath)) {
    throw new Error(`Workflow file not found: ${workflowPath}`);
  }

  const body = extractFencedPrompt(fs.readFileSync(workflowPath, 'utf8'));
  if (!body) {
    throw new Error(`No fenced prompt block found under ## Prompt in ${workflowPath}`);
  }

  const substituted = body
    .replaceAll('${milestone_file_path}', path.resolve(milestoneFile))
    .replaceAll('${workspace}', workspace)
    .replaceAll('${agent}', agent)
    .replaceAll('${agent_policy}', agentPolicy);

  if (flags['dry-run']) {
    console.log('Outer loop mode: agentic');
    console.log(`Driver execution location: ${workspace}`);
    console.log('@dry-run-prompt');
    console.log(substituted);
    console.log('@end-dry-run-prompt');
    return;
  }

  // Launching the supervisor needs the campaign REST server, the relaunch
  // watchdog and the `AH_FORCE_AGENT`/PATH wiring that `ah implement
  // --loop=agentic` owns natively; this script only renders the prompt.
  throw new Error(
    'Launching the agentic campaign from the workflow engine is not implemented yet — ' +
      'run `ah implement --loop=agentic` (add --dry-run here to inspect the driver prompt).',
  );
}

runLoop('agentic implement loop', executeLoop);
