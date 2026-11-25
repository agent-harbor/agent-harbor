/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Device-verification (`/auth/device`) page stories (WTA-AREQ5): the
 * production DeviceVerificationPageView over createDeviceVerificationPageVM
 * and the stand-in auth services (`stand-ins/auth.ts`), on a hosted
 * deployment. A story is the verification link's parameters and the
 * server's answer; the play functions press Approve.
 *
 * States covered: Default (idle, code pre-filled, the device consent panel),
 * Approved, Expired (no pending authorization matches the code).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';
import type { SubmitDecisionResult } from '@agent-harbor/platform-contract/viewmodel/device-verification-vm';

import { DeviceVerificationPageView } from '../../pages/auth/DeviceVerificationPageView';
import {
  createDeviceVerificationPageVM,
  type DeviceLinkParams,
} from '../../pages/auth/device-verification-page-vm';
import { standInServices } from '../../stand-ins';
import { createStandInAuthPageServices } from '../../stand-ins/auth';
import { AuthPageFrame } from './auth-page';

function page(link: DeviceLinkParams, decideDevice?: SubmitDecisionResult) {
  const vm = createDeviceVerificationPageVM(
    standInServices(createStandInAuthPageServices(decideDevice ? { decideDevice } : {})),
    () => link,
  );
  return (
    <AuthPageFrame>
      <DeviceVerificationPageView vm={vm} />
    </AuthPageFrame>
  );
}

const meta = {
  title: 'Pages/Auth/DeviceVerification',
  component: DeviceVerificationPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof DeviceVerificationPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Default idle state: code pre-filled, device consent panel shown. */
export const Default: Story = {
  render: () =>
    page({
      userCode: 'BCDF-GHJK',
      deviceName: 'ci-runner-7',
      fingerprint: 'SHA256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08',
    }),
};

/** Press Approve once the page has rendered. */
async function pressApprove({ canvasElement }: { canvasElement: HTMLElement }) {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByRole('button', { name: 'Approve' }));
}

/** Approved state: the play function presses Approve, which succeeds. */
export const Approved: Story = {
  render: () => page({ userCode: 'BCDF-GHJK', deviceName: 'ci-runner-7' }),
  play: async (context: { canvasElement: HTMLElement }) => {
    await pressApprove(context);
    await within(context.canvasElement).findByRole('link', { name: 'Back to dashboard' });
  },
};

/** Expired state: the play function presses Approve; no pending authorization matches the code. */
export const Expired: Story = {
  render: () =>
    page(
      { userCode: 'BCDF-GHJK', deviceName: 'ci-runner-7' },
      {
        state: 'expired',
        message:
          'This code has expired or was already used. Restart the login on your device to get a fresh code.',
      },
    ),
  play: async (context: { canvasElement: HTMLElement }) => {
    await pressApprove(context);
    await within(context.canvasElement).findByText(/expired or was already used/i);
  },
};
