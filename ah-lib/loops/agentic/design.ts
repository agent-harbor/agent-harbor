/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The agentic design loop.
 *
 * The playbooks are explicit that a blind rigid loop is the weaker option
 * ("stateless and prone to false convergence"): the Manager should decide each
 * step, hold the state of the visual iteration itself, and judge when the
 * design is actually done. So this loop does not iterate — it assembles the
 * campaign context from ah-lib (the per-target Manager playbook, the matching
 * skill, and the mechanical conventions the rigid loop would have used) and
 * hands the whole thing to one supervisor session that owns the campaign.
 */

import {
  emitDryRunPrompt,
  flagBool,
  flagList,
  flagNumber,
  flagOptional,
  flagString,
  goalOf,
  parseArgs,
  readAhLibAsset,
  renderWorkflowTemplate,
  runLoop,
  runSession,
} from '../utils.js';
import { designTarget } from '../design-targets.js';

/**
 * Review rounds per concept before the campaign presents it as it stands.
 * The stall rule is the normal end; this cap ends a concept whose reviewer
 * never converges. The same default as the rigid loop's.
 */
const DEFAULT_MAX_ROUNDS = 3;

async function executeLoop(): Promise<void> {
  const args = parseArgs();

  const target = flagString(args, 'target', '');
  if (!target) {
    throw new Error('Missing --target argument (e.g. `logo` or `website`)');
  }
  const brief = flagOptional(args, 'prompt') ?? goalOf(args);
  const conventions = designTarget(target);
  const contentDir = flagString(args, 'content-dir', 'previews');
  const maxRounds = flagNumber(args, 'max-rounds', DEFAULT_MAX_ROUNDS);

  // The per-target Manager playbook — the same overridable asset the Rust
  // `AhLib` loader serves as `manager_agent("design/<target>")`. Its absence is
  // the error, not a reason to improvise.
  const playbook = readAhLibAsset('agents', 'manager', 'design', `${target}.md`).trim();
  const skill = conventions.skill
    ? `## Skill: ${conventions.skill}\n\n${readAhLibAsset('skills', `${conventions.skill}.md`).trim()}`
    : '';

  // `--agent` is BOTH the campaign's own agent and the roster the Manager is
  // told about, and it has to be threaded to the session as well as into the
  // prose.
  //
  // Naming the agent only in the prompt was the whole defect: the campaign said
  // "the developer asked for codex" and then spawned the session with no agent
  // field, so the Manager took the daemon's default and `ah design --loop
  // agentic --agent codex` ran Claude while reading a brief about codex. The
  // same defect `ah implement --agent` had and the same one `rigid/design.ts`
  // had — the SESSION is what decides which binary runs, not the prompt.
  const agents = flagList(args, 'agent');
  // The FIRST name, when several are given: `--agent` is one campaign session
  // here (the Manager), while the rest of the roster is the Manager's own
  // choice of implementation agents to spawn, which is what the prose carries.
  const agent = agents[0];
  const campaignPrompt = renderWorkflowTemplate('design/campaign.md', {
    PLAYBOOK: playbook,
    BRIEF: brief || '(none given)',
    CONTENT_DIR: contentDir,
    REQUIRED_ARTIFACTS: conventions.requiredArtifacts.map(a => `\`${a}\``).join(', '),
    PREVIEW_ENTRY: conventions.previewEntry,
    AGENTS:
      agents.length > 0
        ? `The developer asked for these implementation agents: ${agents.join(', ')}.`
        : 'Choose implementation agents yourself; spawn one per direction so the explorations stay independent.',
    SKILL: skill,
    MAX_ROUNDS: String(maxRounds),
  });

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: agentic');
    console.log(`Design target: ${target}`);
    emitDryRunPrompt(campaignPrompt);
    return;
  }

  // WAIT for the campaign, rather than spawning it and returning.
  //
  // The Manager session IS this loop's work: it owns the exploration, the visual
  // iteration and the hand-off to the developer. A loop that returned as soon as
  // the session was created would end the workflow run underneath it — `ah exec`
  // closes the task it opened on every path out, and closing the task revokes the
  // task-scoped SDK credential the Manager needs to spawn its own implementation
  // agents. The run would report success over a campaign that had not started.
  const session = await runSession('design campaign', {
    ...(agent ? { agent } : {}),
    role: 'supervisor',
    prompt: campaignPrompt,
    metadata: { target, loopMode: 'agentic', flags: args.flags },
  });
  console.log(`Design campaign session spawned with ID: ${session.id}`);
}

runLoop('agentic design loop', executeLoop);
