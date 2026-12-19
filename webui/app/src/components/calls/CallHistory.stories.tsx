/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call history (WCALL-AREQ7), Storybook first, over the stand-in's
 * records with no network: urgent calls apart from call requests, one asking
 * "Was this urgent?", one marked; and the history before any call.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import type { VoiceCallRecord } from '@agent-harbor/rest-client';

import { callHistory } from '~/lib/voice/calls/history';
import { STORY_CALL_RECORDS } from '~/stand-ins/calls';
import { CallHistory } from './CallHistory';

const meta: Meta<typeof CallHistory> = {
  title: 'Calls/History',
  component: CallHistory,
  parameters: { layout: 'padded' },
};
export default meta;
type Story = StoryObj<typeof CallHistory>;

/** The records, marked as the user answers "Was this urgent?". */
function History(props: { records: VoiceCallRecord[] }) {
  const [records, setRecords] = createSignal(props.records);
  return (
    <CallHistory
      history={callHistory(records())}
      onMark={(id, mark) =>
        setRecords(all => all.map(r => (r.recordId === id ? { ...r, urgentMark: mark } : r)))
      }
    />
  );
}

/** Urgent calls apart from call requests; the newest urgent call asks "Was this urgent?". */
export const Calls: Story = { render: () => <History records={STORY_CALL_RECORDS} /> };

/** Answering "Was this urgent?" replaces the question with the mark. */
export const MarkedNotUrgent: Story = {
  render: () => <History records={STORY_CALL_RECORDS} />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(
      within(canvas.getByTestId('call-history-ask-mark')).getByRole('button', { name: 'No' }),
    );
    await expect(canvas.queryByTestId('call-history-ask-mark')).toBeNull();
    await expect(canvas.getAllByTestId('call-history-mark')).toHaveLength(2);
  },
};

/** Before any call. */
export const Empty: Story = { render: () => <History records={[]} /> };
