/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The password sign-in page of the OSS single-user hub, as a pure View on
 * `SignInShell` (`specs/WebUI-PRD.md`, WSIGN-AREQ2). The route
 * (`webui/app/src/routes/auth/password.tsx`) owns the state and the requests;
 * this draws a given state, so each state has a Storybook story.
 *
 * Keyboard: the order is the password field, its show/hide toggle, the "Keep me
 * signed in" checkbox, the button; Enter submits; focus starts in the field.
 */

import type { JSX } from 'solid-js';
import { onMount, Show } from 'solid-js';

import {
  InlineCodeText,
  KeepSignedInCheckbox,
  PasswordField,
  SetPasswordCommand,
  SignInButton,
  SignInMessage,
  type SignInNotice,
} from './SignInParts.js';
import { SignInShell } from './SignInShell.js';

/** The plain-HTTP warning, word for word as the page has always said it. */
export const INSECURE_ORIGIN_WARNING =
  'This page is not encrypted. The password would cross the network unprotected. Open the hub over HTTPS, or on this computer at localhost.';

/** The default context line under the heading. */
export const SIGN_IN_CONTEXT = 'to the Agent Harbor hub';

export interface PasswordSignInViewProps {
  password: string;
  onPasswordInput: (value: string) => void;
  keepSignedIn: boolean;
  onKeepSignedInChange: (checked: boolean) => void;
  /** A request is in flight. */
  busy: boolean;
  /**
   * Both factors are required, the password was accepted, and the browser is
   * showing its passkey prompt to finish (`password+passkey`).
   */
  passkeyPending?: boolean;
  /** Seconds left of a throttle wait; the button is disabled while above zero. */
  waitSeconds?: number;
  /** The message to show (a refusal, the throttle countdown, an unreachable hub). */
  message?: SignInNotice | null;
  /** The hub has no password: its command, and the account it runs as. */
  notSet?: { command: string; user: string } | null;
  /** The page is on plain HTTP away from localhost. */
  insecureOrigin: boolean;
  /** `false` when the hub signs in with a passkey alone. */
  passwordOffered: boolean;
  /** The passkey page, for the passkey-only notice and the alternative link. */
  passkeyHref?: string;
  /**
   * The hub also signs in with a passkey alone, so the page offers it as the
   * alternative under the form (WSIGN-AREQ2), as the passkey page offers the
   * password. Never in `password+passkey` mode, where both are required.
   */
  passkeyAlternative?: boolean;
  /** The line under the heading. */
  context?: string;
  onSubmit: () => void;
}

export function PasswordSignInView(props: PasswordSignInViewProps): JSX.Element {
  let field: HTMLInputElement | undefined;
  onMount(() => field?.focus());
  const waiting = () => (props.waitSeconds ?? 0) > 0;
  const onSubmit = (event: SubmitEvent) => {
    event.preventDefault();
    if (props.busy || waiting()) {
      return;
    }
    props.onSubmit();
  };

  return (
    <SignInShell heading="Sign in" context={props.context ?? SIGN_IN_CONTEXT}>
      {/* No password set: the first thing under the heading, the form below it. */}
      <Show when={props.notSet}>{notSet => <SetPasswordCommand {...notSet()} />}</Show>
      <Show when={props.insecureOrigin}>
        <SignInMessage tone="warning" testId="sign-in-insecure-origin">
          {INSECURE_ORIGIN_WARNING}
        </SignInMessage>
      </Show>
      <Show
        when={props.passwordOffered}
        fallback={
          <SignInMessage tone="info" role="status" testId="sign-in-passkey-only">
            This hub signs in with a passkey.{' '}
            <a
              href={props.passkeyHref ?? '/auth/passkey'}
              class="font-medium text-brand underline-offset-2 hover:underline focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-brand/60"
            >
              Sign in with a passkey
            </a>
            .
          </SignInMessage>
        }
      >
        <form class="flex flex-col gap-4" onSubmit={onSubmit}>
          <PasswordField
            id="webui-password"
            label="Password"
            value={props.password}
            disabled={props.busy}
            onInput={value => props.onPasswordInput(value)}
            ref={element => {
              field = element;
            }}
          />
          <KeepSignedInCheckbox
            checked={props.keepSignedIn}
            disabled={props.busy}
            onChange={checked => props.onKeepSignedInChange(checked)}
          />
          <SignInButton
            label="Sign in"
            busyLabel={props.passkeyPending ? 'Waiting for your passkey…' : 'Signing in…'}
            busy={props.busy}
            disabled={waiting()}
          />
        </form>
      </Show>
      <Show when={props.passwordOffered && props.passkeyAlternative && !props.passkeyPending}>
        <p class="text-center text-sm text-text-secondary">
          <a
            href={props.passkeyHref ?? '/auth/passkey'}
            class="font-medium text-brand underline-offset-2 hover:underline focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-brand/60"
            data-testid="sign-in-passkey-alternative"
          >
            Use a passkey instead
          </a>
        </p>
      </Show>
      <Show when={props.passkeyPending}>
        <SignInMessage tone="info" role="status" testId="sign-in-passkey-pending">
          Password accepted. Confirm with your passkey to finish signing in.
        </SignInMessage>
      </Show>
      <Show when={props.message}>
        {message => (
          <SignInMessage tone={message().tone} testId="sign-in-message">
            <InlineCodeText text={message().text} />
            <Show when={message().detail}>
              {detail => <p class="mt-0.5 text-text-secondary">{detail()}</p>}
            </Show>
          </SignInMessage>
        )}
      </Show>
    </SignInShell>
  );
}
