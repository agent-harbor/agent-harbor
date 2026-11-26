/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SaveStatus.
 *
 * SaveStatus is a pure presentation component that accepts a `status` prop
 * of type SaveStatusType ('unsaved' | 'saving' | 'saved' | 'error').
 * No context providers or decorators are needed.
 *
 * Each status maps to a distinct visual state:
 * - unsaved: gray background with empty circle icon
 * - saving: orange background with spinning arrow icon
 * - saved: green background with checkmark icon
 * - error: red background with X icon
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { SaveStatus } from '@agent-harbor/webui-shared/components/task-feed/draft/SaveStatus';

export default {
  title: 'Components/TaskFeed/Draft/SaveStatus',
  component: SaveStatus,
  parameters: {
    layout: 'centered',
  },
  decorators: [
    (Story: () => any) => (
      <div class="p-4 bg-surface-page rounded-lg">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof SaveStatus>;

type Story = StoryObj<typeof SaveStatus>;

/**
 * Unsaved state.
 * Displayed when the draft has pending changes that have not been persisted.
 * Shows a gray pill with an empty circle icon and "Unsaved" text.
 */
export const Unsaved: Story = {
  args: {
    status: 'unsaved',
  },
};

/**
 * Saving state.
 * Displayed while the draft is being persisted to the backend.
 * Shows an orange pill with a spinning arrow icon and "Saving..." text.
 */
export const Saving: Story = {
  args: {
    status: 'saving',
  },
};

/**
 * Saved state.
 * Displayed when all changes have been successfully persisted.
 * Shows a green pill with a checkmark icon and "Saved" text.
 */
export const Saved: Story = {
  args: {
    status: 'saved',
  },
};

/**
 * Error state.
 * Displayed when the save operation failed.
 * Shows a red pill with an X icon and "Save failed" text.
 */
export const SaveError: Story = {
  args: {
    status: 'error',
  },
};
