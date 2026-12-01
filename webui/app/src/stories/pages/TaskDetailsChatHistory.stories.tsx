/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page opened on a provider chat from the history (WebUI-PRD.md →
 * Conversation History Viewer): the chat's header and its turns drawn by
 * the agent activity feed (activity-feed.md FEED-41). The route names no
 * task or session; the stand-in history service answers the chat.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, within } from 'storybook/test';

import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
import type { ChatHistorySessionDetailDto } from '../../pages/task-details/history-types';
import { defaultTaskDetailsFixture } from '../../stand-ins/task-details';
import { page } from './task-details-page';

const meta = {
  title: 'Pages/TaskDetails/Chat history',
  component: TaskDetailsPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof TaskDetailsPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

const CHAT_ID = 'chatgpt:sam@example.test:68f2a1c4';

/** A ChatGPT chat with an answer that cites its sources. */
export const CHAT: ChatHistorySessionDetailDto = {
  id: CHAT_ID,
  sessionKind: 'chat',
  provider: 'chatgpt',
  accountEmail: 'sam@example.test',
  externalId: '68f2a1c4',
  title: 'Level- vs edge-triggered reconciliation',
  model: 'gpt-5',
  createdAt: '2026-11-18T08:19:00Z',
  updatedAt: '2026-11-18T08:24:00Z',
  turnCount: 4,
  sourceUrl: 'https://chatgpt.com/c/68f2a1c4',
  encryptedAtRest: true,
  turns: [
    {
      turnIndex: 0,
      role: 'user',
      content: 'What does "level-triggered" mean for a requirements ledger?',
      timestamp: '2026-11-18T08:19:00Z',
    },
    {
      turnIndex: 1,
      role: 'assistant',
      model: 'gpt-5',
      content:
        'A **level-triggered** ledger is recomputed from the records each time it is read [1], so a missed event cannot leave it wrong; an edge-triggered one applies each change once [2].\n\n- Level: state = f(records)\n- Edge: state += event',
      timestamp: '2026-11-18T08:20:00Z',
      citations: [
        {
          url: 'https://example.test/level-triggered',
          title: 'Level- vs edge-triggered',
          marker: 1,
        },
        { url: 'https://example.test/reconcile', title: 'Reconciliation loops', marker: 2 },
      ],
    },
    {
      turnIndex: 2,
      role: 'user',
      content: 'And which one survives a restart?',
      timestamp: '2026-11-18T08:23:00Z',
    },
    {
      turnIndex: 3,
      role: 'assistant',
      model: 'gpt-5',
      content: 'The level-triggered one: after a restart it reads the records again.',
      timestamp: '2026-11-18T08:24:00Z',
    },
  ],
};

/** The chat, its header and its four turns. */
export const Default: Story = {
  render: () =>
    page(
      { ...defaultTaskDetailsFixture(), taskId: CHAT_ID },
      {},
      {
        services: services => ({
          ...services,
          // The route names a chat, not a session (the stand-in API is a proxy: keep it).
          api: new Proxy(services.api, {
            get: (target, key, receiver) =>
              key === 'getSession'
                ? async () => {
                    throw new Error('not a session');
                  }
                : key === 'getTaskSessions'
                  ? async () => ({ items: [], total: 0 })
                  : Reflect.get(target, key, receiver),
          }),
          history: { detail: async () => ({ detail: CHAT, stepUp: null }) },
        }),
      },
    ),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const view = await canvas.findByTestId('chat-conversation-history-view', {}, { timeout: 5000 });
    await expect(within(view).getByTestId('chat-session-title').textContent).toContain(
      'Level- vs edge-triggered',
    );
    await expect(view.querySelectorAll('[data-feed-row]').length).toBe(4);
    await expect(view.querySelectorAll('[data-testid="citation-chip"]').length).toBe(2);
  },
};
