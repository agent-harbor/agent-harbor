/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for Footer.
 *
 * The Footer component is tightly coupled to three contexts:
 * - DraftContext (useDrafts) -- for the createDraft function
 * - FocusContext (useFocus) -- for focusState that determines which
 *   keyboard shortcuts to display
 * - TokenUsageContext (useTokenUsageContext) -- for token usage display (M5)
 *
 * Both contexts require LiveStore initialization, which makes them
 * non-trivial to mock. We provide lightweight mock context providers
 * that supply the minimal interface the Footer reads.
 *
 * Footer displays different keyboard shortcut hints depending on
 * focusState().focusedElement:
 * - 'none' (default): Shows Navigate (arrows) + Go (Enter)
 * - 'session-card' (task-feed): Shows Navigate + Review Session Details
 * - 'draft-textarea' (draft-task): Shows Launch Agent(s) + New Line + Next Field
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { createContext, createSignal, type Component, type JSX } from 'solid-js';

import { Footer } from './Footer';
import type { FocusState } from '../../state/types';

// =============================================================================
// Mock context providers
// =============================================================================

/**
 * Minimal mock for DraftContext.
 *
 * Footer only calls `createDraft` from DraftContext. We provide a no-op
 * implementation that logs the call without side effects.
 */
const MockDraftContext = createContext<any>();

const _MockDraftProvider: Component<{ children: JSX.Element }> = props => {
  const value = {
    createDraft: async () => {
      console.log('[Footer story] createDraft called (mock)');
      return null;
    },
    // Provide remaining fields as no-ops so the component doesn't throw
    // if it accesses them (defensive)
    error: () => null,
    drafts: () => [],
    setInitialDrafts: () => {},
    requestDraftsRefresh: () => {},
    handleDraftTaskCreated: async () => {},
    registerDraftCallbacks: () => {},
    createTaskFromDraft: async () => null,
    removeDraft: async () => false,
    updateDraft: async () => false,
  };

  return <MockDraftContext.Provider value={value}>{props.children}</MockDraftContext.Provider>;
};

/**
 * Minimal mock for FocusContext.
 *
 * Footer reads focusState() to determine which shortcuts to display.
 * The mock accepts a focusedElement to simulate different footer modes.
 */
const MockFocusContext = createContext<any>();

const _MockFocusProvider: Component<{
  children: JSX.Element;
  focusedElement?: FocusState['focusedElement'];
  focusedDraftAgentCount?: number;
}> = props => {
  const [focusState] = createSignal<FocusState>({
    focusedElement: props.focusedElement ?? 'none',
    ...(props.focusedDraftAgentCount !== undefined && {
      focusedDraftAgentCount: props.focusedDraftAgentCount,
    }),
  });

  const value = {
    focusState,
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
  };

  return <MockFocusContext.Provider value={value}>{props.children}</MockFocusContext.Provider>;
};

// =============================================================================
// Module-level mock injection
//
// Footer imports useDrafts and useFocus at module level. To avoid modifying
// the component source, we monkey-patch the context providers by wrapping
// Footer in providers whose context tags match the real ones.
//
// Because the real useDrafts/useFocus call useContext on the real context
// objects, our mock must use the same context references. We import the
// real provider components and use them with mock implementations.
//
// LIMITATION: The DraftProvider and FocusProvider internally call getLiveStore(),
// which creates an async resource. In Storybook, these resources will resolve
// to undefined (no real backend), which means:
// - DraftProvider returns a fallback draft
// - FocusProvider returns DEFAULT_FOCUS_STATE ({ focusedElement: 'none' })
//
// This is actually acceptable for Footer stories because:
// - The 'default' context (focusedElement: 'none') is a valid visual state
// - createDraft will silently fail (store is undefined), which is fine for visual testing
//
// For the task-feed and draft-task states, we'd need deeper mocking of
// LiveStore. Since we cannot modify source files, we document these as
// visual approximations.
// =============================================================================

// NOTE: We cannot easily mock the 'draft-textarea' or 'session-card' focus
// states without modifying the source or injecting a mock LiveStore. The
// FocusProvider always reads from LiveStore, which won't be available in
// Storybook. All stories below render the 'default' footer context (no
// specific element focused), which shows the Navigate + Go shortcuts.
//
// COVERAGE GAP: The following footer variants are not covered:
// - 'draft-textarea' focused: Shows "Launch Agent(s)" + "New Line" + "Next Field"
// - 'session-card' focused: Shows "Navigate" + "Review Session Details"
// These would require a Storybook-specific LiveStore mock to inject the
// appropriate FocusState, which is non-trivial because FocusProvider
// internally calls getLiveStore() to create an async resource.
//
// A future enhancement could add a Storybook-specific LiveStore mock to
// enable all three footer states.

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
 * Displays the "New Draft Task" button on the left and
 * Navigate (arrows) + Go (Enter) keyboard shortcuts on the right.
 *
 * NOTE: This story renders Footer within its real context providers.
 * Since no LiveStore backend is available in Storybook, FocusProvider
 * defaults to focusedElement: 'none', which is the default footer context.
 * DraftProvider's createDraft will be a no-op (store is undefined).
 */
export const DefaultFooter: Story = {
  decorators: [
    (Story: () => any) => {
      // Dynamically import and wrap with real providers at render time.
      // We lazy-import to avoid circular dependency issues.
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const { FocusProvider } = require('../../contexts/FocusContext');
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const { DraftProvider } = require('../../contexts/DraftContext');
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const { TokenUsageProvider } = require('../../contexts/TokenUsageContext');
      return (
        <TokenUsageProvider>
          <FocusProvider>
            <DraftProvider>
              <div class="fixed bottom-0 left-0 right-0">
                <Story />
              </div>
            </DraftProvider>
          </FocusProvider>
        </TokenUsageProvider>
      );
    },
  ],
};
