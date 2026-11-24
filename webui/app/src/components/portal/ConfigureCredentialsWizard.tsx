/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The **Configure Credentials** wizard of a Department Connector card
 * (Department SaaS Connectors M6, `specs/Department-SaaS-Connectors.md`
 * "WebUI Surface"; operator decision H). It sits beside `CredentialsManager`
 * (the executor-account matrix of Credential-Automation M13, a different
 * surface) in the portal components.
 *
 * One step per declared credential — session credentials, then the
 * executor-only, write-scoped ones — each with the exact
 * `ah credentials add` command that seals it under its declared service, a
 * copy button, the scopes the manifest declares and its state; and a
 * **Re-check** that reloads the credential status the card's badge shows.
 * The page seals nothing and has no field for a secret: the command runs in
 * a terminal, where it prompts for the secret or runs the provider's
 * sign-in. All the logic is in `configure-credentials-vm.ts`.
 */

import { createSignal, Index, Show } from 'solid-js';
import type { ConnectorCard } from '~/viewmodel/department-connectors-vm';
import type { CredentialHealth } from '~/viewmodel/connector-credential-health-vm';
import {
  configureCredentialsModel,
  statusLabel,
  type WizardCredentialStatus,
  type WizardStep,
} from '~/viewmodel/configure-credentials-vm';

/** Writes text to the clipboard; the default is the browser's. */
export type CopyText = (text: string) => Promise<void>;

const browserCopy: CopyText = async text => {
  if (!navigator.clipboard) throw new Error('the clipboard is not available');
  await navigator.clipboard.writeText(text);
};

export interface ConfigureCredentialsWizardProps {
  card: Pick<ConnectorCard, 'name' | 'title' | 'credentials' | 'executorCredentials'>;
  /** The card's credential health (the badge's answer); `undefined` while loading. */
  health: CredentialHealth | undefined;
  /** Reload the credential status (the badge refreshes with it). */
  onRecheck: () => void;
  /** Whether a re-check is in flight. */
  rechecking?: boolean;
  /** Close the wizard. */
  onClose?: () => void;
  copy?: CopyText;
}

function statusTone(status: WizardCredentialStatus): string {
  if (status.kind === 'reported')
    return status.ready ? 'text-status-success-text' : 'text-status-error-text';
  if (status.kind === 'checking') return 'text-muted';
  return 'text-status-warning-text';
}

function StepView(props: { step: WizardStep; connector: string; copy: CopyText }) {
  const [copied, setCopied] = createSignal<'idle' | 'copied' | 'failed'>('idle');
  const step = () => props.step;
  const testId = () => `wizard-step-${props.connector}-${step().name}`;
  const reported = () => {
    const status = step().status;
    return status.kind === 'reported' ? status : undefined;
  };
  const unavailableReason = () => {
    const status = step().status;
    return status.kind === 'unavailable' ? status.reason : undefined;
  };
  const onCopy = async () => {
    try {
      await props.copy(step().addCommand);
      setCopied('copied');
    } catch {
      setCopied('failed');
    }
  };
  return (
    <li class="rounded-lg border border-bdr-subtle bg-surface-page p-3" data-testid={testId()}>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <p class="text-xs font-medium text-heading">
          Step {step().index}: <span class="font-mono">{step().name}</span>
          <span class="font-mono text-[11px] font-normal text-muted">
            {' '}
            ({step().kind}
            {step().service ? ` · service ${step().service}` : ''})
          </span>
        </p>
        <span
          class={`rounded-full px-2 py-0.5 text-[11px] ${
            step().role === 'executor'
              ? 'bg-status-warning/10 text-primary'
              : 'bg-surface-hover text-secondary'
          }`}
          data-testid={`${testId()}-role`}
        >
          {step().role === 'executor' ? 'executor-only · write-scoped' : 'session'}
        </span>
      </div>
      <p class="mt-1 text-[11px] text-secondary">{step().roleText}</p>
      <div class="mt-2 flex items-start gap-2">
        <code
          class="flex-1 break-all rounded bg-surface-overlay px-2 py-1 font-mono text-[11px] text-heading"
          data-testid={`${testId()}-command`}
        >
          {step().addCommand}
        </code>
        <button
          type="button"
          class="rounded border border-bdr-subtle px-2 py-1 text-[11px] text-secondary hover:text-heading focus-visible:ring-2 focus-visible:ring-cyan-400"
          aria-label={`Copy the command for ${step().name}`}
          onClick={() => void onCopy()}
        >
          {copied() === 'copied' ? 'Copied' : copied() === 'failed' ? 'Copy failed' : 'Copy'}
        </button>
      </div>
      <p class="mt-1 text-[11px] text-secondary">{step().routeText}</p>
      <p class="mt-1 text-[11px] text-muted">
        Scopes the manifest declares:{' '}
        <span class="font-mono">
          {step().scopes.length > 0 ? step().scopes.join(', ') : 'none declared'}
        </span>
      </p>
      <p class={`mt-1 text-[11px] ${statusTone(step().status)}`} data-testid={`${testId()}-status`}>
        Status: {statusLabel(step().status)}
        <Show when={reported()}>
          {status => (
            <>
              <Show when={status().expiresAt}>
                {expiry => <span> · token expires {expiry()}</span>}
              </Show>
              <Show when={(status().intersectedHosts ?? []).length > 0}>
                <span> · released to {status().intersectedHosts!.join(', ')}</span>
              </Show>
            </>
          )}
        </Show>
        <Show when={unavailableReason()}>{reason => <span> · {reason()}</span>}</Show>
      </p>
    </li>
  );
}

