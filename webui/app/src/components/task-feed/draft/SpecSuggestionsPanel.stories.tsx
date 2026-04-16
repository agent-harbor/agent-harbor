/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SpecSuggestionsPanel.
 *
 * Covers all visual states: idle, searching, results above/below threshold,
 * manual overrides, collapsed view, error state, and edge cases.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { SpecSuggestionsPanel, type SpecSuggestionsPanelProps } from './SpecSuggestionsPanel';
import type { SpecSuggestionItem } from '../../../viewmodel/spec-suggestions-vm';

// =============================================================================
// Helpers
// =============================================================================

const createItem = (
  overrides: Partial<{
    path: string;
    title: string;
    score: number;
    selectionState: SpecSuggestionItem['selectionState'];
    isSelected: boolean;
    isAboveThreshold: boolean;
    isManualOverride: boolean;
  }> = {},
): SpecSuggestionItem => ({
  spec: {
    path: overrides.path ?? 'specs/Public/example.md',
    title: overrides.title ?? 'Example Spec',
    score: overrides.score ?? 0.5,
    snippet: 'This is a snippet from the spec...',
    matchType: 'hybrid',
    docType: 'spec',
  },
  selectionState: overrides.selectionState ?? 'auto',
  isSelected: overrides.isSelected ?? true,
  isAboveThreshold: overrides.isAboveThreshold ?? true,
  isManualOverride: overrides.isManualOverride ?? false,
});

