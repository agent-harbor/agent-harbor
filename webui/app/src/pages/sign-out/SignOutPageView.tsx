/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sign-out page's View: the sign-in shell with one "Sign out" button and
 * a way back, drawn from its ViewModel.
 */

import { Show, type JSX } from 'solid-js';
import {
  SignInButton,
  SignInMessage,
  SignInShell,
} from '@agent-harbor/webui-shared/components/sign-in/index';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { SignOutPageVM } from './sign-out-page-vm';

export function SignOutPageView(props: { vm: SignOutPageVM }): JSX.Element {
  return (
    <SignInShell
      heading={format(t({ ctx: 'verb' })`Sign out`)}
      context={format(t`of the Agent Harbor hub`)}
    >
      <p class="text-sm text-text-secondary">
        {format(
          t`This ends this browser's session. You will need the hub's password (or your passkey) to sign in again.`,
        )}
      </p>
      <Show when={props.vm.failed()}>
        <SignInMessage tone="error">
          {format(t`The hub could not be reached, so this browser is still signed in. Try again.`)}
        </SignInMessage>
      </Show>
      <SignInButton
        type="button"
        label={format(t({ ctx: 'verb' })`Sign out`)}
        busyLabel={format(t`Signing out…`)}
        busy={props.vm.busy()}
        onClick={() => void props.vm.signOut()}
      />
      <p class="text-center text-sm">
        <a href="/" class="font-medium text-brand underline-offset-2 hover:underline focus-ring">
          {format(t`Stay signed in`)}
        </a>
      </p>
    </SignInShell>
  );
}
