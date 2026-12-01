/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Manager beside the agent it asks for (specs/WebUI-Task-Details-Page.md
 * TDP-AREQ26; specs/WebUI-PRD.md, Session Breadcrumbs, "The Manager paired
 * with an asker"): while the shown item is a Manager's reframed question, the
 * live-agents pill draws the Manager's event fork as a purple `MG` glyph
 * directly before the asking session's glyph, the two on one shared tinted
 * fill (the Manager group's tint) with no border of their own.
 *
 * Both glyphs are toggle buttons (`aria-pressed`), reachable by Tab, named
 * "Show the Manager's transcript" and "Show <session>'s transcript"; the one
 * whose transcript the centre column shows has the selected fill.
 */

import type { JSX } from 'solid-js';

import type { SessionRole } from '../../viewmodel/session-breadcrumbs-vm.js';
import { AVATAR_DISC_CLASS, avatarDiscStyle } from './AgentAvatar.js';
import { ROLE_COLOR, ROLE_GLYPH, ROLE_LABEL } from './agent-roles.js';

/** Which of the pair's transcripts the centre column shows. */
export type PairSide = 'manager' | 'asker';

export interface ManagerAskerPairProps {
  /** The asking session's name, as the tooltip and the button's name say it. */
  askerLabel: string;
  /** The asking session's role, for its glyph's hue and letter. */
  askerRole: SessionRole;
  /** The transcript shown. */
  selected: PairSide;
  onSelect: (side: PairSide) => void;
}

/**
 * One glyph of the pair: a toggle button around the avatar disc, the
 * selected one on a stronger fill of the Manager's tint.
 */
function PairGlyph(props: {
  role: SessionRole;
  letter: string;
  pressed: boolean;
  name: string;
  testId: string;
  onClick: () => void;
}): JSX.Element {
  return (
    <button
      type="button"
      class="inline-flex h-6 w-6 flex-none items-center justify-center rounded-full transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand"
      classList={{
        'bg-[var(--lane-7)]/35': props.pressed,
        'hover:bg-[var(--lane-7)]/20': !props.pressed,
      }}
      aria-pressed={props.pressed}
      aria-label={props.name}
      title={props.name}
      data-testid={props.testId}
      data-selected={props.pressed ? 'true' : 'false'}
      onClick={() => props.onClick()}
    >
      <span
        class={AVATAR_DISC_CLASS}
        style={avatarDiscStyle(ROLE_COLOR[props.role] ?? 'var(--status-neutral)', 'xs')}
        aria-hidden="true"
      >
        {props.letter}
      </span>
    </button>
  );
}

export function ManagerAskerPair(props: ManagerAskerPairProps): JSX.Element {
  return (
    <div
      class="inline-flex h-6 flex-none items-center rounded-full bg-[var(--lane-7)]/15"
      role="group"
      aria-label={`Manager, asking for ${props.askerLabel}`}
      title={`Manager, asking for ${props.askerLabel}`}
      data-testid="manager-asker-pair"
    >
      <PairGlyph
        role="manager"
        letter={ROLE_GLYPH.manager}
        pressed={props.selected === 'manager'}
        name="Show the Manager's transcript"
        testId="manager-asker-pair-manager"
        onClick={() => props.onSelect('manager')}
      />
      <PairGlyph
        role={props.askerRole}
        letter={(ROLE_LABEL[props.askerRole] ?? '?').charAt(0).toUpperCase()}
        pressed={props.selected === 'asker'}
        name={`Show ${props.askerLabel}'s transcript`}
        testId="manager-asker-pair-asker"
        onClick={() => props.onSelect('asker')}
      />
    </div>
  );
}
