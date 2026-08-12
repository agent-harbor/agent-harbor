/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The agentic refinement loop — the DEFAULT for `ah spec refine`.
 *
 * There is no fixed loop here by design: a supervising agent drives the
 * campaign, calling rigid `ah` tools for every mechanical step and deciding
 * itself when its turn is done. Its playbook is the canonical
 * `ah-lib/workflows/subagent-spec-refinement.md`, rendered with the campaign
 * variables the prompt documents.
 */

import * as path from 'path';
import { sdk } from '@agent-harbor/sdk';
import {
  extractFencedPrompt,
  renderTemplate,
  unresolvedPlaceholders,
} from '@agent-harbor/workflow-sdk';
import {
  emitDryRunPrompt,
  flagBool,
  flagString,
  ledgerPathFromArgs,
  parseArgs,
  readAhLibAsset,
  runLoop,
} from '../utils.js';

/** The driver workflow for each refinement domain. */
const DRIVER_WORKFLOW = 'subagent-spec-refinement.md';

function agentPolicyLine(agent: string, pinned: boolean): string {
  return pinned
    ? `It is **pinned** (\`--pin-agent\`): use \`${agent}\` for every role — any \`--agent\` override is ignored (\`AH_FORCE_AGENT\` enforces this).`
    : "Only pass `--agent <name>` for a different agent, and only if the user's instructions explicitly ask for one in a given role.";
}

async function executeAgenticLoop(): Promise<void> {
  const args = parseArgs();
  const projectName = flagString(args, 'project-name', 'unknown');
  const ledgerPath = ledgerPathFromArgs(args, 'spec');
  const workspace = path.resolve(flagString(args, 'workspace', process.cwd()));
  const agent = flagString(args, 'agent', 'claude');

  const raw = readAhLibAsset('workflows', DRIVER_WORKFLOW);
  const body = extractFencedPrompt(raw);
  if (!body) {
    throw new Error(`${DRIVER_WORKFLOW} has no fenced prompt block under \`## Prompt\``);
  }

  let prompt = renderTemplate(body, {
    project_name: projectName,
    milestone_file_path: path.resolve(ledgerPath),
    workspace,
    agent,
    agent_policy: agentPolicyLine(agent, flagBool(args, 'pin-agent')),
  });

  const guidance = flagString(args, 'guidance', '');
  if (guidance) {
    prompt += `\n\n## Operator guidance\n\n${guidance}\n`;
  }

  const unresolved = unresolvedPlaceholders(prompt);
  if (unresolved.length > 0) {
    throw new Error(`${DRIVER_WORKFLOW} left placeholders unsubstituted: ${unresolved.join(', ')}`);
  }

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: agentic');
    console.log(`Campaign: ${projectName}`);
    console.log(`Ledger:   ${path.resolve(ledgerPath)}`);
    emitDryRunPrompt(prompt);
    return;
  }

  const session = await sdk.spawnSession({
    role: 'supervisor',
    prompt,
    metadata: { projectName, loopMode: 'agentic', ledgerPath: path.resolve(ledgerPath) },
  });

  console.log(`Agentic loop session spawned with ID: ${session.id}`);
}

runLoop('agentic refinement loop', executeAgenticLoop);
