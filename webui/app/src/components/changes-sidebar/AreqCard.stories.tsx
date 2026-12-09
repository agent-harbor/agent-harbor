/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The AREQ card's states: a proposed AREQ (compact, expanded, its title or
 * text being edited in place), an approved one, an undelivered stuck one, and
 * a range comment for the Manager being written.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { JSX } from 'solid-js';

import { AreqCard, type AreqCardProps } from './AreqCard';
import type { Areq } from './changes-api';
import { createMockChangesApi, createMockFixture } from '../../stand-ins/changes';

const meta = {
  title: 'Changes/AREQ card',
  component: AreqCard,
  parameters: { layout: 'fullscreen' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof AreqCard>;

export default meta;
type Story = StoryObj<typeof meta>;

const fixture = createMockFixture();
const byKey = (key: string): Areq => {
  const found = fixture.areqs.find(a => a.key === key);
  if (!found) throw new Error(key);
  return found;
};

const PROPOSED = 'agent-harbor:FM-AREQ901@areq/add-fm-areq901';

function card(areq: Areq, extra: Partial<AreqCardProps> = {}): JSX.Element {
  const api = createMockChangesApi();
  return (
    <div class="min-h-screen bg-surface-card p-4">
      <div class="w-[340px]">
        <AreqCard
          areq={areq}
          api={api}
          onComment={async (a, selection, comment) =>
            console.log('comment', a.key, selection, comment)
          }
          onSendComment={async (a, text) => {
            await api.sendToManager?.({ conversationId: a.conversationId ?? null, text });
          }}
          {...extra}
        />
      </div>
    </div>
  );
}

/** Proposed: the title, a three-line excerpt, repo · spec file, origin, Approve and Reject. */
export const Proposed: Story = { render: () => card(byKey(PROPOSED)) };

/** Expanded on a click: the whole text, soft-wrapped; a click on it edits it. */
export const ProposedExpanded: Story = {
  render: () => card(byKey(PROPOSED), { initialExpanded: true }),
};

/** The title being edited in place: Enter or leaving saves (PATCH), Escape cancels. */
export const EditingTitle: Story = {
  render: () => card(byKey(PROPOSED), { initialEditing: 'title' }),
};

/** The text being edited in place. */
export const EditingText: Story = {
  render: () => card(byKey(PROPOSED), { initialEditing: 'text', initialExpanded: true }),
};

/** Approved, on its way: stage, age, initiative, milestone and session. */
export const Approved: Story = { render: () => card(byKey('agent-harbor:FM-AREQ41')) };

/** Undelivered and stuck. */
export const UndeliveredStuck: Story = { render: () => card(byKey('agent-harbor:FM-AREQ44')) };

/** A selected range with its comment for the Manager being written. */
export const RangeCommentOpen: Story = {
  render: () =>
    card(byKey(PROPOSED), {
      initialExpanded: true,
      initialComment: {
        quote: 'waits on an approval for more than three days',
        where: 'text',
        comment: 'Three days is too long: raise it after one working day.',
      },
    }),
};

/**
 * The Comment button's composer, on a quote selected before the click: sent
 * to the Manager as `Regarding "<quote>": <comment>`. With nothing selected
 * the comment is about the whole AREQ.
 */
export const CommentOnSelection: Story = {
  render: () =>
    card(byKey(PROPOSED), {
      initialExpanded: true,
      initialCommentDraft: {
        quote: 'more than three days',
        comment: 'One working day is enough.',
      },
    }),
};
