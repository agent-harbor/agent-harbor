/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The agentic implementation campaign — Axis A `agentic`: "a live agent session
 * drives every step via `ah` commands + sub-agents, no fixed loop"
 * (`specs/Public/Adaptive-Execution-Loops.milestones.org` line 20).
 *
 * There is no loop here by design. This script renders the canonical driver
 * playbook (`ah-lib/workflows/subagent-milestone-execution.md`) with the
 * campaign's variables and hands the launch back to `ah` through
 * `@launch-supervisor`.
 *
 * The split is the same one `ah-lib/loops/agentic/spec-refine.ts` makes, for the
 * same reason: the loop owns the campaign's CONTRACT — which playbook the
 * supervisor gets, how its variables are filled in, and what the mode means by
 * "done" — while `ah` owns process supervision: the shared campaign REST server,
 * working-copy isolation, the agent pin, the consent boundary, and the relaunch
 * watchdog. Re-implementing the watchdog here would put "relaunch or not" in two
 * places, and a supervisor relaunched after it had already finished silently
 * re-does work the milestone gate has already accepted.
 *
 * No completion probe is wired. The supervisor decides for itself when the plan
 * is exhausted and ends its turn, so a clean exit ends the campaign and the
 * watchdog is pure crash-resume — the same contract the native
 * `ah implement --loop agentic` has always had (`max_relaunches: 0`).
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
  parseArgs,
  readAhLibAsset,
  requireNamedAgent,
  runLoop,
  writeSupervisorPrompt,
} from '../utils.js';
import { rejectAgenticSessionTimeout } from '../milestone-execution.js';

/** The driver playbook the supervising agent is given. */
const DRIVER_WORKFLOW = 'subagent-milestone-execution.md';

function agentPolicyLine(agent: string, pinned: boolean): string {
  return pinned
    ? `It is **pinned** (\`--pin-agent\`): use \`${agent}\` for every role — any \`--agent\` override is ignored (\`AH_FORCE_AGENT\` enforces this).`
    : "Only pass `--agent <name>` for a different agent, and only if the user's instructions explicitly ask for one in a given role.";
}

function executeLoop(): void {
  const args = parseArgs();

  rejectAgenticSessionTimeout(args);

  const workspace = path.resolve(flagString(args, 'workspace', process.cwd()));
  const milestoneFile = path.resolve(flagString(args, 'file', 'plan.milestones.org'));
  // The agent name is substituted verbatim, exactly as the native
  // `ah implement --loop=agentic` did — the driver prompt names an *agent*, and
  // resolving it to a concrete model is the launcher's job, not this script's.
  //
  // NAMED, never defaulted: see `requireNamedAgent`. This site had the same
  // `'claude'` fallback M22 found one loop over, and it is the same hazard —
  // the playbook this loop renders tells the supervisor which agent it IS, so a
  // defaulted name makes the campaign's own prompt state something the
  // invocation never said.
  const agent = requireNamedAgent(args, '`ah implement --loop agentic`');
  const pinAgent = flagBool(args, 'pin-agent');

  const body = extractFencedPrompt(readAhLibAsset('workflows', DRIVER_WORKFLOW));
  if (!body) {
    throw new Error(`${DRIVER_WORKFLOW} has no fenced prompt block under \`## Prompt\``);
  }

  let prompt = renderTemplate(body, {
    milestone_file_path: milestoneFile,
    workspace,
    agent,
    agent_policy: agentPolicyLine(agent, pinAgent),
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
    throw new Error(`${DRIVER_WORKFLOW} left placeholders unsubstituted: ${unresolved.join(', ')}`);
  }

  if (flagBool(args, 'dry-run')) {
    console.log('=== Dry Run: agentic outer loop ===\n');
    console.log('Outer loop mode: agentic');
    console.log(`Milestone strategy: ${flagString(args, 'milestone-strategy', 'single')}`);
    console.log(`Milestones file: ${milestoneFile}`);
    console.log(`Workspace: ${workspace}`);
    console.log(`Supervising agent: ${agent}`);
    const model = flagOptional(args, 'model');
    if (model) console.log(`Model: ${model}`);
    console.log(
      `Execution: working-copy=${flagString(args, 'working-copy', 'in-place')}, no_sandbox=${flagBool(args, 'no-sandbox')}`,
    );
    emitDryRunPrompt(prompt);
    console.log('=== End of dry run (no agent was launched) ===');
    return;
  }

  const promptFile = writeSupervisorPrompt(workspace, prompt);
  const model = flagOptional(args, 'model');
  const autoAnswer = flagList(args, 'auto-answer');

  emitLaunchSupervisor({
    agent,
    ...(model ? { model } : {}),
    workingCopy: flagString(args, 'working-copy', 'in-place'),
    pinAgent,
    workspace,
    campaignLabel: `milestones=${milestoneFile}`,
    promptFile,
    // Pure crash-resume with no probe would relaunch a supervisor that had
    // already finished, so the milestone campaign keeps the native default of a
    // single authoritative run unless the operator asks for a watchdog.
    maxRelaunches: flagNumber(args, 'max-relaunches', 0),
    ...(autoAnswer.length > 0 ? { autoAnswer } : {}),
    ...(flagOptional(args, 'remote-server')
      ? { remoteServer: flagString(args, 'remote-server', '') }
      : {}),
    completionProbe: { kind: 'none' },
  });
}

runLoop('agentic implement loop', executeLoop);
