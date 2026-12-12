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

import { format, t } from '../../l10n';
import { AgentAvatar } from './AgentAvatar.js';
import type { ActiveAgent } from './agent-roles.js';

/** Which of the pair's transcripts the centre column shows. */
export type PairSide = 'manager' | 'asker';

export interface ManagerAskerPairProps {
  /** The Manager's event fork that asks (drawn as the Manager). */
  manager: ActiveAgent;
  /** The asking session. */
  asker: ActiveAgent;
  /** The asking session's name, as the tooltip and the button's name say it. */
  askerLabel: string;
  /** The transcript shown. */
  selected: PairSide;
  onSelect: (side: PairSide) => void;
}

/**
 * One glyph of the pair: the live-agents pill's own avatar as a toggle, the
 * selected one on a stronger fill of the Manager's tint (no border).
 */
function PairGlyph(props: {
  agent: ActiveAgent;
  pressed: boolean;
  name: string;
  testId: string;
  onClick: () => void;
}): JSX.Element {
  return (
    <span
      class="inline-flex h-6 w-6 flex-none items-center justify-center rounded-full transition-colors duration-fast"
      classList={{ 'bg-[var(--lane-7)]/35': props.pressed }}
      data-selected={props.pressed ? 'true' : 'false'}
    >
      <AgentAvatar
        agent={props.agent}
        size="xs"
        hideStatus
        pressed={props.pressed}
        name={props.name}
        testId={props.testId}
        onClick={props.onClick}
      />
    </span>
  );
}

export function ManagerAskerPair(props: ManagerAskerPairProps): JSX.Element {
  const groupLabel = () => {
    const asker = props.askerLabel;
    return format(
      t({
        comment: 'asker: the name of the session the Manager asks for',
      })`Manager, asking for ${asker}`,
    );
  };
  const askerName = () => {
    const session = props.askerLabel;
    return format(
      t({ comment: 'session: the name of the asking session' })`Show ${session}'s transcript`,
    );
  };
  return (
    <div
      class="inline-flex h-6 flex-none items-center rounded-full bg-[var(--lane-7)]/15"
      role="group"
      aria-label={groupLabel()}
      title={groupLabel()}
      data-testid="manager-asker-pair"
    >
      <PairGlyph
        agent={props.manager}
        pressed={props.selected === 'manager'}
        name={format(t`Show the Manager's transcript`)}
        testId="manager-asker-pair-manager"
        onClick={() => props.onSelect('manager')}
      />
      <PairGlyph
        agent={props.asker}
        pressed={props.selected === 'asker'}
        name={askerName()}
        testId="manager-asker-pair-asker"
        onClick={() => props.onSelect('asker')}
      />
    </div>
  );
}