const createProps = (
  overrides?: Partial<SpecSuggestionsPanelProps>,
): SpecSuggestionsPanelProps => ({
  items: overrides?.items ?? [],
  status: overrides?.status ?? 'results',
  error: overrides?.error ?? '',
  hasManualOverrides: overrides?.hasManualOverrides ?? false,
  isPanelVisible: overrides?.isPanelVisible ?? true,
  isCollapsed: overrides?.isCollapsed ?? false,
  selectedCount: overrides?.selectedCount ?? 0,
  totalCount: overrides?.totalCount ?? 0,
  onToggleCollapse: overrides?.onToggleCollapse ?? (() => {}),
  onCycleFileState: overrides?.onCycleFileState ?? (() => {}),
  onClearOverrides: overrides?.onClearOverrides ?? (() => {}),
});

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/SpecSuggestionsPanel',
  component: SpecSuggestionsPanel,

  decorators: [
    (Story: () => any) => (
      <div class="w-[560px] p-4 bg-[#0d1117] font-mono">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#0d1117' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof SpecSuggestionsPanel>;

type Story = StoryObj<typeof SpecSuggestionsPanel>;

// =============================================================================
// Stories
// =============================================================================

/** Panel hidden — nothing is rendered. */
export const Idle: Story = {
  args: createProps({
    isPanelVisible: false,
    status: 'idle',
  }),
};

/** Searching state with no items yet. Shows pulsing header. */
export const Searching: Story = {
  args: createProps({
    status: 'searching',
    isCollapsed: false,
    totalCount: 0,
    selectedCount: 0,
  }),
};

/** Three results all above the 0.3 threshold, all auto-selected. */
export const AllAboveThreshold: Story = {
  args: createProps({
    items: [
      createItem({ path: 'specs/Public/Auth-Flow.md', title: 'Auth Flow', score: 0.85 }),
      createItem({ path: 'specs/Public/User-Model.md', title: 'User Model', score: 0.62 }),
      createItem({
        path: 'specs/Public/Session-Management.md',
        title: 'Session Management',
        score: 0.45,
      }),
    ],
    selectedCount: 3,
    totalCount: 3,
  }),
};

/** Five results: 2 above threshold, 3 below. Below-threshold items are dimmed. */
export const MixedResults: Story = {
  args: createProps({
    items: [
      createItem({ path: 'specs/Public/Auth-Flow.md', title: 'Auth Flow', score: 0.85 }),
      createItem({ path: 'specs/Public/User-Model.md', title: 'User Model', score: 0.52 }),
      createItem({
        path: 'specs/Public/Database-Schema.md',
        title: 'Database Schema',
        score: 0.28,
        isAboveThreshold: false,
        isSelected: false,
      }),
      createItem({
        path: 'specs/Public/Logging.md',
        title: 'Logging Standards',
        score: 0.18,
        isAboveThreshold: false,
        isSelected: false,
      }),
      createItem({
        path: 'specs/Public/Error-Handling.md',
        title: 'Error Handling',
        score: 0.12,
        isAboveThreshold: false,
        isSelected: false,
      }),
    ],
    selectedCount: 2,
    totalCount: 5,
  }),
};

/** Four results all below threshold — all dimmed with gray dots. */
export const AllBelowThreshold: Story = {
  args: createProps({
    items: [
      createItem({
        path: 'specs/Public/Config.md',
        title: 'Configuration Guide',
        score: 0.25,
        isAboveThreshold: false,
        isSelected: false,
      }),
      createItem({
        path: 'specs/Public/Deploy.md',
        title: 'Deployment Guide',
        score: 0.2,
        isAboveThreshold: false,
        isSelected: false,
      }),
      createItem({
        path: 'specs/Public/Monitoring.md',
        title: 'Monitoring Setup',
        score: 0.15,
        isAboveThreshold: false,
        isSelected: false,
      }),
      createItem({
        path: 'specs/Public/Backup.md',
        title: 'Backup Strategy',
        score: 0.08,
        isAboveThreshold: false,
        isSelected: false,
      }),
    ],
    selectedCount: 0,
    totalCount: 4,
  }),
};

/** Manual overrides: one force-selected below threshold, one force-excluded above. */
export const WithManualOverrides: Story = {
  args: createProps({
    items: [
      createItem({ path: 'specs/Public/Auth-Flow.md', title: 'Auth Flow', score: 0.85 }),
      createItem({
        path: 'specs/Public/User-Model.md',
        title: 'User Model',
        score: 0.62,
        selectionState: 'force-excluded',
        isSelected: false,
        isManualOverride: true,
      }),
      createItem({
        path: 'specs/Public/Database-Schema.md',
        title: 'Database Schema',
        score: 0.28,
        selectionState: 'force-selected',
        isSelected: true,
        isAboveThreshold: false,
        isManualOverride: true,
      }),
      createItem({
        path: 'specs/Public/Logging.md',
        title: 'Logging Standards',
        score: 0.18,
        isAboveThreshold: false,
        isSelected: false,
      }),
    ],
    hasManualOverrides: true,
    selectedCount: 2,
    totalCount: 4,
  }),
};

/** Collapsed view showing summary count. */
export const Collapsed: Story = {
  args: createProps({
    items: [
      createItem({ path: 'specs/Public/Auth-Flow.md', title: 'Auth Flow', score: 0.85 }),
      createItem({ path: 'specs/Public/User-Model.md', title: 'User Model', score: 0.62 }),
      createItem({
        path: 'specs/Public/Logging.md',
        title: 'Logging Standards',
        score: 0.18,
        isAboveThreshold: false,
        isSelected: false,
      }),
    ],
    isCollapsed: true,
    selectedCount: 2,
    totalCount: 3,
  }),
};

/** Error state with message displayed. */
export const ErrorState: Story = {
  args: createProps({
    status: 'error',
    error: 'Semantic search index not available for this workspace',
    isCollapsed: false,
  }),
};

/** No repository selected — panel not visible (same as Idle). */
export const NoRepository: Story = {
  args: createProps({
    isPanelVisible: false,
    status: 'idle',
  }),
};

/** Single high-score result. */
export const SingleResult: Story = {
  args: createProps({
    items: [
      createItem({
        path: 'specs/Public/WebUI-PRD.md',
        title: 'WebUI Product Requirements',
        score: 0.92,
      }),
    ],
    selectedCount: 1,
    totalCount: 1,
  }),
};
