/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AgentAvatar - small chip representing one active session.
 */

import { Show, type JSX } from 'solid-js';
import type { SessionRole } from '../../viewmodel/session-breadcrumbs-vm.js';
import { ROLE_COLOR, ROLE_GLYPH, ROLE_LABEL, type ActiveAgent } from './agent-roles.js';

export interface AgentAvatarProps {
  agent: ActiveAgent;
  /** Highlights the avatar when its session is the current message target. */
  isSelected?: boolean;
  /**
   * "xs" = 16px, the top bar's live-agents pill: a flat circle with the role's
   * initial, a thin ring when selected and a small liveness dot (the operator,
   * 2026-11-18: "make their graphic a bit simpler and make them a bit smaller");
   * "sm" = 22px chip, "md" = 28px (default), "lg" = 36px.
   */
  size?: 'xs' | 'sm' | 'md' | 'lg';
  /** Hide the pulsing status dot. */
  hideStatus?: boolean;
  onClick?: () => void;
}

const SIZE_PX: Record<NonNullable<AgentAvatarProps['size']>, number> = {
  xs: 16,
  sm: 22,
  md: 28,
  lg: 36,
};

/** The status dot's colour. */
const statusColor = (status: ActiveAgent['status']) =>
  status === 'failed'
    ? '#f87171'
    : status === 'paused'
      ? '#facc15'
      : status === 'running'
        ? '#22d3ee'
        : '#4ade80';

export function AgentAvatar(props: AgentAvatarProps): JSX.Element {
  const size = () => props.size ?? 'md';
  const px = () => SIZE_PX[size()];
  const compact = () => size() === 'xs';
  const color = () => ROLE_COLOR[props.agent.role as SessionRole] ?? '#6b7280';
  const label = () => ROLE_LABEL[props.agent.role as SessionRole] ?? props.agent.role;
  // The compact avatar shows the role's initial; the larger ones its glyph.
  const glyph = () =>
    compact()
      ? label().charAt(0).toUpperCase()
      : (ROLE_GLYPH[props.agent.role as SessionRole] ?? '?');
  const isRunning = () => props.agent.status === 'running';
  // The compact avatar shows liveness only when it says something: running
  // (a slow pulse), failed or paused; a finished or queued one has no dot.
  const showStatus = () =>
    !props.hideStatus &&
    (!compact() || ['running', 'failed', 'paused'].includes(props.agent.status));
  const dotPx = () => (compact() ? 5 : Math.max(6, Math.round(px() * 0.28)));

  return (
    <button
      type="button"
      onClick={() => props.onClick?.()}
      class={`
        relative inline-flex flex-none items-center justify-center
        rounded-full font-mono font-bold cursor-pointer
        transition-all duration-150
        focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
        ${
          compact()
            ? props.isSelected
              ? 'ring-1 ring-brand'
              : 'ring-1 ring-surface-card'
            : props.isSelected
              ? 'ring-2 ring-cyan-300 ring-offset-2 ring-offset-surface-page scale-105'
              : 'hover:scale-105'
        }
      `}
      style={{
        width: `${px()}px`,
        height: `${px()}px`,
        'background-color': compact() ? `${color()}33` : `${color()}1f`,
        color: color(),
        ...(compact() ? {} : { border: `1px solid ${color()}66` }),
        'font-size': `${compact() ? 9 : Math.round(px() * 0.36)}px`,
        'line-height': '1',
      }}
      title={`${label()} - ${props.agent.label}`}
      aria-label={`Switch to ${label()}: ${props.agent.label}`}
      data-testid={`agent-avatar-${props.agent.id}`}
      data-role={props.agent.role}
      data-selected={props.isSelected ? 'true' : 'false'}
      data-status={props.agent.status}
    >
      <span aria-hidden="true">{glyph()}</span>
      <Show when={showStatus()}>
        <span
          class={`
            absolute rounded-full
            ${compact() ? '-right-px -bottom-px' : '-bottom-0.5 -right-0.5 border border-surface-page'}
            ${isRunning() ? `animate-pulse motion-running ${compact() ? '[animation-duration:3s]' : ''}` : ''}
          `}
          style={{
            width: `${dotPx()}px`,
            height: `${dotPx()}px`,
            'background-color': statusColor(props.agent.status),
          }}
          data-testid="agent-avatar-status"
          aria-hidden="true"
        />
      </Show>
    </button>
  );
}

export default AgentAvatar;
