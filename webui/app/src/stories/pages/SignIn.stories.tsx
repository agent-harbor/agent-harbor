/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hub's sign-in page stories (WTA-AREQ5, WSIGN-AREQ2): the production
 * password and passkey page Views over their page ViewModels and the stand-in
 * hub (`stand-ins/sign-in.ts`). A story is the hub's methods and what each
 * step answers; the plays sign in. Every state of the two pages is a story
 * here (the hand-written `Sign In/Password` component stories were folded in,
 * WTA-AREQ10).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';
import type { JSX } from 'solid-js';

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

/** Types a password and presses Sign in. */
async function signIn(canvasElement: HTMLElement) {
  const canvas = within(canvasElement);
  await userEvent.type(await canvas.findByLabelText('Password'), 'a-password');
  await userEvent.click(canvas.getByRole('button', { name: 'Sign in' }));
  return canvas;
}

/** The request is in flight: the button says so and cannot be pressed. */
export const PasswordBusy: Story = {
  render: () => passwordPage({ password: 'pending' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await signIn(canvasElement);
  },
};

/**
 * Throttled: the wait counts down with the button disabled, and the second
 * line says the password was not changed.
 */
export const PasswordThrottled: Story = {
  render: () => passwordPage({ password: { kind: 'throttled', retryAfterSeconds: 42 } }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = await signIn(canvasElement);
    await expect(await canvas.findByTestId('sign-in-message')).toHaveAttribute(
      'data-tone',
      'error',
    );
  },
};

/** Throttled for a minute or more: the line also names the local time the wait ends. */
export const PasswordThrottledLong: Story = {
  render: () => passwordPage({ password: { kind: 'throttled', retryAfterSeconds: 300 } }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = await signIn(canvasElement);
    await canvas.findByTestId('sign-in-message');
  },
};

/** The hub could not be reached. */
export const PasswordUnreachable: Story = {
  render: () => passwordPage({ password: 'unreachable' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = await signIn(canvasElement);
    await canvas.findByTestId('sign-in-message');
  },
};

/** A hub that signs in with a passkey alone: the form becomes a link to the passkey page. */
export const PasskeyOnlyNotice: Story = {
  render: () => passwordPage({ methods: { mode: 'passkey', password: false, passkey: true } }),
};

/**
 * Both factors required: the password was accepted and the browser shows its
 * passkey prompt (drawn over the page by the browser, so not in the story).
 */
export const PasswordThenPasskeyPrompt: Story = {
  render: () =>
    passwordPage({
      methods: { mode: 'password+passkey', password: true, passkey: true },
      password: { kind: 'ticket', ticket: 'ticket-1' },
      passkey: 'pending',
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await signIn(canvasElement);
  },
};

/**
 * The form at a phone's width, with the 16 px gutter: the viewport is pinned
 * to a phone and the page drawn in a 375 px column, so a desktop-size capture
 * shows the phone layout too.
 */
export const PasswordPhoneWidth: Story = {
  render: () => passwordPage({ url: 'http://hub.example.test/auth/password' }),
  globals: { viewport: { value: 'mobile1', isRotated: false } },
  decorators: [
    (Story: () => JSX.Element) => (
      <div class="min-h-screen bg-surface-inset">
        <div class="mx-auto w-[375px] border-x border-bdr">
          <Story />
        </div>
      </div>
    ),
  ],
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

/** The passkey page of a hub that requires both factors. */
export const PasskeyBothFactors: Story = {
  render: () => passkeyPage({ methods: { mode: 'password+passkey', password: true } }),
};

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
