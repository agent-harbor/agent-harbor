/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the hub's sign-in pages on `SignInShell`
 * (`specs/WebUI-PRD.md`, WSIGN-AREQ2): one story per state the requirement
 * names. Light and dark come from the toolbar's theme (the screenshot script's
 * `--theme both`), and the phone width from its `mobile` size; the
 * `PhoneWidth` story also pins a phone viewport for the browser.
 *
 * Every story draws the pure Views with fixed props: no request is made and no
 * timer runs, so each screenshot is stable.
 */

import type { JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  PasskeySignInView,
  PasswordSignInView,
  type PasskeySignInViewProps,
  type PasswordSignInViewProps,
} from '@agent-harbor/webui-shared/components/sign-in/index';

const noop = () => undefined;

const passwordBase: PasswordSignInViewProps = {
  password: '',
  onPasswordInput: noop,
  keepSignedIn: false,
  onKeepSignedInChange: noop,
  busy: false,
  insecureOrigin: false,
  passwordOffered: true,
  onSubmit: noop,
};

const passkeyBase: PasskeySignInViewProps = {
  secure: true,
  methodsKnown: true,
  passkeyOffered: true,
  enrolOffered: false,
  bothFactors: false,
  passwordOffered: false,
  keepSignedIn: false,
  onKeepSignedInChange: noop,
  busy: false,
  nickname: '',
  onNicknameInput: noop,
  onSignIn: noop,
  onEnrol: noop,
};

const meta = {
  title: 'Sign In/Password',
  component: PasswordSignInView,
  parameters: { layout: 'fullscreen' },
  args: passwordBase,
} satisfies Meta<typeof PasswordSignInView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The form as a signed-out visitor first sees it. */
export const Default: Story = {};

/** The request is in flight: the button says so and cannot be pressed. */
export const Busy: Story = {
  args: { busy: true, keepSignedIn: true },
};

/** A wrong password: the text `password-sign-in` has always produced. */
export const WrongPassword: Story = {
  args: {
    message: {
      tone: 'error',
      text: 'The password was not recognized. If the hub has no password yet, run `ah server set-password` on the hub.',
      field: true,
    },
  },
};

/**
 * Throttled: the wait counts down (shown here at 42 s) with the button
 * disabled, and the second line says the password was not changed.
 */
export const Throttled: Story = {
  args: {
    waitSeconds: 42,
    message: {
      tone: 'error',
      text: 'Too many attempts. Try again in 42\u00a0s.',
      detail: 'Your password was not changed.',
    },
  },
};

/** Throttled for a minute or more: the line also names the local time the wait ends. */
export const ThrottledLong: Story = {
  args: {
    waitSeconds: 300,
    message: {
      tone: 'error',
      text: 'Too many attempts. Try again in 300\u00a0s, until 14:05.',
      detail: 'Your password was not changed.',
    },
  },
};

/** No password set: the exact command this hub sent, and the second way. */
export const NoPasswordSet: Story = {
  args: {
    notSet: {
      command: 'ah server set-password --db-path /var/lib/agent-harbor/daemon.sqlite',
      user: 'agent-harbor',
    },
  },
};

/** The hub could not be reached. */
export const Unreachable: Story = {
  args: {
    message: { tone: 'error', text: 'The hub could not be reached. Try again.' },
  },
};

/** Plain HTTP away from localhost: the warning stays, next to the checkbox. */
export const PlainHttpWarning: Story = {
  args: { insecureOrigin: true },
};

/** A hub that signs in with a passkey alone: the form becomes a link. */
export const PasskeyOnlyNotice: Story = {
  args: { passwordOffered: false },
};

/**
 * The form at a phone's width, with the 16 px gutter. The browser viewport is
 * pinned to a phone, and the page is drawn in a 375 px column so a desktop-size
 * screenshot shows the phone layout too.
 */
export const PhoneWidth: Story = {
  args: { insecureOrigin: true, keepSignedIn: true },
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

/**
 * Both factors required: the password was accepted and the browser shows its
 * passkey prompt (drawn over the page by the browser, so not in the story).
 */
export const BothFactorsPasskeyPrompt: Story = {
  args: { busy: true, passkeyPending: true },
};

/** The passkey page of a hub that requires both factors. */
export const PasskeyPageBothFactors: StoryObj<typeof PasskeySignInView> = {
  render: () => <PasskeySignInView {...passkeyBase} bothFactors={true} passkeyOffered={true} />,
};

/** The passkey page, signed out, with "Keep me signed in". */
export const PasskeyPage: StoryObj<typeof PasskeySignInView> = {
  render: () => <PasskeySignInView {...passkeyBase} />,
};

/** The passkey page on an origin where WebAuthn cannot run. */
export const PasskeyInsecureOrigin: StoryObj<typeof PasskeySignInView> = {
  render: () => <PasskeySignInView {...passkeyBase} secure={false} />,
};
