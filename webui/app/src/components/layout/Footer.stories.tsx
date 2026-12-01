/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for Footer.
 *
 * The Footer component reads from three contexts:
 * - DraftContext (useDrafts) -- for the createDraft function
 * - FocusContext (useFocus) -- for focusState that determines which
 *   keyboard shortcuts to display
 * - TokenUsageContext (useTokenUsageContext) -- for token usage display (M5)
 *
 * We bypass LiveStore entirely by providing static values directly to the
 * real context objects (FocusContext, DraftContext) via .Provider. This is
 * the same approach used by StorybookProviders in MockProviders.tsx.
 *
 * Footer shows the global shortcuts at the left (New conversation, All
 * shortcuts) and, right-aligned, the hints of the focused element, which
 * depend on focusState().focusedElement (every one a button):
 * - 'none' (default): Navigate (arrows) + Go (Enter)
 * - 'session-card' (task-feed): Navigate + View details
 * - 'draft-textarea' (draft-task): Launch Agent(s) + Insert newline + Next field
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { JSX } from 'solid-js';

import { Footer } from './Footer';
import { FocusContext } from '../../contexts/FocusContext';
import { DraftContext } from '../../contexts/DraftContext';
import { TokenUsageProvider } from '../../contexts/TokenUsageContext';
import type { FocusState } from '@agent-harbor/webui-shared/state/types/index';

// =============================================================================
// Mock context values
// =============================================================================

const mockDraftValue = {
  error: () => null,
  drafts: () => [] as never[],
  availableExtensions: () => [],
  fleetServers: () => [],
  fleetServersError: () => undefined,
  fleetLaunches: () => [],
  recordFleetLaunches: () => {},
  setInitialDrafts: () => {},
  requestDraftsRefresh: () => {},
  handleDraftTaskCreated: async () => {},
  registerDraftCallbacks: () => {},
  createDraft: async () => {
    console.log('[Footer story] createDraft called (mock)');
    return null;
  },
  createTaskFromDraft: async () => null,
  removeDraft: async () => false,
  updateDraft: async () => false,
};

const createMockFocusValue = (
  focusedElement: FocusState['focusedElement'],
  extra?: Partial<FocusState>,
) => ({
  focusState: () => ({ focusedElement, ...extra }) as FocusState,
  setDraftFocus: () => {},
  setSessionFocus: () => {},
  updateDraftAgentCount: () => {},
  clearFocus: () => {},
  isDraftFocused: () => false,
  isSessionFocused: () => false,
  keyboardSelectedIndex: () => -1,
  setKeyboardSelectedIndex: () => {},
  handleKeyboardNavigation: () => {},
  getActiveDescendantId: () => undefined,
  registerCollections: () => {},
});

// =============================================================================
// Decorator factory
// =============================================================================

const withFocusState =
  (focusedElement: FocusState['focusedElement'], extra?: Partial<FocusState>) =>
  (Story: () => JSX.Element) => (
    <TokenUsageProvider>
      <DraftContext.Provider value={mockDraftValue}>
        <FocusContext.Provider value={createMockFocusValue(focusedElement, extra)}>
          <div class="fixed bottom-0 left-0 right-0">
            <Story />
          </div>
        </FocusContext.Provider>
      </DraftContext.Provider>
    </TokenUsageProvider>
  );

// =============================================================================
// Stories
// =============================================================================

export default {
  title: 'Components/Layout/Footer',
  component: Footer,
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof Footer>;

type Story = StoryObj<typeof Footer>;

/**
 * Default footer with no specific element focused.
 *
 * New conversation and All shortcuts at the left, and the
 * Navigate (arrows) + Go (Enter) hints at the right.
 */
export const DefaultFooter: Story = {
  decorators: [withFocusState('none')],
};

/**
 * Footer when a draft textarea is focused.
 *
 * Shows context-sensitive shortcuts for drafting:
 * - Enter: Launch draft (or "Launch agents" when multiple agents)
 * - Shift+Enter: Insert newline
 * - Tab: Next field
 */
export const DraftTextareaFocused: Story = {
  decorators: [withFocusState('draft-textarea', { focusedDraftId: 'mock-draft-1' })],
};

/**
 * Footer when a session card is focused.
 *
 * Shows context-sensitive shortcuts for the task feed:
 * - Arrow keys: Navigate between tasks
 * - Enter: View details
 */
export const SessionCardFocused: Story = {
  decorators: [withFocusState('session-card', { focusedSessionId: 'mock-session-1' })],
};
