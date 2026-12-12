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
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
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
  // Messages over the step's values (bound to bare identifiers, which is
  // what a message placeholder takes).
  const stepHeading = (): Msg => {
    const index = step().index;
    return t({
      comment: 'index: the step number; the credential name follows it in monospace',
    })`Step ${index}:`;
  };
  const serviceNote = (service: string): Msg =>
    t({
      comment: 'service: the vault service name the credential is sealed under',
    })`service ${service}`;
  const copyLabel = (): Msg => {
    const name = step().name;
    return t({ comment: 'name: the credential name' })`Copy the command for ${name}`;
  };
  const statusLine = (): Msg => {
    const status = statusLabel(step().status);
    return t({ comment: 'status: the credential state, e.g. ready' })`Status: ${status}`;
  };
  const expiryNote = (expiry: string): Msg =>
    t({ comment: 'expiry: when the token expires' })`token expires ${expiry}`;
  const releasedNote = (hosts: string): Msg =>
    t({
      comment: 'hosts: the comma-separated hosts the credential is released to',
    })`released to ${hosts}`;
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
          {format(stepHeading())}{' '}
          <span class="font-mono" dir="ltr">
            {step().name}
          </span>
          <span class="font-mono text-[11px] font-normal text-muted">
            {' '}
            ({step().kind}
            {step().service ? ` · ${format(serviceNote(step().service!))}` : ''})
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
          {step().role === 'executor'
            ? format(t`executor-only · write-scoped`)
            : format(t({ ctx: 'credential role' })`session`)}
        </span>
      </div>
      <p class="mt-1 text-[11px] text-secondary">{step().roleText}</p>
      <div class="mt-2 flex items-start gap-2">
        <code
          class="flex-1 break-all rounded bg-surface-overlay px-2 py-1 font-mono text-[11px] text-heading"
          dir="ltr"
          data-testid={`${testId()}-command`}
        >
          {step().addCommand}
        </code>
        <button
          type="button"
          class="btn btn-secondary btn-sm flex-none"
          aria-label={format(copyLabel())}
          onClick={() => void onCopy()}
        >
          {copied() === 'copied'
            ? format(t`Copied`)
            : copied() === 'failed'
              ? format(t`Copy failed`)
              : format(t({ ctx: 'verb' })`Copy`)}
        </button>
      </div>
      <p class="mt-1 text-[11px] text-secondary">{step().routeText}</p>
      <p class="mt-1 text-[11px] text-muted">
        {format(t`Scopes the manifest declares:`)}{' '}
        <span class="font-mono">
          {step().scopes.length > 0 ? step().scopes.join(', ') : format(t`none declared`)}
        </span>
      </p>
      <p class={`mt-1 text-[11px] ${statusTone(step().status)}`} data-testid={`${testId()}-status`}>
        {format(statusLine())}
        <Show when={reported()}>
          {status => (
            <>
              <Show when={status().expiresAt}>
                {expiry => <span> · {format(expiryNote(expiry()))}</span>}
              </Show>
              <Show when={(status().intersectedHosts ?? []).length > 0}>
                <span> · {format(releasedNote(status().intersectedHosts!.join(', ')))}</span>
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
  const wizardTitle = (): Msg => {
    const title = model().title;
    return t({ comment: 'title: the connector title' })`Configure Credentials: ${title}`;
  };
  return (
    <section
      class="mt-3 space-y-2 rounded-lg border border-brand-primary/40 bg-surface-overlay p-3"
      aria-labelledby={titleId()}
      id={`configure-credentials-${props.card.name}`}
      data-testid={`configure-credentials-${props.card.name}`}
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <h5 id={titleId()} class="text-xs font-semibold text-heading">
          {format(wizardTitle())}
        </h5>
        <Show when={props.onClose}>
          {close => (
            <button
              type="button"
              class="text-[11px] text-secondary hover:text-heading focus-ring"
              onClick={() => close()()}
            >
              {format(t`Close`)}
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
          {format(
            t`Run each command in a terminal on the machine whose Agent Harbor vault this server reads. It seals the credential under the service the connector declares; this page never asks for a secret.`,
          )}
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
            class="btn btn-secondary btn-sm"
            disabled={props.rechecking}
            onClick={() => props.onRecheck()}
            data-testid={`configure-credentials-recheck-${props.card.name}`}
          >
            {props.rechecking ? format(t`Re-checking…`) : format(t`Re-check`)}
          </button>
          <span class="text-[11px] text-muted">
            {format(
              t`The server reuses one vault read for up to 15 seconds, so a credential sealed just now may show on a re-check a little later.`,
            )}
          </span>
        </div>
      </Show>
    </section>
  );
}
