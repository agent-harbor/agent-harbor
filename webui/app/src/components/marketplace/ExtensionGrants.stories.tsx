/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Extension approval screen (M9d): installing an
 * Extension shows each part's requested capabilities, intent forms first, with
 * approve, narrow (untick a request) and deny; an installed Extension's screen
 * shows what is approved, with approve, deny and revoke-one-grant
 * (`specs/Extensions.md` § Capability-bearing parts and grants;
 * `specs/Intents.md` § Capabilities).
 */
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { ExtensionPartGrant } from '@agent-harbor/rest-client';
import { ExtensionGrants } from './ExtensionGrants';

export default {
  title: 'Components/Marketplace/ExtensionGrants',
  component: ExtensionGrants,
  parameters: {
    layout: 'fullscreen',
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ExtensionGrants>;

type Story = StoryObj<typeof ExtensionGrants>;

const POPUP_VIEWED = {
  name: 'intent.session.open-popup',
  scope: { kind: 'intent-sessions', sessions: 'viewed' },
};
const POPUP_ANY = {
  name: 'intent.session.open-popup',
  scope: { kind: 'intent-sessions', sessions: 'any' },
};
const SWITCH_VIEWED = {
  name: 'intent.account.switch',
  scope: { kind: 'intent-sessions', sessions: 'viewed' },
};
const OPEN_TASK = { name: 'intent.open-page', scope: { kind: 'named', id: 'task' } };
const RUN_CODE = { name: 'packaged-code.execute', scope: { kind: 'packaged-code' } };
const FIGMA = {
  name: 'network.connect',
  scope: { kind: 'network-endpoint', host: 'api.figma.com', port: 443 },
};

/** A cost widget's UI plugin asking for three intent forms, and an MCP server. */
const UI_PART: ExtensionPartGrant = {
  partType: 'ui-plugin',
  partId: 'cost-widget',
  pluginId: 'acme-cost-widget',
  requested: [RUN_CODE, POPUP_VIEWED, SWITCH_VIEWED, OPEN_TASK],
  required: [RUN_CODE, POPUP_VIEWED],
  approved: [],
  effective: [],
  missingRequired: [],
};
const MCP_PART: ExtensionPartGrant = {
  partType: 'mcp-server',
  partId: 'figma',
  requested: [FIGMA],
  required: [FIGMA],
  approved: [],
  effective: [],
  missingRequired: [],
};
const PARTS: ExtensionPartGrant[] = [UI_PART, MCP_PART];

const noop = () => {};

/**
 * Install: every request starts approved; unticking one narrows the approval,
 * "Deny" approves nothing of a part, and Install sends the approvals.
 */
export const InstallApproval: Story = {
  render: () => (
    <ExtensionGrants
      mode="install"
      extension="acme-cost"
      version="1.4.0"
      publisher="acme"
      parts={PARTS}
      onInstall={noop}
      onCancel={noop}
    />
  ),
};

/**
 * Install with a required request unticked: the part is marked as one that
 * will not load (`grant-blocked`) before anything is installed.
 */
export const InstallWithRequiredDenied: Story = {
  render: () => (
    <ExtensionGrants
      mode="install"
      extension="acme-cost"
      version="1.4.0"
      publisher="acme"
      parts={PARTS}
      initialDenied={[{ partType: 'ui-plugin', partId: 'cost-widget', access: POPUP_VIEWED }]}
      onInstall={noop}
      onCancel={noop}
    />
  ),
};

/** Installing: the request is in flight. */
export const Installing: Story = {
  render: () => (
    <ExtensionGrants
      mode="install"
      extension="acme-cost"
      version="1.4.0"
      publisher="acme"
      parts={PARTS}
      busy
      onInstall={noop}
      onCancel={noop}
    />
  ),
};

/**
 * Installed: the UI plugin's popup intent is approved for the viewed session
 * only; each approved grant can be revoked on its own, and a request not
 * approved can be approved.
 */
export const Installed: Story = {
  render: () => (
    <ExtensionGrants
      mode="installed"
      extension="acme-cost"
      version="1.4.0"
      publisher="acme"
      parts={[
        {
          ...UI_PART,
          approved: [RUN_CODE, POPUP_VIEWED, OPEN_TASK],
          effective: [RUN_CODE, POPUP_VIEWED, OPEN_TASK],
          state: 'granted',
        },
        { ...MCP_PART, approved: [FIGMA], effective: [FIGMA], state: 'granted' },
      ]}
      onSetApproval={noop}
      onRevoke={noop}
    />
  ),
};

/**
 * Installed with a required grant revoked: the part is `grant-blocked` and
 * names what it is missing.
 */
export const InstalledGrantBlocked: Story = {
  render: () => (
    <ExtensionGrants
      mode="installed"
      extension="acme-cost"
      version="1.4.0"
      publisher="acme"
      parts={[
        {
          ...UI_PART,
          requested: [RUN_CODE, POPUP_ANY],
          required: [RUN_CODE, POPUP_ANY],
          approved: [RUN_CODE],
          effective: [RUN_CODE],
          state: 'grant-blocked',
          missingRequired: [POPUP_ANY],
        },
      ]}
      onSetApproval={noop}
      onRevoke={noop}
    />
  ),
};

/** A change was refused: the server's reason is shown above the parts. */
export const ChangeRefused: Story = {
  render: () => (
    <ExtensionGrants
      mode="installed"
      extension="acme-cost"
      version="1.4.0"
      publisher="acme"
      parts={[{ ...UI_PART, approved: [RUN_CODE], effective: [RUN_CODE], state: 'granted' }]}
      error="installing an Extension or changing its grants needs the organization owner or operator role"
      onSetApproval={noop}
      onRevoke={noop}
    />
  ),
};
