/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls` in the browse page's shell (WCALL-AREQ7; ux-home's round-2 note):
 * the history over the stand-in's records, and the page when the hub cannot
 * be read. No network.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { createStandInCallsPageServices } from '../../stand-ins/calls';
import { CallsPageView } from './CallsPageView';
import { createCallsPageVM } from './calls-page-vm';

const meta: Meta<typeof CallsPageView> = {
  title: 'Pages/Calls',
  component: CallsPageView,
  parameters: { layout: 'fullscreen' },
};
export default meta;
type Story = StoryObj<typeof CallsPageView>;

/** The call history in its page. */
export const History: Story = {
  render: () => <CallsPageView vm={createCallsPageVM(createStandInCallsPageServices())} />,
};

/** The hub cannot be read: the page offers to try again. */
export const Unreachable: Story = {
  render: () => (
    <CallsPageView vm={createCallsPageVM(createStandInCallsPageServices({ listFails: true }))} />
  ),
};
