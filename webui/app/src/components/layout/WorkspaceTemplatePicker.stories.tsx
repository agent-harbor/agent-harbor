/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Workspace Template Picker modal
 * (Workspace-Templates M6). The `loadTemplates` / `onSubmit` seams are supplied
 * by the story; the catalog fixture is typed with the REST contract.
 *
 * States covered: Default (two groups), WithSelection (a card opened, the
 * Dry-run preview tab), LoadError, Empty.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { templateCatalog } from '~/test/fixtures/org-chart';
import { WorkspaceTemplatePicker } from './WorkspaceTemplatePicker';

export default {
  title: 'Components/WorkspaceTemplatePicker',
  component: WorkspaceTemplatePicker,
  parameters: { layout: 'fullscreen' },
  args: {
    loadTemplates: async () => templateCatalog(),
    onSubmit: async request => ({
      workspaceId: 'ws_01JNEW',
      notice: `Workspace "${request.name}" was created.`,
    }),
    onClose: () => console.log('close'),
  },
} satisfies Meta<typeof WorkspaceTemplatePicker>;

type Story = StoryObj<typeof WorkspaceTemplatePicker>;

/** Templates grouped into Department-Owner and Zero-Human Autonomous cards. */
export const Default: Story = {};

/** A card selected and the Dry-run preview tab open. */
export const WithSelection: Story = {
  decorators: [
    (Story: () => any) => {
      setTimeout(() => {
        document
          .querySelector<HTMLButtonElement>('[data-testid="template-card-solo-full-company"]')
          ?.click();
        document.querySelector<HTMLButtonElement>('#template-tab-preview')?.click();
      }, 300);
      return <Story />;
    },
  ],
};

/** The catalog request failed. */
export const LoadError: Story = {
  args: {
    loadTemplates: async () => {
      throw new Error('403: not allowed to list templates');
    },
  },
};

/** The server offers no templates, and one manifest could not be read. */
export const Empty: Story = {
  args: {
    loadTemplates: async () => ({
      extensions: [],
      problems: ['installed Extension broken-template: invalid manifest'],
    }),
  },
};
