/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for TimelineSearchOverlay.
 *
 * These stories render TimelineSearchOverlay directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the search overlay.
 *
 * States covered:
 * - Active with matches
 * - Active with no matches
 * - Searching (in progress)
 * - Navigation state (showing current match)
 * - With search options enabled
 * - With error
 * - Initial query
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { TimelineSearchOverlay } from './TimelineSearchOverlay';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/TimelineSearchOverlay',
  component: TimelineSearchOverlay,

  decorators: [
    (Story: () => any) => (
      <div class="w-[800px] bg-surface-page relative">
        <div class="h-[100px]" /> {/* Spacer to show overlay at bottom */}
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof TimelineSearchOverlay>;

type Story = StoryObj<typeof TimelineSearchOverlay>;

// =============================================================================
// Reusable callback functions
// =============================================================================

const noopCallbacks = {
  onClose: () => console.log('Close clicked'),
  onSearch: (query: string, options: any) => console.log('Search:', query, options),
  onNext: () => console.log('Next clicked'),
  onPrevious: () => console.log('Previous clicked'),
};

// =============================================================================
// Stories
// =============================================================================

/**
 * Active with matches.
 * Shows match count and enabled navigation.
 */
export const ActiveWithMatches: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 12,
    currentMatch: 3,
    initialQuery: 'authentication',
  },
};

/**
 * Active with no matches.
 * Shows "No matches" indicator with disabled navigation.
 */
export const NoMatches: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 0,
    currentMatch: 0,
    initialQuery: 'nonexistent query',
  },
};

/**
 * Single match.
 * Shows "1 match" without navigation count.
 */
export const SingleMatch: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 1,
    currentMatch: 1,
    initialQuery: 'unique term',
  },
};

/**
 * Empty query.
 * Shows "Type to search" prompt.
 */
export const EmptyQuery: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 0,
    currentMatch: 0,
    initialQuery: '',
  },
};

/**
 * Searching in progress.
 * Shows "Searching..." indicator.
 */
export const Searching: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 0,
    currentMatch: 0,
    initialQuery: 'complex regex pattern',
    isSearching: true,
  },
};

/**
 * With case sensitive option enabled.
 * Shows highlighted Aa button.
 */
export const CaseSensitive: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 5,
    currentMatch: 2,
    initialQuery: 'Error',
    initialOptions: { caseSensitive: true },
  },
};

/**
 * With whole word option enabled.
 * Shows highlighted word match button.
 */
export const WholeWord: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 8,
    currentMatch: 1,
    initialQuery: 'test',
    initialOptions: { wholeWord: true },
  },
};

/**
 * With regex option enabled.
 * Shows highlighted regex button.
 */
export const RegexEnabled: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 23,
    currentMatch: 7,
    initialQuery: 'error.*handler',
    initialOptions: { regex: true },
  },
};

/**
 * All options enabled.
 * Shows all three option buttons highlighted.
 */
export const AllOptionsEnabled: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 3,
    currentMatch: 1,
    initialQuery: 'TODO',
    initialOptions: {
      caseSensitive: true,
      wholeWord: true,
      regex: false,
    },
  },
};

/**
 * With error message.
 * Shows red error text (e.g., invalid regex).
 */
export const WithError: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 0,
    currentMatch: 0,
    initialQuery: '[invalid(regex',
    initialOptions: { regex: true },
    error: 'Invalid regular expression',
  },
};

/**
 * Navigation at start.
 * First match selected (1 of N).
 */
export const NavigationAtStart: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 25,
    currentMatch: 1,
    initialQuery: 'import',
  },
};

/**
 * Navigation at end.
 * Last match selected (N of N).
 */
export const NavigationAtEnd: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 25,
    currentMatch: 25,
    initialQuery: 'import',
  },
};

/**
 * Navigation in middle.
 * Middle match selected.
 */
export const NavigationMiddle: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 50,
    currentMatch: 27,
    initialQuery: 'function',
  },
};

/**
 * Many matches.
 * Large number of matches testing display.
 */
export const ManyMatches: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 1234,
    currentMatch: 567,
    initialQuery: 'const',
  },
};

/**
 * Long search query.
 * Tests input overflow with lengthy query.
 */
export const LongQuery: Story = {
  args: {
    isOpen: true,
    ...noopCallbacks,
    matchCount: 2,
    currentMatch: 1,
    initialQuery: 'this is a very long search query that might overflow the input field',
  },
};

/**
 * Closed state.
 * Renders nothing when not open.
 */
export const Closed: Story = {
  args: {
    isOpen: false,
    ...noopCallbacks,
    matchCount: 0,
    currentMatch: 0,
  },
};
