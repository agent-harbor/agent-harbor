/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Step 2, "Connect Account & Sync Vault" (User-Onboarding.md § GUI Step 2).
 *
 * Sign in, use a different server, or skip. Signing in starts the device grant
 * and then polls `GET /api/onboard/sign-in/status` until the grant is approved
 * and the post-sign-in vault pull has reported (§ GUI Step 2 Flow items 2–5);
 * the step then swaps to a confirmation panel naming the account and what the
 * vault brought, and the wizard re-reads the status so the later steps see
 * the synced credentials.
 *
 * Nothing here mentions executors, bootstrap tokens, QUIC or "enrolling this
 * machine": joining the fleet is something the daemon does once the user is
 * signed in, not a step they perform. The type this screen reads has nowhere
 * to put such a detail, which is how that anti-requirement is enforced rather
 * than merely intended.
 */

import { createSignal, onCleanup, Show } from 'solid-js';
import type {
  WizardState,
  OnboardingStatus,
  PlatformConnectionBody,
} from '../../main/onboarding-wizard/wizard-state';
import { DEFAULT_SERVER, enrollmentMessage } from '../../main/onboarding-wizard/fleet-steps';
import {
  pollSignIn,
  signedInMessage,
  SIGN_IN_APPROVAL_TIMEOUT_MS,
  SIGN_IN_POLL_INTERVAL_MS,
  vaultSyncMessage,
  vaultSyncWarning,
  VAULT_SYNC_TIMEOUT_MS,
  type SignInPhase,
} from '../../main/onboarding-wizard/vault-sync-steps';

interface ConnectAccountScreenProps {
  state: WizardState;
  status: OnboardingStatus;
  onNext: () => void;
  onBack: () => void;
  onRefresh: () => Promise<void>;
}

export const ConnectAccountScreen = (props: ConnectAccountScreenProps) => {
  const connection = (): PlatformConnectionBody | undefined => props.status.platformConnection;
  const [showServer, setShowServer] = createSignal(false);
  const [server, setServer] = createSignal(connection()?.server ?? DEFAULT_SERVER);
  const [userCode, setUserCode] = createSignal<string | null>(null);
  const [verificationUri, setVerificationUri] = createSignal<string | null>(null);
  const [phase, setPhase] = createSignal<SignInPhase | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  // Each sign-in attempt gets a number; the wait belongs to the newest one
  // only. Cancel and leaving the screen bump it, so an abandoned wait still
  // sleeping between polls ends on its next tick instead of resuming beside a
  // new attempt (and clearing that attempt's "Syncing…" when it finishes).
  let attempt = 0;
  onCleanup(() => {
    attempt += 1;
  });

  const busy = () => phase() !== null;
  const signedIn = () => connection()?.signedIn === true;

  const signIn = async () => {
    const mine = ++attempt;
    const abandoned = () => mine !== attempt;
    setError(null);
    setPhase('waiting-for-approval');
    try {
      const prompt = await (window as any).electron.wizardSignIn(server());
      if (abandoned()) return;
      // The device flow hands back a code the human types elsewhere.
      if (prompt?.userCode) {
        setUserCode(prompt.userCode);
        setVerificationUri(prompt.verificationUriComplete ?? prompt.verificationUri ?? null);
      }
      const outcome = await pollSignIn(() => (window as any).electron.wizardSignInStatus(), {
        intervalMs: SIGN_IN_POLL_INTERVAL_MS,
        approvalTimeoutMs: SIGN_IN_APPROVAL_TIMEOUT_MS,
        syncTimeoutMs: VAULT_SYNC_TIMEOUT_MS,
        onPhase: setPhase,
        isCancelled: abandoned,
      });
      if (outcome.kind === 'cancelled' || abandoned()) return;
      if (outcome.kind === 'expired') {
        setError('The sign-in was not completed in time. You can try again, or skip.');
        return;
      }
      // Signed in. Re-read the status, so the plan, the agent list and the
      // browser profiles reflect what the vault pull materialized.
      setUserCode(null);
      await props.onRefresh();
    } catch (e) {
      // A failed sign-in is not a dead end: the choices stay, including skip.
      if (!abandoned()) setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (!abandoned()) setPhase(null);
    }
  };

  const cancel = () => {
    attempt += 1;
    setUserCode(null);
    setPhase(null);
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
      <h1>Connect your Agent Harbor account</h1>

      <Show
        when={signedIn()}
        fallback={
          <>
            <p class="screen-note">
              Sign in to sync your existing coding-agent credentials and browser sessions from your
              end-to-end encrypted vault, and to control every agent you run — on this machine and
              on every other machine you use — from one web dashboard.
            </p>
            <p class="screen-note">
              This machine joins your fleet automatically once you sign in, and any credentials
              already in your account will be configured automatically.
            </p>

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

            <Show when={phase() === 'waiting-for-approval'}>
              <p class="screen-note" data-testid="connect-waiting">
                Waiting for you to finish signing in…
              </p>
            </Show>
            <Show when={phase() === 'syncing'}>
              <div data-testid="connect-syncing">
                <p class="screen-note">✓ Signed in</p>
                <p class="screen-note">Syncing your account's credentials and browser sessions…</p>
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
                disabled={busy()}
                data-testid="connect-toggle-server"
              >
                {showServer() ? 'Hide server' : 'Use a different server'}
              </button>
              <Show when={showServer()}>
                <input
                  type="text"
                  value={server()}
                  disabled={busy()}
                  data-testid="connect-server-input"
                  onInput={e => setServer(e.currentTarget.value)}
                />
              </Show>
            </div>

            <div class="screen-actions">
              <button type="button" onClick={props.onBack} data-testid="connect-back">
                Back
              </button>
              <Show
                when={busy()}
                fallback={
                  <>
                    <button type="button" onClick={skip} data-testid="connect-skip">
                      Not now — set up locally
                    </button>
                    <button type="button" onClick={signIn} data-testid="connect-sign-in">
                      Sign in or create an account
                    </button>
                  </>
                }
              >
                <button type="button" onClick={cancel} data-testid="connect-cancel">
                  Cancel
                </button>
              </Show>
            </div>
          </>
        }
      >
        {/* The confirmation panel (§ GUI Step 2 Flow item 5). */}
        <div class="connect-confirmation" data-testid="connect-confirmation">
          <p class="screen-note" data-testid="connect-signed-in">
            ✓ {signedInMessage(connection())}
          </p>
          <Show when={enrollmentMessage(connection())}>
            <p class="screen-note" data-testid="connect-enrollment-message">
              {enrollmentMessage(connection())}
            </p>
          </Show>
          <Show when={vaultSyncMessage(connection()?.vaultSync)}>
            <p class="screen-note" data-testid="connect-vault-sync">
              ✓ {vaultSyncMessage(connection()?.vaultSync)}
            </p>
          </Show>
          <Show when={vaultSyncWarning(connection()?.vaultSync)}>
            <p class="screen-error" data-testid="connect-vault-sync-warning">
              {vaultSyncWarning(connection()?.vaultSync)}
            </p>
          </Show>
          <div class="screen-actions">
            <button type="button" onClick={props.onNext} data-testid="connect-continue">
              Continue
            </button>
          </div>
        </div>
      </Show>
    </div>
  );
};
