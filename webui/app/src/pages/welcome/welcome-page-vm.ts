/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/welcome` page's ViewModel: the WebUI's part of first-run onboarding,
 * the theme step (specs/Design-System/Themes.md THM-9;
 * specs/User-Onboarding.md § Automatic Desktop App & WebUI Trigger).
 *
 * It asks the account first: when the account already has a theme (chosen on
 * another surface, THM-9d) the step is skipped and the page goes to `next`.
 * Otherwise it shows the step; "Continue" writes the selection to the account
 * (even the untouched default, THM-9c) and goes to `next`. The write finishes
 * in the background: a write without an answer is sent again by the next
 * sync (THM-8d), so the user never waits on it.
 */

import { createSignal } from 'solid-js';

import type { AccountThemeState } from '../../lib/theme-account-sync';
import { isSafeRedirectPath } from '../../lib/auth-redirect';

/** Where the step goes when `next` names no path of this app. */
export const WELCOME_DEFAULT_NEXT = '/';

export type WelcomePhase = 'checking' | 'asking';

export interface WelcomePageVM {
  phase: () => WelcomePhase;
  /** Whether the account keeps the choice (THM-9a). */
  accountLinked: () => boolean;
  /** Where "Continue" goes. */
  next: string;
  continue: () => void;
}

export interface WelcomePageDeps {
  /** Reads the account's theme now and says what it knows (ThemeContext's `resyncAccountTheme`). */
  readAccount: () => Promise<AccountThemeState>;
  /** Writes the current choice to the account (`useTheme().commit`). */
  commit: () => Promise<void>;
  navigate: (path: string, options?: { replace?: boolean }) => void;
  /** The `next` query parameter. */
  next: string | undefined;
}

export function welcomeNext(next: string | undefined): string {
  return isSafeRedirectPath(next) ? next : WELCOME_DEFAULT_NEXT;
}

export function createWelcomePageVM(deps: WelcomePageDeps): WelcomePageVM {
  const next = welcomeNext(deps.next);
  const [phase, setPhase] = createSignal<WelcomePhase>('checking');
  const [account, setAccount] = createSignal<AccountThemeState>('unknown');

  void deps.readAccount().then(
    state => {
      setAccount(state);
      if (state === 'set') deps.navigate(next, { replace: true });
      else setPhase('asking');
    },
    () => setPhase('asking'),
  );

  return {
    phase,
    accountLinked: () => account() === 'set' || account() === 'unset',
    next,
    continue: () => {
      void deps.commit().catch(() => undefined);
      deps.navigate(next);
    },
  };
}
