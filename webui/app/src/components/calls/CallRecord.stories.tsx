/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A call after it ended (WCALL-AREQ7), Storybook first, from the stand-in's
 * records with no network: an answered urgent call with its verdict,
 * brief and transcript; an answered call request whose verdict waits, with
 * Confirm, Edit and Discard, and the same where the hub refused an answer;
 * and an unanswered one.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { STORY_CALL_RECORDS } from '~/stand-ins/calls';
import { CallRecord } from './CallRecord';

const meta: Meta<typeof CallRecord> = {
  title: 'Calls/Record',
  component: CallRecord,
  parameters: { layout: 'padded' },
};
export default meta;
type Story = StoryObj<typeof CallRecord>;

const byId = (id: string) => STORY_CALL_RECORDS.find(r => r.recordId === id)!;

/** An answered urgent call: its confirmed verdict, the transcript and the brief. */
export const AnsweredUrgentCall: Story = {
  render: () => <CallRecord record={byId('urgent-answered')} />,
};

/** An answered call request whose verdict waits: Confirm, Edit and Discard. */
export const VerdictToConfirm: Story = {
  render: () => (
    <CallRecord record={byId('request-answered')} onAnswerVerdict={() => Promise.resolve()} />
  ),
};

/** The same, after the hub refused an answer (it no longer holds the call). */
export const VerdictAnswerRefused: Story = {
  render: () => (
    <CallRecord
      record={byId('request-answered')}
      onAnswerVerdict={() => Promise.resolve()}
      verdictError="no such call"
    />
  ),
};

/** A call request nobody answered. */
export const Unanswered: Story = {
  render: () => <CallRecord record={byId('request-unanswered')} />,
};
