/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The name the activity feed's agent rows carry (the April chat-style feed:
 * "Opus 4.7 · edited 3 files"): the session's agent display name, else its
 * model said the way people say it (the one mapping,
 * `@agent-harbor/webui-shared/lib/model-display-name`), else its agent's name.
 */

import type { Agent } from '@agent-harbor/rest-client';
import { modelDisplayName } from '@agent-harbor/webui-shared/lib/model-display-name';

/** `claude-code` → "Claude Code". */
function agentTypeName(type: string): string {
  return type
    .split(/[-_]/)
    .filter(Boolean)
    .map(word => word.charAt(0).toUpperCase() + word.slice(1))
    .join(' ');
}

/** The agent rows' sender: the display name, else the model, else the agent; undefined: none known. */
export function agentDisplayName(agent: Partial<Agent> | null | undefined): string | undefined {
  if (!agent) return undefined;
  if (agent.display_name?.trim()) return agent.display_name.trim();
  const model = agent.settings?.['model'];
  const name = typeof model === 'string' ? modelDisplayName(model) : '';
  if (name) return name;
  return agent.type ? agentTypeName(agent.type) : undefined;
}

/** The session's model id (`settings.model`), when it names a model; undefined: none. */
export function agentModelId(agent: Partial<Agent> | null | undefined): string | undefined {
  const model = agent?.settings?.['model'];
  return typeof model === 'string' && modelDisplayName(model) ? model.trim() : undefined;
}
