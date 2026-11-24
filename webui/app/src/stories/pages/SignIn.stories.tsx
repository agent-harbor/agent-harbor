/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hub's sign-in page stories (WTA-AREQ5, WSIGN-AREQ2): the production
 * password and passkey page Views over their page ViewModels and the stand-in
 * hub (`stand-ins/sign-in.ts`). A story is the hub's methods and what each
 * step answers; the plays sign in. (`Sign In/*` holds the shared views'
 * component stories, one state each.)
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { PasswordSignInPageView } from '../../pages/sign-in/PasswordSignInPageView';
import { createPasswordSignInPageVM } from '../../pages/sign-in/password-sign-in-page-vm';
import { standInServices } from '../../stand-ins';
import { createStandInSignInServices, type StandInSignInOptions } from '../../stand-ins/sign-in';
import { StorybookProviders } from '../MockProviders';

function passwordPage(options: StandInSignInOptions = {}) {
  const vm = createPasswordSignInPageVM(standInServices(createStandInSignInServices(options)), {
    onSignedIn: () => undefined,
  });
  return (
    <StorybookProviders>
      <PasswordSignInPageView vm={vm} />
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Sign In',
  component: PasswordSignInPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PasswordSignInPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The password form of a password-only hub. */
export const Password: Story = { render: () => passwordPage() };

/** A wrong password: the hub refuses, the form says so at the field. */
export const PasswordWrong: Story = {
  render: () => passwordPage({ password: { kind: 'refused' } }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.type(await canvas.findByLabelText('Password'), 'not-the-password');
    await userEvent.click(canvas.getByRole('button', { name: 'Sign in' }));
    await expect(await canvas.findByTestId('sign-in-message')).toHaveAttribute(
      'data-tone',
      'error',
    );
  },
};

/** The hub has no password set: the page names the hub's own command. */
export const PasswordNotSet: Story = {
  render: () =>
    passwordPage({
      password: { kind: 'not-set', command: 'ah server set-password', user: 'harbor' },
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.type(await canvas.findByLabelText('Password'), 'anything');
    await userEvent.click(canvas.getByRole('button', { name: 'Sign in' }));
    await expect((await canvas.findAllByText(/ah server set-password/)).length).toBeGreaterThan(0);
  },
};

/** A hub that also offers passkey sign-in: the passkey is an alternative. */
export const PasswordOrPasskey: Story = {
  render: () => passwordPage({ methods: { mode: 'password', passkey: true } }),
};

/** A plain-HTTP address that is not this computer: the page warns. */
export const PasswordInsecureOrigin: Story = {
  render: () => passwordPage({ url: 'http://hub.example.test/auth/password' }),
};
