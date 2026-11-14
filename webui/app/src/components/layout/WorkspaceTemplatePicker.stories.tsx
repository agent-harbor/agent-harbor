/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Workspace Template Picker modal
 * (Workspace-Templates M6). The `loadTemplates` / `onSubmit` seams are supplied
 * by the story; the catalog fixture is typed with the REST contract.
 *
 * States covered: Default (two groups), WithSelection (a card opened, the
 * Dry-run preview tab), LoadError, Empty, and (M7) the two outcomes of
 * submitting: AppliedByServer (the server applied the template, so the CLI
 * fallback is not shown) and NotHostedFallsBackToCli (the record was created,
 * the server refused to apply, the reason and the CLI command are shown).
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

/** Pick a template, name the workspace and submit, as an operator would. */
function submitAfterSelecting(): void {
  setTimeout(() => {
    document
      .querySelector<HTMLButtonElement>('[data-testid="template-card-solo-full-company"]')
      ?.click();
    const name = document.querySelector<HTMLInputElement>('[data-testid="workspace-name"]');
    if (name) {
      name.value = 'Acme Corp';
      name.dispatchEvent(new Event('input', { bubbles: true }));
    }
    document.querySelector<HTMLButtonElement>('[data-testid="template-submit"]')?.click();
  }, 300);
}

/** The server applied the template: no CLI fallback is shown. */
export const AppliedByServer: Story = {
  args: {
    onSubmit: async () => ({
      workspaceId: 'ws_01JNEW',
      applied: true,
      notice:
        'Workspace "Acme Corp" (ws_01JNEW) was created and the solo-full-company template was applied: 12 configuration keys changed and 9 directories and READMEs created.',
    }),
  },
  decorators: [
    (Story: () => any) => {
      submitAfterSelecting();
      return <Story />;
    },
  ],
};

/** The server hosts no checkout for the new record: the CLI command is shown. */
export const NotHostedFallsBackToCli: Story = {
  args: {
    onSubmit: async request => ({
      workspaceId: 'ws_01JNEW',
      applied: false,
      notice: `Workspace "${request.name}" (ws_01JNEW) was created, but the server did not apply the ${request.template} template: workspace ws_01JNEW is not hosted by this server.`,
    }),
  },
  decorators: [
    (Story: () => any) => {
      submitAfterSelecting();
      return <Story />;
    },
  ],
};
