/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The email-verification page's ViewModel: on load it submits the link's
 * token and shows the outcome (the server's message, or why it failed).
 */

import { createSignal } from 'solid-js';
import type { VerifyEmailViewState } from '@agent-harbor/webui-shared/components/sign-in/index';

import type { AuthPageServices } from './services';

export interface VerifyEmailPageVM {
  state: () => VerifyEmailViewState;
  message: () => string;
  /** Submits the link's token (the page calls it once, on mount). */
  start: () => Promise<void>;
}

export function createVerifyEmailPageVM(
  services: AuthPageServices,
  token: () => string,
): VerifyEmailPageVM {
  const [state, setState] = createSignal<VerifyEmailViewState>('idle');
  const [message, setMessage] = createSignal('');
  return {
    state,
    message,
    start: async () => {
      setState('submitting');
      const next = await services.verifyEmail(token());
      setState(next.status);
      setMessage(
        next.status === 'success'
          ? (next.result?.message ?? '')
          : next.serverError || next.fieldErrors['token'] || '',
      );
    },
  };
}
