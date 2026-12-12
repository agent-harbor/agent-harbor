/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The passkey page of the OSS single-user hub, as a pure View on `SignInShell`
 * (`specs/WebUI-PRD.md`, WSIGN-AREQ2): passkey sign-in with "Keep me signed in",
 * and the enrolment of a new passkey by a browser already signed in. The route
 * (`webui/app/src/routes/auth/passkey.tsx`) owns the state and the ceremony.
 * Its texts are the ones the page has always shown.
 */

import type { JSX } from 'solid-js';
import { Show } from 'solid-js';

import {
  InlineCodeText,
  KeepSignedInCheckbox,
  SIGN_IN_INPUT_CLASS,
  SIGN_IN_LINK_CLASS,
  SignInButton,
  SignInMessage,
  type SignInNotice,
} from './SignInParts.js';
import { SignInShell } from './SignInShell.js';
import {
  signInContext,
  signInWithPasskeyLabel,
  waitingForPasskeyLabel,
} from './PasswordSignInView.js';
import { format, t } from '../../l10n';

/** The secure-context warning, word for word as the page has always said it. */
export const passkeyInsecureWarning = (): string =>
  format(
    t`A passkey needs this page to be opened over HTTPS, or on this computer at localhost. Open the hub over HTTPS to use a passkey.`,
  );

/** The insecure-origin warning's id: the disabled button names it as its reason. */
const INSECURE_ID = 'sign-in-insecure-origin';

export interface PasskeySignInViewProps {
  /** The page is in a secure context, so WebAuthn can run. */
  secure: boolean;
  /** The hub's sign-in methods have been read. */
  methodsKnown: boolean;
  /** Passkey sign-in is offered on its own (not as the second factor). */
  passkeyOffered: boolean;
  /** A passkey can be enrolled here. */
  enrolOffered: boolean;
  /** The hub requires the password and a passkey together. */
  bothFactors: boolean;
  /** The hub also offers the password alone, so the page links to it. */
  passwordOffered?: boolean;
  keepSignedIn: boolean;
  onKeepSignedInChange: (checked: boolean) => void;
  busy: boolean;
  /** Seconds left of a throttle wait. */
  waitSeconds?: number;
  message?: SignInNotice | null;
  nickname: string;
  onNicknameInput: (value: string) => void;
  onSignIn: () => void;
  onEnrol: () => void;
  /** The password page. */
  passwordHref?: string;
  context?: string;
}

export function PasskeySignInView(props: PasskeySignInViewProps): JSX.Element {
  const waiting = () => (props.waitSeconds ?? 0) > 0;
  return (
    <SignInShell heading={signInWithPasskeyLabel()} context={props.context ?? signInContext()}>
      <Show when={!props.secure}>
        <SignInMessage id={INSECURE_ID} tone="warning" testId="sign-in-insecure-origin">
          {passkeyInsecureWarning()}
        </SignInMessage>
      </Show>
      <Show
        when={
          props.methodsKnown && !props.passkeyOffered && !props.enrolOffered && !props.bothFactors
        }
      >
        <SignInMessage tone="info" role="status">
          {format(t`Passkey sign-in is not set up on this hub.`)}
        </SignInMessage>
      </Show>
      <Show when={props.bothFactors}>
        <SignInMessage
          tone="info"
          role="status"
          title={format(t`This hub requires your password and a passkey.`)}
        >
          {format(t`Sign in with your password first, then confirm with your passkey.`)}
        </SignInMessage>
        <a href={props.passwordHref ?? '/auth/password'} class="btn btn-primary h-10 w-full">
          {format(t`Sign in with your password`)}
        </a>
      </Show>
      {/* On an insecure origin the button stays, disabled, and names the
          warning above as the reason (AUTH-21). */}
      <Show when={props.passkeyOffered && !props.bothFactors}>
        <div class="flex flex-col gap-4">
          <KeepSignedInCheckbox
            checked={props.keepSignedIn}
            disabled={props.busy}
            onChange={checked => props.onKeepSignedInChange(checked)}
          />
          <SignInButton
            type="button"
            label={signInWithPasskeyLabel()}
            busyLabel={waitingForPasskeyLabel()}
            busy={props.busy}
            disabled={waiting() || !props.secure}
            {...(props.secure ? {} : { describedBy: INSECURE_ID })}
            onClick={() => props.onSignIn()}
          />
        </div>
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
      <Show when={props.secure && props.enrolOffered}>
        <form
          class="flex flex-col gap-3 border-t border-bdr pt-4"
          onSubmit={event => {
            event.preventDefault();
            if (!props.busy) {
              props.onEnrol();
            }
          }}
        >
          <h2 class="text-base font-semibold text-text-heading">
            {format(t`Add a passkey to this hub`)}
          </h2>
          <p class="text-sm text-text-secondary">
            {format(t`Sign in with your password first. Then add the passkey for this device.`)}
          </p>
          <div class="flex flex-col gap-1.5">
            <label class="text-sm font-medium text-text-heading" for="passkey-nickname">
              {format(t`Name for this passkey`)}
            </label>
            <input
              id="passkey-nickname"
              name="nickname"
              type="text"
              maxLength={64}
              disabled={props.busy}
              value={props.nickname}
              onInput={event => props.onNicknameInput(event.currentTarget.value)}
              class={SIGN_IN_INPUT_CLASS}
            />
          </div>
          <button
            type="submit"
            disabled={props.busy}
            class="btn btn-secondary h-10 w-full rounded-lg"
          >
            {format(t`Add a passkey`)}
          </button>
        </form>
      </Show>
      <Show when={!props.bothFactors && props.passwordOffered}>
        <p class="text-center text-sm text-text-secondary">
          <a href={props.passwordHref ?? '/auth/password'} class={SIGN_IN_LINK_CLASS}>
            {format(t`Use a password instead`)}
          </a>
        </p>
      </Show>
    </SignInShell>
  );
}
