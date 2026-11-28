/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AgentAvatar — small chip representing one active session.
 *
 * Drives the live-agents row appended to SessionBreadcrumbs on the task
 * details page and brands the Manager popup trigger. Combines a role
 * colour, a 2-3 letter glyph, and a status pulse.
 */

import { Show, type JSX } from 'solid-js';
import type { SessionRole } from '~/viewmodel/session-breadcrumbs-vm';
import { ROLE_COLOR, ROLE_GLYPH, ROLE_LABEL, type ActiveAgent } from './agent-roles';

export interface AgentAvatarProps {
  agent: ActiveAgent;
  /** Highlights the avatar when its session is the current message target. */
  isSelected?: boolean;
  /** "sm" = 22px chip, "md" = 28px (default), "lg" = 36px. */
  size?: 'sm' | 'md' | 'lg';
  /** Hide the pulsing status dot (used by the manager chevron group header). */
  hideStatus?: boolean;
  onClick?: () => void;
}

const SIZE_PX: Record<NonNullable<AgentAvatarProps['size']>, number> = {
  sm: 22,
  md: 28,
  lg: 36,
};

export function AgentAvatar(props: AgentAvatarProps): JSX.Element {
  const size = () => props.size ?? 'md';
  const px = () => SIZE_PX[size()];
  const color = () => ROLE_COLOR[props.agent.role as SessionRole] ?? '#6b7280';
  const glyph = () => ROLE_GLYPH[props.agent.role as SessionRole] ?? '?';
  const label = () => ROLE_LABEL[props.agent.role as SessionRole] ?? props.agent.role;
  const isRunning = () => props.agent.status === 'running';

  return (
    <button
      type="button"
      onClick={() => props.onClick?.()}
      class={`
        relative inline-flex items-center justify-center
        rounded-full font-mono font-bold cursor-pointer
        transition-all duration-150
        focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
        ${props.isSelected ? 'ring-2 ring-cyan-300 ring-offset-2 ring-offset-surface-page scale-105' : 'hover:scale-105'}
      `}
      style={{
        width: `${px()}px`,
        height: `${px()}px`,
        'background-color': `${color()}1f`,
        color: color(),
        border: `1px solid ${color()}66`,
        'font-size': `${Math.round(px() * 0.36)}px`,
      }}
      title={`${label()} — ${props.agent.label}`}
      aria-label={`Switch to ${label()}: ${props.agent.label}`}
      data-testid={`agent-avatar-${props.agent.id}`}
      data-role={props.agent.role}
      data-selected={props.isSelected ? 'true' : 'false'}
    >
      <span aria-hidden="true">{glyph()}</span>
      <Show when={!props.hideStatus}>
        <span
          class={`
            absolute -bottom-0.5 -right-0.5 rounded-full border border-surface-page
            ${isRunning() ? 'animate-pulse motion-running' : ''}
          `}
          style={{
            width: `${Math.max(6, Math.round(px() * 0.28))}px`,
            height: `${Math.max(6, Math.round(px() * 0.28))}px`,
            'background-color':
              props.agent.status === 'failed'
                ? '#f87171'
                : props.agent.status === 'paused'
                  ? '#facc15'
                  : isRunning()
                    ? '#22d3ee'
                    : '#4ade80',
          }}
          aria-hidden="true"
        />
      </Show>
    </button>
  );
}

export default AgentAvatar;
