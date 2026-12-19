/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AgentAvatar - small chip representing one active session.
 */

import { Show, type JSX } from 'solid-js';
import type { SessionRole } from '../../viewmodel/session-breadcrumbs-vm.js';
import { format, t } from '../../l10n';
import { ROLE_COLOR, ROLE_GLYPH, ROLE_LABEL, type ActiveAgent } from './agent-roles.js';

export interface AgentAvatarProps {
  agent: ActiveAgent;
  /** Highlights the avatar when its session is the current message target. */
  isSelected?: boolean;
  /**
   * "2xs" = 16px, inside a chip; "xs" = 20px, the top bar's live-agents pill
   * (the operator, 2026-11-18: "make their graphic a bit simpler and make
   * them a bit smaller"); "sm" = 24px, "md" = 28px (default), "lg" = 36px.
   * Every size is the same flat disc with the role's glyph (`MG`, `</>`, …).
   */
  size?: '2xs' | 'xs' | 'sm' | 'md' | 'lg';
  /** Hide the status dot. */
  hideStatus?: boolean;
  onClick?: () => void;
  /**
   * A toggle (`aria-pressed`): whether it is on. The Manager-and-asker pair
   * of the live-agents pill (TDP-AREQ26) uses it; absent: a plain button.
   */
  pressed?: boolean;
  /** The button's accessible name and tooltip, when not "Switch to <role>: <label>". */
  name?: string;
  /** The test id, when not `agent-avatar-<id>`. */
  testId?: string;
}

/**
 * The text on a role's disc: the role's glyph (`MG`, `</>`, `RV`, …;
 * WebUI-PRD.md, Session Breadcrumbs), defined once in `ROLE_GLYPH`, at every
 * size. One glyph per role everywhere: the live-agents pill, the Manager
 * pair and the chips read the same text (TDP-AREQ26).
 */
function roleGlyph(role: string): string {
  return ROLE_GLYPH[role as SessionRole] ?? '?';
}

/**
 * A role's disc alone, not a control: the avatar's look where an agent is
 * named but not chosen (the Manager's disposition chip, TDP-AREQ26).
 */
export function RoleDisc(props: { role: string; size?: AvatarSize }): JSX.Element {
  const size = () => props.size ?? '2xs';
  return (
    <span
      class={AVATAR_DISC_CLASS}
      style={avatarDiscStyle(
        ROLE_COLOR[props.role as SessionRole] ?? 'var(--status-neutral)',
        size(),
      )}
      aria-hidden="true"
      data-testid="role-disc"
      data-role={props.role}
    >
      {roleGlyph(props.role)}
    </span>
  );
}

export type AvatarSize = NonNullable<AgentAvatarProps['size']>;

/** The disc's diameter and its letters' size: never under 11 px (WUI-HF-2). */
const SIZE_PX: Record<AvatarSize, { box: number; text: number }> = {
  // Inside an 18 px chip.
  '2xs': { box: 16, text: 11 },
  xs: { box: 20, text: 11 },
  sm: { box: 24, text: 11 },
  md: { box: 28, text: 12 },
  lg: { box: 36, text: 14 },
};

/** The status dot's colour, the shared status tokens. */
const statusColor = (status: ActiveAgent['status']) =>
  status === 'failed'
    ? 'var(--status-error)'
    : status === 'paused'
      ? 'var(--status-waiting)'
      : status === 'running'
        ? 'var(--status-active)'
        : 'var(--status-success)';

/**
 * The one avatar disc, for an agent (below) and for any other speaker (the
 * feed's sender, "You"): a flat disc in `color` with its letter(s) in
 * --text-inverse, AA on a palette 400 tone (light: its 700 tone) or the brand
 * colour in both themes.
 */
export const AVATAR_DISC_CLASS =
  'relative inline-flex flex-none items-center justify-center rounded-full font-sans font-semibold text-inverse';

/**
 * The sizes whose disc is a capsule: the role's glyph at 11 px semibold (the
 * type floor, WUI-HF-2) is about 15-16 px wide for `MG` and 18-20 px for
 * `</>`, more than a 16 or 20 px circle holds. Their disc is at least as wide
 * as it is tall, with 3 px of side padding, so a long glyph widens it into a
 * capsule (fully rounded ends) instead of clipping; the height is unchanged.
 */
