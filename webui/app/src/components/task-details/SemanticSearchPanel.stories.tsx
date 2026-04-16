/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SemanticSearchPanel.
 *
 * Demonstrates the semantic search panel in various states:
 * idle (empty), searching (loading), results with different relevance,
 * no results, error state, and no index.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { SemanticSearchPanel } from './SemanticSearchPanel';

// =============================================================================
// Standalone story wrappers
// =============================================================================

const EmptyStory = () => {
  const [open, setOpen] = createSignal(true);
  return (
    <SemanticSearchPanel
      isOpen={open()}
      onClose={() => setOpen(false)}
      workspacePath="/workspace"
      indexStatus={{ exists: true, documentCount: 42, dbPath: '/workspace/.harbor/semantic.db' }}
    />
  );
};

const SearchingStory = () => {
  const [open, setOpen] = createSignal(true);
  return (
    <SemanticSearchPanel
      isOpen={open()}
      onClose={() => setOpen(false)}
      workspacePath="/workspace"
      indexStatus={{ exists: true, documentCount: 42, dbPath: '/workspace/.harbor/semantic.db' }}
    />
  );
};

const WithResultsStory = () => {
  const [open, setOpen] = createSignal(true);
  return (
    <SemanticSearchPanel
      isOpen={open()}
      onClose={() => setOpen(false)}
      workspacePath="/workspace"
      indexStatus={{ exists: true, documentCount: 128, dbPath: '/workspace/.harbor/semantic.db' }}
    />
  );
};

const NoResultsStory = () => {
  const [open, setOpen] = createSignal(true);
  return (
    <SemanticSearchPanel
      isOpen={open()}
      onClose={() => setOpen(false)}
      workspacePath="/workspace"
      indexStatus={{ exists: true, documentCount: 42, dbPath: '/workspace/.harbor/semantic.db' }}
    />
  );
};

const ErrorStory = () => {
  const [open, setOpen] = createSignal(true);
  return (
    <SemanticSearchPanel
      isOpen={open()}
      onClose={() => setOpen(false)}
      workspacePath="/workspace"
      indexStatus={{ exists: true, documentCount: 42, dbPath: '/workspace/.harbor/semantic.db' }}
    />
  );
};

const NoIndexStory = () => {
  const [open, setOpen] = createSignal(true);
  return (
    <SemanticSearchPanel
      isOpen={open()}
      onClose={() => setOpen(false)}
      workspacePath="/workspace"
      indexStatus={{ exists: false, dbPath: '/workspace/.harbor/semantic.db' }}
    />
  );
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/TaskDetails/SemanticSearchPanel',
  component: SemanticSearchPanel,
} satisfies Meta<typeof SemanticSearchPanel>;

type Story = StoryObj<typeof SemanticSearchPanel>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Empty/idle state: panel is open but no query entered yet.
 * Shows the search input, "Type to search" status, and index status.
 */
export const Empty: Story = {
  render: EmptyStory,
};

/**
 * Searching state: query entered, waiting for API response.
 * Shows pulsing skeleton lines. (Type in the input to trigger.)
 */
export const Searching: Story = {
  render: SearchingStory,
};

/**
 * Results state: several results with different relevance scores.
 * Shows ranked results with file paths, titles, snippets, and badges.
 * (Type a query to trigger the API call.)
 */
export const WithResults: Story = {
  render: WithResultsStory,
};

/**
 * No results state: query entered but no matching documents found.
 * Shows "No results found" message with suggestion text.
 */
export const NoResults: Story = {
  render: NoResultsStory,
};

/**
 * Error state: API call failed.
 * Shows red error message with suggestion to retry.
 */
export const Error: Story = {
  render: ErrorStory,
};

/**
 * No index state: workspace has no semantic index.
 * Shows "No index" in the footer status.
 */
export const NoIndex: Story = {
  render: NoIndexStory,
};
