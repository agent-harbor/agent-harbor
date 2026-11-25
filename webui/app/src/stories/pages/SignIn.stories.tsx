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

import { PasskeySignInPageView } from '../../pages/sign-in/PasskeySignInPageView';
import { createPasskeySignInPageVM } from '../../pages/sign-in/passkey-sign-in-page-vm';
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

function passkeyPage(options: StandInSignInOptions = {}) {
  const vm = createPasskeySignInPageVM(
    standInServices(
      createStandInSignInServices({
        url: 'https://hub.example.test/auth/passkey',
        ...options,
        methods: {
          mode: 'passkey',
          password: false,
          passkey: true,
          ...(options.methods as object),
        },
      }),
    ),
    { onSignedIn: () => undefined },
  );
  return (
    <StorybookProviders>
      <PasskeySignInPageView vm={vm} />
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

/** The passkey page of a passkey-only hub. */
export const Passkey: Story = { render: () => passkeyPage() };

/** The passkey page where passkeys can be added (a relying party is configured). */
export const PasskeyEnrol: Story = { render: () => passkeyPage({ methods: { enrol: true } }) };

/** The browser has no passkey or the prompt was dismissed. */
export const PasskeyCancelled: Story = {
  render: () => passkeyPage({ passkey: { kind: 'cancelled' } }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByRole('button', { name: 'Sign in with a passkey' }));
    await expect(await canvas.findByTestId('sign-in-message')).toHaveAttribute('data-tone', 'info');
  },
};

/** A plain-HTTP address that is not this computer: passkeys cannot be used. */
export const PasskeyInsecureOrigin: Story = {
  render: () => passkeyPage({ url: 'http://hub.example.test/auth/passkey' }),
};