const CAPSULE_SIZES: ReadonlySet<AvatarSize> = new Set<AvatarSize>(['2xs', 'xs']);

/** The horizontal padding of a capsule disc, each side. */
export const CAPSULE_PADDING_PX = 3;

/** The disc's size and colour, for {@link AVATAR_DISC_CLASS}. */
export function avatarDiscStyle(color: string, size: AvatarSize): JSX.CSSProperties {
  const metrics = SIZE_PX[size];
  const box = `${metrics.box}px`;
  return {
    ...(CAPSULE_SIZES.has(size)
      ? {
          'min-width': box,
          padding: `0 ${CAPSULE_PADDING_PX}px`,
          'box-sizing': 'border-box',
        }
      : { width: box }),
    height: box,
    'white-space': 'nowrap',
    'background-color': color,
    'font-size': `${metrics.text}px`,
    'line-height': '1',
  };
}

/**
 * The one avatar of an agent: a flat disc in the role's colour with its
 * letter(s) in --text-inverse (AA on the disc in both themes; see ROLE_COLOR),
 * a 2 px gap ring in the page colour so overlapping discs in a stack stay
 * apart, and the brand ring (in the gap's place) when it is the focused agent.
 */
export function AgentAvatar(props: AgentAvatarProps): JSX.Element {
  const size = () => props.size ?? 'md';
  const metrics = () => SIZE_PX[size()];
  const compact = () => size() === 'xs' || size() === '2xs';
  const color = () => ROLE_COLOR[props.agent.role as SessionRole] ?? 'var(--status-neutral)';
  const label = () => ROLE_LABEL[props.agent.role as SessionRole] ?? props.agent.role;
  // Every size shows the role's glyph (one definition, `ROLE_GLYPH`).
  const glyph = () => roleGlyph(props.agent.role);
  const isRunning = () => props.agent.status === 'running';
  // The compact avatar shows liveness only when it says something: running
  // (a slow pulse), failed or paused; a finished or queued one has no dot.
  const showStatus = () =>
    !props.hideStatus &&
    (!compact() || ['running', 'failed', 'paused'].includes(props.agent.status));
  const dotPx = () => Math.max(6, Math.round(metrics().box * 0.28));
  // The tooltip and accessible name, when the caller gives no `name`.
  const defaultTitle = () => {
    const role = label();
    const agentLabel = props.agent.label;
    return format(
      t({
        comment: 'role: the agent role (Manager, Reviewer, ...); agentLabel: the session label',
      })`${role} - ${agentLabel}`,
    );
  };
  const defaultName = () => {
    const role = label();
    const agentLabel = props.agent.label;
    return format(
      t({
        comment: 'role: the agent role (Manager, Reviewer, ...); agentLabel: the session label',
      })`Switch to ${role}: ${agentLabel}`,
    );
  };

  return (
    <button
      type="button"
      onClick={() => props.onClick?.()}
      class={`
        ${AVATAR_DISC_CLASS} cursor-pointer transition-shadow duration-fast
         focus-ring
        ${props.isSelected ? 'ring-2 ring-brand' : 'ring-2 ring-surface-page'}
      `}
      style={avatarDiscStyle(color(), size())}
      title={props.name ?? defaultTitle()}
      aria-label={props.name ?? defaultName()}
      aria-pressed={props.pressed}
      data-testid={props.testId ?? `agent-avatar-${props.agent.id}`}
      data-role={props.agent.role}
      data-selected={props.isSelected ? 'true' : 'false'}
      data-status={props.agent.status}
    >
      <span aria-hidden="true">{glyph()}</span>
      <Show when={showStatus()}>
        <span
          class={`
            absolute -end-0.5 -bottom-0.5 rounded-full ring-2 ring-surface-page
            ${isRunning() ? 'animate-pulse motion-running [animation-duration:calc(var(--motion-duration-cycle)*3)]' : ''}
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
