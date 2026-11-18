/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's left tree (specs/WebUI-PRD.md, WHOME-AREQ2) on its own,
 * over the home fixture built into a tree, in the width the page gives it.
 */

import { createSignal, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { createFixtureHomeApi } from '../../pages/home/fixture-api';
import { buildHomeTree, type HomeTree as HomeTreeData } from '../../pages/home/home-tree';
import { HomeTree } from './HomeTree';

const meta = {
  title: 'Home/Tree',
  component: HomeTree,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof HomeTree>;

export default meta;
type Story = StoryObj<typeof meta>;

const fixture = createFixtureHomeApi();
const [fixtureTree, setFixtureTree] = createSignal<HomeTreeData>(
  buildHomeTree({ conversations: [], initiatives: [], sessions: [] }),
);
void Promise.all([
  fixture.listConversations(),
  fixture.listInitiatives(),
  fixture.listSessions(),
]).then(([conversations, initiatives, sessions]) =>
  setFixtureTree(buildHomeTree({ conversations, initiatives, sessions })),
);

/** The tree in a 288px column, with its expand state and callbacks live inside the story. */
function TreeFrame(props: {
  tree: () => HomeTreeData;
  expandAll?: boolean;
  selected?: string;
}): JSX.Element {
  const [expanded, setExpanded] = createSignal<ReadonlySet<string>>(new Set());
  const [history, setHistory] = createSignal(false);
  const [all, setAll] = createSignal(false);
  const isExpanded = (id: string) => props.expandAll === true || expanded().has(id);
  return (
    <div class="h-screen w-72 border-r border-bdr bg-surface-overlay">
      <HomeTree
        tree={props.tree()}
        selectedConversationId={props.selected}
        isExpanded={isExpanded}
        onToggle={id =>
          setExpanded(prev => {
            const next = new Set(prev);
            if (next.has(id)) next.delete(id);
            else next.add(id);
            return next;
          })
        }
        historyOpen={props.expandAll === true || history()}
        onToggleHistory={() => setHistory(v => !v)}
        initiativesShown={12}
        allInitiatives={all()}
        onToggleAllInitiatives={() => setAll(v => !v)}
        onNewConversation={() => {}}
        onOpenConversation={() => {}}
        onOpenSession={() => {}}
        onFullScreen={() => {}}
      />
    </div>
  );
}

/** Conversations (one selected), initiatives with their campaigns' progress, other sessions. */
export const Default: Story = {
  render: () => <TreeFrame tree={fixtureTree} selected="conv-areq-ledger" />,
};

/** Every initiative, campaign and session expanded, History open. */
export const Expanded: Story = {
  render: () => <TreeFrame tree={fixtureTree} expandAll />,
};

/** A new workspace: nothing yet. */
export const Empty: Story = {
  render: () => (
    <TreeFrame tree={() => buildHomeTree({ conversations: [], initiatives: [], sessions: [] })} />
  ),
};
