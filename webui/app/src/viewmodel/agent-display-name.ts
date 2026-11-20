/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The name the activity feed's agent rows carry (the April chat-style feed:
 * "Opus 4.7 · edited 3 files"): the session's agent display name, else its
 * model said the way people say it, else its agent's name.
 */

import type { Agent } from '@agent-harbor/rest-client';

/** `claude-opus-4-7` → "Opus 4.7", `gpt-5.1-codex` → "GPT 5.1 Codex"; '' when not a model id. */
export function modelDisplayName(model: string): string {
  const id = model.trim().replace(/^anthropic\//, '');
  if (!id) return '';
  const claude = /^claude-(opus|sonnet|haiku)-(\d+)(?:[-.](\d+))?/i.exec(id);
  if (claude) {
    const family = claude[1]!.charAt(0).toUpperCase() + claude[1]!.slice(1).toLowerCase();
    return `${family} ${claude[2]}${claude[3] ? `.${claude[3]}` : ''}`;
  }
  return id
    .split(/[-_]/)
    .filter(Boolean)
    .map(word => (/^gpt$/i.test(word) ? 'GPT' : word.charAt(0).toUpperCase() + word.slice(1)))
    .join(' ');
}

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
  if (typeof model === 'string' && modelDisplayName(model)) return modelDisplayName(model);
  return agent.type ? agentTypeName(agent.type) : undefined;
}
