/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fleet-Connect M6, Step "Connect Account".
 *
 * Sign in, use a different server, or skip. Nothing here mentions executors,
 * bootstrap tokens, QUIC or "enrolling this machine": joining the fleet is
 * something the daemon does once the user is signed in, not a step they
 * perform. The type this screen reads has nowhere to put such a detail, which
 * is how that anti-requirement is enforced rather than merely intended.
 */

import { createSignal, Show } from 'solid-js';
import type {
  WizardState,
  OnboardingStatus,
  PlatformConnectionBody,
} from '../../main/onboarding-wizard/wizard-state';

interface ConnectAccountScreenProps {
  state: WizardState;
  status: OnboardingStatus;
  onNext: () => void;
  onBack: () => void;
  onRefresh: () => Promise<void>;
}

import { DEFAULT_SERVER, enrollmentMessage } from '../../main/onboarding-wizard/fleet-steps';

export const ConnectAccountScreen = (props: ConnectAccountScreenProps) => {
  const connection = (): PlatformConnectionBody | undefined => props.status.platformConnection;
  const [showServer, setShowServer] = createSignal(false);
  const [server, setServer] = createSignal(connection()?.server ?? DEFAULT_SERVER);
  const [userCode, setUserCode] = createSignal<string | null>(null);
  const [verificationUri, setVerificationUri] = createSignal<string | null>(null);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  const signIn = async () => {
    setBusy(true);
    setError(null);
    try {
      const result = await (window as any).electron.wizardSignIn(server());
      // The device flow hands back a code the human types elsewhere; the
      // browser flow completes in its own window and returns neither.
      if (result?.userCode) {
        setUserCode(result.userCode);
        setVerificationUri(result.verificationUri ?? null);
      }
      await props.onRefresh();
      if (connection()?.signedIn) props.onNext();
    } catch (e) {
      // A failed sign-in is not a dead end: the choices stay, including skip.
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const skip = async () => {
    // Recorded, so the next run does not ask again, and never penalized.
    await (window as any).electron.wizardSkipSignIn();
    props.onNext();
  };

  const copyCode = async () => {
    const code = userCode();
    if (code) await navigator.clipboard.writeText(code);
  };

  return (
    <div class="screen connect-account-screen" data-testid="connect-account-screen">
      <h1>Connect this computer to Agent Harbor</h1>

      <Show when={enrollmentMessage(connection())}>
        <p class="screen-note" data-testid="connect-enrollment-message">
          {enrollmentMessage(connection())}
        </p>
      </Show>

      <Show when={userCode()}>
        <div class="device-code" data-testid="connect-device-code">
          <p>Open this address on any device:</p>
          <p class="device-uri" data-testid="connect-verification-uri">
            {verificationUri() ?? 'https://agent-harbor.com/device'}
          </p>
          <p>and enter this code:</p>
          <p class="device-user-code" data-testid="connect-user-code">
            {userCode()}
          </p>
          <button type="button" onClick={copyCode} data-testid="connect-copy-code">
            Copy code
          </button>
        </div>
      </Show>

      <Show when={error()}>
        <p class="screen-error" data-testid="connect-error">
          {error()}
        </p>
      </Show>

      <div class="server-selector">
        <button
          type="button"
          onClick={() => setShowServer(!showServer())}
          data-testid="connect-toggle-server"
        >
          {showServer() ? 'Hide server' : 'Use a different server'}
        </button>
        <Show when={showServer()}>
          <input
            type="text"
            value={server()}
            data-testid="connect-server-input"
            onInput={e => setServer(e.currentTarget.value)}
          />
        </Show>
      </div>

      <div class="screen-actions">
        <button type="button" onClick={props.onBack} data-testid="connect-back">
          Back
        </button>
        <button type="button" onClick={skip} data-testid="connect-skip">
          Skip for now
        </button>
        <button type="button" onClick={signIn} disabled={busy()} data-testid="connect-sign-in">
          Sign in
        </button>
      </div>
    </div>
  );
};