export function ConfigureCredentialsWizard(props: ConfigureCredentialsWizardProps) {
  const model = () => configureCredentialsModel(props.card, props.health);
  const copy = () => props.copy ?? browserCopy;
  const titleId = () => `configure-credentials-${props.card.name}-title`;
  return (
    <section
      class="mt-3 space-y-2 rounded-lg border border-cyan-400/40 bg-surface-overlay p-3"
      aria-labelledby={titleId()}
      id={`configure-credentials-${props.card.name}`}
      data-testid={`configure-credentials-${props.card.name}`}
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <h5 id={titleId()} class="text-xs font-semibold text-heading">
          Configure Credentials: {model().title}
        </h5>
        <Show when={props.onClose}>
          {close => (
            <button
              type="button"
              class="text-[11px] text-secondary hover:text-heading focus-visible:ring-2 focus-visible:ring-cyan-400"
              onClick={() => close()()}
            >
              Close
            </button>
          )}
        </Show>
      </div>
      <p
        class="text-[11px] text-secondary"
        data-testid={`configure-credentials-summary-${props.card.name}`}
      >
        {model().summary}
      </p>
      <Show when={!model().nothingToSetUp}>
        <p class="text-[11px] text-muted">
          Run each command in a terminal on the machine whose Agent Harbor vault this server reads.
          It seals the credential under the service the connector declares; this page never asks for
          a secret.
        </p>
        <ol class="space-y-2">
          {/* Index, not For: a re-check rebuilds the model, and each step
              keeps its DOM (focus, the copy state) while its data updates. */}
          <Index each={model().steps}>
            {item => <StepView step={item()} connector={props.card.name} copy={copy()} />}
          </Index>
        </ol>
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="rounded bg-cyan-500/20 px-2 py-1 text-xs text-cyan-300 hover:bg-cyan-500/30 focus-visible:ring-2 focus-visible:ring-cyan-400 disabled:opacity-50"
            disabled={props.rechecking}
            onClick={() => props.onRecheck()}
            data-testid={`configure-credentials-recheck-${props.card.name}`}
          >
            {props.rechecking ? 'Re-checking…' : 'Re-check'}
          </button>
          <span class="text-[11px] text-muted">
            The server reuses one vault read for up to 15 seconds, so a credential sealed just now
            may show on a re-check a little later.
          </span>
        </div>
      </Show>
    </section>
  );
}
