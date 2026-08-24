/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The supervising-agent refinement campaign — the DEFAULT for `ah spec refine`,
 * and also what `--loop smart` drives.
 *
 * There is no fixed loop here by design: a supervising agent drives the
 * campaign, calling rigid `ah` tools for every mechanical step and deciding
 * itself when its turn is done. Its playbook is the canonical
 * `ah-lib/workflows/subagent-spec-refinement.md`, rendered with the campaign
 * variables the prompt documents.
 *
 * The two modes share this flow and differ in ONE thing — what the relaunch
 * watchdog treats as "done" after an unclean exit:
 *
 * - **agentic** — the supervisor decides when the critical findings are
 *   exhausted and ends its turn naturally. A clean exit ends the campaign; the
 *   watchdog is PURE crash-resume, so no completion probe is wired. Handing it
 *   the ledger gate here would keep relaunching a supervisor that had already
 *   said it was finished.
 * - **smart** — the mechanical convergence gate is the deterministic stop, so
 *   the ledger probe is wired and an unclean exit is relaunched until the
 *   ledger converges.
 *
 * The launch itself is handed back to `ah` through `@launch-supervisor`. See
 * `emitLaunchSupervisor` for why process supervision stays on that side.
 */

import * as path from 'path';
import {
  extractFencedPrompt,
  renderTemplate,
  unresolvedPlaceholders,
} from '@agent-harbor/workflow-sdk';
import {
  emitDryRunPrompt,
  emitLaunchSupervisor,
  flagBool,
  flagList,
  flagNumber,
  flagOptional,
  flagString,
  ledgerPathFromArgs,
  parseArgs,
  readAhLibAsset,
  refinementDomainFromArgs,
  requireNamedAgent,
  runLoop,
  writeSupervisorPrompt,
} from '../utils.js';
import { completionProbeFor } from '../refinement.js';
import type { RefinementDomain } from '@agent-harbor/workflow-sdk';

/**
 * The supervisor's playbook, per refinement domain.
 *
 * Unlike the fixed loops — which share one round body and differ only in the
 * framing fragment substituted into it — the supervising-agent campaign IS its
 * playbook: the document is the whole of what the supervisor does, and the
 * three domains genuinely ask for different campaigns. All three already exist
 * and each documents its own soundness / completeness / coherence mapping.
 *
 * Exhaustive over `RefinementDomain` with no default arm: a fourth domain must
 * name its playbook rather than inherit the spec one.
 */
function driverWorkflowFor(domain: RefinementDomain): string {
  switch (domain) {
    case 'spec':
      return 'subagent-spec-refinement.md';
    case 'research':
      return 'subagent-feature-discovery.md';
    case 'plan':
      return 'subagent-plan-refinement.md';
  }
}

function agentPolicyLine(agent: string, pinned: boolean): string {
  return pinned
    ? `It is **pinned** (\`--pin-agent\`): use \`${agent}\` for every role — any \`--agent\` override is ignored (\`AH_FORCE_AGENT\` enforces this).`
    : "Only pass `--agent <name>` for a different agent, and only if the user's instructions explicitly ask for one in a given role.";
}

async function executeAgenticLoop(): Promise<void> {
  const args = parseArgs();
  const domain = refinementDomainFromArgs(args);
  const driverWorkflow = driverWorkflowFor(domain);
  const projectName = flagString(args, 'project-name', 'unknown');
  const ledgerPath = path.resolve(ledgerPathFromArgs(args, domain));
  const workspace = path.resolve(flagString(args, 'workspace', process.cwd()));
  // The supervising agent is NAMED or the campaign does not start.
  //
  // This line read `flagString(args, 'agent', 'claude')`, and that default is
  // the whole of M22: `ah spec new --deep` hands off here, and for four of the
  // five matrix agents the hand-off carried no name — so the generation half
  // ran as the agent the operator asked for and the refinement campaign ran as
  // Claude. `assert_only_the_named_agent_spoke` caught it for the four; for
  // `claude` itself the same defect was invisible, because the default and the
  // named agent happened to coincide. A default that can hide a defect for one
  // value of the thing it defaults is not a convenience.
  const agent = requireNamedAgent(args, `\`ah ${domain} refine --loop agentic\``);
  const loopMode = flagString(args, 'loop', 'agentic');

  const raw = readAhLibAsset('workflows', driverWorkflow);
  const body = extractFencedPrompt(raw);
  if (!body) {
    throw new Error(`${driverWorkflow} has no fenced prompt block under \`## Prompt\``);
  }

  let prompt = renderTemplate(body, {
    project_name: projectName,
    milestone_file_path: ledgerPath,
    workspace,
    agent,
    agent_policy: agentPolicyLine(agent, flagBool(args, 'pin-agent')),
  });

  // Operator steering: substituted where the playbook exposes the placeholder,
  // otherwise appended under the heading the campaign has always used. The
  // heading is part of the prompt contract, so it does not get to drift.
  const guidance = flagString(args, 'guidance', '').trim();
  if (guidance && !body.includes('${guidance}')) {
    prompt += `\n\n## Operator steering guidance\n\n${guidance}\n`;
  }

  const unresolved = unresolvedPlaceholders(prompt);
  if (unresolved.length > 0) {
    throw new Error(`${driverWorkflow} left placeholders unsubstituted: ${unresolved.join(', ')}`);
  }

  if (flagBool(args, 'dry-run')) {
    console.log(`Outer loop mode: ${loopMode}`);
    console.log(`Domain:   ${domain}`);
    console.log(`Playbook: workflows/${driverWorkflow}`);
    console.log(`Campaign: ${projectName}`);
    console.log(`Ledger:   ${ledgerPath}`);
    emitDryRunPrompt(prompt);
    return;
  }

  const promptFile = writeSupervisorPrompt(workspace, prompt);
  const autoAnswer = flagList(args, 'auto-answer');

  emitLaunchSupervisor({
    agent,
    ...(flagOptional(args, 'model') ? { model: flagString(args, 'model', '') } : {}),
    workingCopy: flagString(args, 'working-copy', 'in-place'),
    pinAgent: flagBool(args, 'pin-agent'),
    workspace,
    campaignLabel: `project=${projectName}`,
    promptFile,
    maxRelaunches: flagNumber(args, 'max-relaunches', 8),
    ...(autoAnswer.length > 0 ? { autoAnswer } : {}),
    ...(flagOptional(args, 'remote-server')
      ? { remoteServer: flagString(args, 'remote-server', '') }
      : {}),
    completionProbe: completionProbeFor(loopMode, ledgerPath),
  });
}

runLoop('agentic refinement loop', executeAgenticLoop);
