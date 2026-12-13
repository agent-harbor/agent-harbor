/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `DeviceVerificationView`: the RFC 8628 `/auth/device` approval page, drawn in
 * the sign-in family's `SignInShell` (AUTH-1/2/3). The signed-in user confirms
 * the code a headless `ah login` printed, reviews the requesting device's name
 * and key fingerprint, and approves or denies. A pure View: the route owns the
 * state machine and the requests.
 */

import type { JSX } from 'solid-js';
import { Show } from 'solid-js';

import {
  backToDashboardLabel,
  InlineCodeText,
  SIGN_IN_INPUT_CLASS,
  SignInButton,
  SignInMessage,
  type SignInTone,
} from './SignInParts.js';
import { SignInShell } from './SignInShell.js';
import { format, t } from '../../l10n';

export type DeviceVerificationViewState =
  | 'idle'
  | 'submitting'
  | 'approved'
  | 'denied'
  | 'expired'
  | 'error';

export interface DeviceVerificationViewProps {
  state: DeviceVerificationViewState;
  userCode: string;
  onUserCodeInput: (value: string) => void;
  /** The device asking for access, when the verification link named it. */
  device?: { name: string; fingerprint: string } | null;
  /** The server's word on the decision (success or error copy). */
  message: string;
  onDecide: (decision: 'approve' | 'deny') => void;
  /** Where the outcome's next step leads: the dashboard. */
  homeHref?: string;
}

/** A key fingerprint in 4-character groups, so it wraps between groups, not mid-hash. */
function groupFingerprint(fingerprint: string): string {
  const colon = fingerprint.indexOf(':');
  const prefix = colon >= 0 ? fingerprint.slice(0, colon + 1) : '';
  const hash = colon >= 0 ? fingerprint.slice(colon + 1) : fingerprint;
  const groups = hash.match(/.{1,4}/g) ?? [];
  return [prefix, ...groups].filter(Boolean).join(' ');
}

/** A decided request: the page's heading and its one message (AUTH-34). */
type Outcome = { heading: string; tone: SignInTone; title?: string; text: string };

/** The outcome of a decided request, formatted when shown; undefined while deciding. */
function outcomeOf(state: DeviceVerificationViewState): Outcome | undefined {
  switch (state) {
    case 'approved':
      return {
        heading: format(t`Device approved`),
        tone: 'success',
        text: format(t`The device is signed in. You can return to it and close this window.`),
      };
    case 'denied':
      return {
        heading: format(t`Device denied`),
        tone: 'info',
        text: format(t`The sign-in request was rejected. The device is not signed in.`),
      };
    case 'expired':
      return {
        heading: format(t`Code expired`),
        tone: 'error',
        title: format(t`This code has expired or was already used.`),
        text: format(t`Run \`ah login\` again on the device for a new code.`),
      };
    default:
      return undefined;
  }
}

export function DeviceVerificationView(props: DeviceVerificationViewProps): JSX.Element {
  const deciding = () =>
    props.state === 'idle' || props.state === 'submitting' || props.state === 'error';
  const busy = () => props.state === 'submitting';
  const outcome = () => outcomeOf(props.state);
  return (
    <SignInShell
      heading={outcome()?.heading ?? format(t`Approve a device`)}
      {...(deciding()
        ? { context: format(t`A device is asking to sign in to your account.`) }
        : {})}
      testId="device-verification"
    >
      <Show
        when={deciding()}
        fallback={
          <>
            <SignInMessage
              tone={outcome()?.tone ?? 'info'}
              role={props.state === 'expired' ? 'alert' : 'status'}
              title={outcome()?.title}
            >
              <InlineCodeText text={outcome()?.text ?? props.message} />
            </SignInMessage>
            <a href={props.homeHref ?? '/'} class="btn btn-secondary h-10 w-full">
              {backToDashboardLabel()}
            </a>
          </>
        }
      >
        <p class="text-sm text-text-secondary">
          {format(
            t`Check that the code below matches the one shown on the device, then approve or deny.`,
          )}
        </p>
        <div class="flex flex-col gap-1.5">
          <label for="user-code" class="text-sm font-medium text-text-heading">
            {format(t`Device code`)}
          </label>
          <input
            id="user-code"
            type="text"
            autocomplete="off"
            spellcheck={false}
            value={props.userCode}
            onInput={event => props.onUserCodeInput(event.currentTarget.value)}
            disabled={busy()}
            class={`${SIGN_IN_INPUT_CLASS} text-center font-mono text-base tracking-[0.3em]`}
            dir="ltr"
          />
        </div>
        <Show when={props.device}>
          {device => (
            <dl class="flex flex-col gap-2 rounded-lg bg-surface-inset px-3 py-2.5 text-sm">
              <div>
                <dt class="text-xs font-medium text-text-secondary">
                  {format(t`Requesting device`)}
                </dt>
                <dd class="mt-0.5 font-mono text-text-primary" dir="ltr">
                  {device().name}
                </dd>
              </div>
              <Show when={device().fingerprint}>
                <div>
                  <dt class="text-xs font-medium text-text-secondary">
                    {format(t`Key fingerprint`)}
                  </dt>
                  <dd class="mt-0.5 font-mono text-xs leading-5 text-text-primary" dir="ltr">
                    {groupFingerprint(device().fingerprint)}
                  </dd>
                </div>
              </Show>
            </dl>
          )}
        </Show>
        <Show when={props.state === 'error'}>
          <SignInMessage tone="error">{props.message}</SignInMessage>
        </Show>
        <div class="flex gap-3">
          <button
            type="button"
            onClick={() => props.onDecide('deny')}
            disabled={busy()}
            class="btn btn-secondary h-10 flex-1"
          >
            {format(t({ ctx: 'verb' })`Deny`)}
          </button>
          <div class="flex-1">
            <SignInButton
              type="button"
              label={format(t({ ctx: 'verb' })`Approve`)}
              busyLabel={format(t`Approving…`)}
              busy={busy()}
              onClick={() => props.onDecide('approve')}
            />
          </div>
        </div>
      </Show>
    </SignInShell>
  );
}
