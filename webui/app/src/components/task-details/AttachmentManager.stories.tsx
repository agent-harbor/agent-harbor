/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for AttachmentManager.
 *
 * This component follows MVVM and accepts pure props. The ViewModel is
 * created internally from these props. No context providers are needed.
 *
 * Features demonstrated:
 * - Drag and drop zone
 * - Image paste support
 * - Batch selection mode
 * - Size/count limit warnings
 * - Attachment type icons
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { AttachmentManager } from '@agent-harbor/webui-shared/components/task-details/AttachmentManager';
import type { Attachment } from '@agent-harbor/webui-shared/viewmodel/attachment-manager-vm';

export default {
  title: 'Components/TaskDetails/AttachmentManager',
  component: AttachmentManager,

  parameters: {
    layout: 'padded',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: 'var(--surface-page)' },
      },
    },
  },

  decorators: [
    (Story: () => any) => (
      <div class="p-8 max-w-2xl">
        <Story />
      </div>
    ),
  ],

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof AttachmentManager>;

type Story = StoryObj<typeof AttachmentManager>;

// Mock callback
const mockOnChange = (attachments: Attachment[]) => {
  console.log('Attachments changed:', attachments);
};

/**
 * Default empty state - shows the drag-drop zone.
 */
export const Empty: Story = {
  args: {
    maxTotalSizeBytes: 10 * 1024 * 1024, // 10MB
    maxAttachmentCount: 10,
    allowedTypes: [],
    onAttachmentsChange: mockOnChange,
  },
};

/**
 * With allowed types restriction.
 * Shows which file types are accepted.
 */
export const WithTypeRestriction: Story = {
  args: {
    maxTotalSizeBytes: 10 * 1024 * 1024,
    maxAttachmentCount: 10,
    allowedTypes: ['image/png', 'image/jpeg', 'text/plain', 'application/pdf'],
    onAttachmentsChange: mockOnChange,
  },
};

/**
 * Small limits - demonstrates warning states.
 * With a small size limit, warnings appear sooner.
 */
export const SmallLimits: Story = {
  args: {
    maxTotalSizeBytes: 1024 * 100, // 100KB
    maxAttachmentCount: 3,
    allowedTypes: [],
    onAttachmentsChange: mockOnChange,
  },
};

/**
 * With token budget - shows token estimation for text files.
 */
export const WithTokenBudget: Story = {
  args: {
    maxTotalSizeBytes: 10 * 1024 * 1024,
    maxAttachmentCount: 10,
    allowedTypes: [],
    onAttachmentsChange: mockOnChange,
    tokenEstimationFactor: 4,
    maxTokenBudget: 1000,
  },
};

/**
 * Collapsed state - component not expanded.
 */
export const Collapsed: Story = {
  args: {
    maxTotalSizeBytes: 10 * 1024 * 1024,
    maxAttachmentCount: 10,
    allowedTypes: [],
    onAttachmentsChange: mockOnChange,
    expanded: false,
  },
};
