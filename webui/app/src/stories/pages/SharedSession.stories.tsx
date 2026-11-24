/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared session page stories (WTA-AREQ5): the production
 * SharedSessionPageView over createSharedSessionPageVM and the stand-in
 * session stream and recording (`stand-ins/shared-session.ts`), in the app
 * frame. A story is the link: the session it names, and the owner and scope
 * its query string carries.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { SharedSessionPageView } from '../../pages/shared-session/SharedSessionPageView';
import {
  createSharedSessionPageVM,
  type SharedSessionLink,
} from '../../pages/shared-session/shared-session-page-vm';
import { standInServices } from '../../stand-ins';
import {
  createStandInSharedSessionServices,
  type StandInSharedSessionOptions,
} from '../../stand-ins/shared-session';
import { defaultTaskDetailsFixture } from '../../stand-ins/task-details';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';

const SESSION_ID = defaultTaskDetailsFixture().session.id;

function page(
  link: { sessionId: string; ownerName?: string; shareScope?: string },
  options: StandInSharedSessionOptions = {},
) {
  const shared: SharedSessionLink = {
    sessionId: () => link.sessionId,
    ownerName: () => link.ownerName,
    shareScope: () => link.shareScope,
  };
  const vm = createSharedSessionPageVM(
    standInServices(createStandInSharedSessionServices(options)),
    shared,
  );
  return (
    <StorybookProviders>
      <AppPageFrame title="Shared Session">
        <SharedSessionPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Shared Session',
  component: SharedSessionPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof SharedSessionPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** A session shared with anyone holding the link: the banner names its owner and scope. */
export const Default: Story = {
  render: () =>
    page({ sessionId: SESSION_ID, ownerName: 'Ada Lovelace', shareScope: 'Anyone with the link' }),
};

/** A link that carries no owner or scope: the banner says only that the view is read-only. */
export const BareLink: Story = { render: () => page({ sessionId: SESSION_ID }) };

/** A session with no terminal recording: the timeline has no moments to scrub. */
export const NoRecording: Story = {
  render: () => page({ sessionId: SESSION_ID, ownerName: 'Ada Lovelace' }, { recorded: false }),
};

/** A link that names no session. */
export const MissingSession: Story = { render: () => page({ sessionId: '' }) };
