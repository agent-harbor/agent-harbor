/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page (specs/WebUI-PRD.md § Home: the Conversation Page) over the
 * home fixture: the very View and ViewModel the `/home` and `/c/:id` routes
 * render (WTA-AREQ3/4), with navigation kept inside the story.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { AppFrame } from '../../components/layout/AppFrame';
import { createFixtureHomeApi } from '../../pages/home/fixture-api';
import { createHomePageVM } from '../../pages/home/home-page-vm';
import { HomePageView } from '../../pages/home/HomePageView';
import { StorybookProviders } from '../MockProviders';

const meta = {
  title: 'Pages/Home',
  component: HomePageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof HomePageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The page over the fixture; following a conversation link stays in the story. */
function page(initialConversation?: string) {
  const [conversationId, setConversationId] = createSignal(initialConversation);
  const navigate = (path: string) => {
    const match = /^\/c\/(.+)$/.exec(path);
    if (match) setConversationId(decodeURIComponent(match[1]!));
    else if (path === '/home' || path === '/') setConversationId(undefined);
  };
  const vm = createHomePageVM(
    {
      api: createFixtureHomeApi(),
      mocked: () => [],
      navigate,
      pollMs: 2_000,
      models: () => ['claude-opus', 'gpt-5'],
    },
    { conversationId },
  );
  return (
    <StorybookProviders>
      <AppFrame>
        <HomePageView vm={vm} />
      </AppFrame>
    </StorybookProviders>
  );
}

/** The app's start page: a new conversation (WHOME-AREQ1). */
export const NewConversation: Story = { render: () => page() };

/** A Manager conversation with turns from two forks (TDP-AREQ17). */
export const Conversation: Story = { render: () => page('conv-areq-ledger') };
