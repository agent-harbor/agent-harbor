/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in services for the hub's sign-in pages (WTA-AREQ10): a hub offering
 * the given methods, each step answering the given outcome, at a secure
 * local address unless a story says otherwise. `replaced` records where a
 * signed-in viewer was sent; `passwords` and `keepSignedIn` what the form
 * sent.
 */

import type { EnrolOutcome, PasskeyOutcome, SignInMethods } from '../lib/passkey-sign-in';
import type { PasswordSignInOutcome } from '../lib/password-sign-in';
import type { SignInPageServices } from '../pages/sign-in/services';

export interface StandInSignInOptions {
  methods?: Partial<SignInMethods> | 'unreachable';
  /** `pending`: the hub never answers (the request stays in flight). */
  password?: PasswordSignInOutcome | 'unreachable' | 'pending';
  /** `pending`: the browser's passkey prompt stays open. */
  passkey?: PasskeyOutcome | 'pending';
  enrol?: EnrolOutcome;
  /** The page's address (default: `https://hub.example.test/auth/password`). */
  url?: string;
}

export interface StandInSignIn extends SignInPageServices {
  replaced: string[];
  sent: Array<{ password: string; keepSignedIn: boolean }>;
}

export function createStandInSignInServices(options: StandInSignInOptions = {}): StandInSignIn {
  const replaced: string[] = [];
  const sent: StandInSignIn['sent'] = [];
  const url = options.url ?? 'https://hub.example.test/auth/password';
  return {
    replaced,
    sent,
    methods: async () => {
      if (options.methods === 'unreachable') throw new Error('unreachable');
      return {
        mode: 'password',
        password: true,
        passkey: false,
        enrol: false,
        required: true,
        ...options.methods,
      };
    },
    submitPassword: async (password, keepSignedIn) => {
      sent.push({ password, keepSignedIn });
      if (options.password === 'unreachable') throw new Error('unreachable');
      if (options.password === 'pending') return new Promise<never>(() => undefined);
      return options.password ?? { kind: 'signed-in' };
    },
    signInWithPasskey: async () => {
      if (options.passkey === 'pending') return new Promise<never>(() => undefined);
      return options.passkey ?? { kind: 'signed-in' };
    },
    enrolPasskey: async () => options.enrol ?? { kind: 'enrolled', id: 'pk-1' },
    location: {
      url: () => new URL(url),
      isSecureContext: () => new URL(url).protocol === 'https:',
      replace: path => {
        replaced.push(path);
      },
    },
  };
}
