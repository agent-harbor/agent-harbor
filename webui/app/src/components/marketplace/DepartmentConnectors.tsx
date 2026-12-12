/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Marketplace **Department Connectors** tab (Department SaaS Connectors
 * M6, `specs/Department-SaaS-Connectors.md` "WebUI Surface"). It lists the
 * `saas-connector` and `department-preset` Extensions grouped by department,
 * each connector card showing its vault credential health badge (operator
 * decision R, from `GET /api/v1/extensions/{name}/credential-status`), its
 * access-policy mode, allowed egress hosts and tool tiers, and below them the
 * queue of held write-gated tool calls as proposal cards with their role
 * spend envelope and, on a pending card, **Approve & Execute** / **Reject
 * with Feedback** (operator decision Q).
 *
 * Each connector card opens its **Configure Credentials** wizard
 * (`components/portal/ConfigureCredentialsWizard.tsx`, decision H): the
 * `ah credentials add` command of every declared credential and a Re-check
 * that reloads the badge. The catalog is read-only and the page seals
 * nothing.
 */

import { createResource, createSignal, For, Show } from 'solid-js';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
import { apiClient } from '~/lib/api';
import {
  loadDepartmentConnectors,
  type ConnectorCard,
  type DepartmentConnectorsServices,
  type DepartmentGroup,
  type PresetCard,
} from '~/viewmodel/department-connectors-vm';
import {
  loadProposalQueue,
  PROPOSAL_QUEUE_FILTERS,
  type DecideConnectorProposals,
  type ListConnectorProposals,
  type ProposalQueueFilter,
} from '~/viewmodel/connector-proposal-card-vm';
import {
  loadCredentialHealth,
  type CredentialHealth,
  type CredentialHealthBadge,
  type GetExtensionCredentialStatus,
} from '~/viewmodel/connector-credential-health-vm';
import { ConnectorProposalCardView, PROPOSAL_STATUS_LABEL } from './ConnectorProposalCard';
import { ConfigureCredentialsWizard } from '../portal/ConfigureCredentialsWizard';

/** What the tab reads and sends; the default is the live REST client. */
export interface DepartmentConnectorsTabServices extends DepartmentConnectorsServices {
  listConnectorProposals: ListConnectorProposals;
  getExtensionCredentialStatus: GetExtensionCredentialStatus;
  /** Approve & Execute / Reject with Feedback (operator decision Q). */
  decideConnectorProposals: DecideConnectorProposals;
}

/** The live services: the REST client. */
export const liveDepartmentConnectorsServices: DepartmentConnectorsTabServices = {
  listSaasConnectors: () => apiClient.listSaasConnectors(),
  listDepartmentPresets: () => apiClient.listDepartmentPresets(),
  getExtensionCredentialStatus: name => apiClient.getExtensionCredentialStatus(name),
  listConnectorProposals: query =>
    apiClient.listConnectorProposals(query.status ? { status: query.status } : {}),
  decideConnectorProposals: {
    approve: (id, request) => apiClient.approveConnectorProposal(id, request),
    reject: (id, note) => apiClient.rejectConnectorProposal(id, note),
  },
};

/** The launch option that enables a connector or preset for a session (never localized). */
const WITH_OPTION = '--with';
/** {@link WITH_OPTION} with a placeholder for the name, as the tab's introduction shows it. */
const WITH_OPTION_USAGE = `${WITH_OPTION} <name>`;

const MODE_CLASS: Record<string, string> = {
  'read-only': 'bg-status-success-bg text-status-success-text',
  'write-gated': 'bg-status-waiting-bg text-status-waiting-text',
};

function Chips(props: { items: string[]; testId?: string; tone?: string; empty?: string }) {
  return (
    <span class="flex flex-wrap gap-1" data-testid={props.testId}>
      <For
        each={props.items}
        fallback={
          <span class="text-[11px] text-muted">
            {props.empty ?? format(t({ comment: 'An empty list of hosts or tools.' })`none`)}
          </span>
        }
      >
        {item => (
          <span
            class={`rounded px-1.5 py-0.5 font-mono text-[11px] ${props.tone ?? 'bg-surface-hover text-secondary'}`}
            dir="auto"
          >
            {item}
          </span>
        )}
      </For>
    </span>
  );
}

const BADGE_CLASS: Record<CredentialHealthBadge, string> = {
  Connected: 'bg-status-success-bg text-status-success-text',
  'Token Expired': 'bg-status-waiting-bg text-status-waiting-text',
  'Needs Setup': 'bg-status-error-bg text-status-error-text',
};

/** The badge's words. */
const BADGE_LABEL: Record<CredentialHealthBadge, Msg> = {
  Connected: t({ comment: "A connector's credential health badge." })`Connected`,
  'Token Expired': t({ comment: "A connector's credential health badge." })`Token Expired`,
  'Needs Setup': t({ comment: "A connector's credential health badge." })`Needs Setup`,
};

/** A credential row's detail: its vault service. */
function serviceDetail(service: string): string {
  return format(
    t({ comment: 'The vault service a credential is sealed under.' })`service ${service}`,
  );
}

/** A credential row's detail: when its access token expires. */
function expiryDetail(expiry: string): string {
  return format(t({ comment: 'The placeholder is an ISO 8601 instant.' })`token expires ${expiry}`);
}

/** A credential row's detail: the hosts the broker would release it to. */
function releasedDetail(hostList: string[]): string {
  const hosts = hostList.join(', ');
  return format(t({ comment: 'The placeholder lists host names.' })`released to ${hosts}`);
}

/** The vault credential health badge, or why there is none. */
function CredentialHealthView(props: {
  name: string;
  health: CredentialHealth | undefined;
  /** The executor credentials the catalog declares, by name. */
  executorCredentials: string[];
}) {
  const badge = () => (props.health?.kind === 'badge' ? props.health.badge : undefined);
  const reason = () => (props.health?.kind === 'unavailable' ? props.health.reason : undefined);
  const rows = () =>
    props.health?.kind === 'badge' || props.health?.kind === 'unavailable'
      ? props.health.credentials
      : [];
  // A server from before `role` reports session credentials only: the
  // executor credentials the catalog declares and its answer omits.
  const unreported = () =>
    props.health?.kind === 'badge'
      ? props.executorCredentials.filter(
          name => !rows().some(row => row.role === 'executor' && row.name === name),
        )
      : [];
  return (
    <div class="mt-2 text-xs" data-testid={`credential-health-${props.name}`}>
      <Show when={props.health === undefined || props.health.kind === 'loading'}>
        <span class="text-muted">{format(t`Checking credentials…`)}</span>
      </Show>
      {/* A current server lists the executor credentials too, so an empty
          answer is "nothing to set up". A server from before `role` lists
          session credentials only: a connector with only executor
          credentials (QuickBooks, operator option 4) then still has some to
          seal. */}
      <Show when={props.health?.kind === 'none-declared' && props.executorCredentials.length === 0}>
        <span class="text-muted">{format(t`No credentials needed`)}</span>
      </Show>
      <Show when={props.health?.kind === 'none-declared' && props.executorCredentials.length > 0}>
        <span class="text-muted" data-testid={`credential-executor-only-${props.name}`}>
          {format(
            t`No session credentials; executor credentials to seal (this server does not report their status): see Configure Credentials`,
          )}
        </span>
      </Show>
      <Show when={badge()}>
        {current => (
          <span
            class={`rounded-full px-2 py-0.5 ${BADGE_CLASS[current()]}`}
            data-testid={`credential-badge-${props.name}`}
          >
            {format(BADGE_LABEL[current()])}
          </span>
        )}
      </Show>
      <Show when={reason()}>
        {text => (
          <span
            class="text-status-waiting-text"
            data-testid={`credential-unavailable-${props.name}`}
          >
            {(() => {
              const reason = text();
              return format(t`Credential status unavailable: ${reason}`);
            })()}
          </span>
        )}
      </Show>
      <Show when={rows().length > 0}>
        <ul class="mt-1 space-y-0.5 font-mono text-[11px] text-secondary">
          <For each={rows()}>
            {row => (
              <li>
                <span dir="ltr">
                  {row.name} ({row.kind}, {row.role}): {row.state}
                </span>
                <Show when={row.service}>
                  {service => <span> · {serviceDetail(service())}</span>}
                </Show>
                <Show when={row.expiresAt}>
                  {expiry => <span> · {expiryDetail(expiry())}</span>}
                </Show>
                <Show when={row.intersectedHosts && row.intersectedHosts.length > 0}>
                  <span> · {releasedDetail(row.intersectedHosts!)}</span>
                </Show>
                <Show when={row.problem}>
                  {problem => <span class="text-status-waiting-text"> · {problem()}</span>}
                </Show>
              </li>
            )}
          </For>
        </ul>
      </Show>
      <Show when={unreported().length > 0}>
        <p
          class="mt-1 text-[11px] text-status-waiting-text"
          data-testid={`credential-executor-unreported-${props.name}`}
        >
          {(() => {
            const names = unreported().join(', ');
            return format(
              t({
                comment: 'The placeholder lists credential names.',
              })`This server does not report the executor credentials (${names}): see Configure Credentials`,
            );
          })()}
        </p>
      </Show>
    </div>
  );
}

function ConnectorCardView(props: {
  card: ConnectorCard;
  getCredentialStatus: GetExtensionCredentialStatus;
}) {
  const card = () => props.card;
  const [health, { refetch }] = createResource(
    () => card().name,
    name => loadCredentialHealth(props.getCredentialStatus, name),
  );
  const [wizardOpen, setWizardOpen] = createSignal(false);
  const mode = () => card().accessMode;
  const titleId = () => `connector-${card().name}-title`;
  const modeTitle = () => {
    const current = mode();
    if (!current.selectable) return format(t`Fixed by the manifest`);
    const option = current.option ?? '';
    const values = current.values.join(', ');
    return format(
      t({
        comment: 'The first placeholder is a manifest option name; the second lists its values.',
      })`Selected by the ${option} option, one of: ${values}`,
    );
  };
  const modeLabel = () => {
    const name = mode().mode;
    if (name === undefined) return format(t`mode not declared`);
    return mode().selectable
      ? format(
          t({
            comment: 'An access mode (read-only, write-gated) the user may change.',
          })`${name} (default)`,
        )
      : name;
  };
  return (
    <article
      class="rounded-xl border border-bdr-subtle bg-surface-overlay p-4"
      aria-labelledby={titleId()}
      data-testid={`connector-card-${card().name}`}
    >
      <div class="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h4 id={titleId()} class="text-sm font-medium text-heading" dir="auto">
            {card().title}
          </h4>
          <p class="mt-0.5 font-mono text-[11px] text-muted">
            <span dir="ltr">
              {card().name} · {versionLabel(card().version)} · {card().department}
            </span>
            {' · '}
            {card().source === 'installed'
              ? format(t({ comment: 'Where a connector comes from.' })`installed`)
              : format(
                  t({
                    comment: 'Where a connector comes from: shipped with the product.',
                  })`built-in`,
                )}
          </p>
        </div>
        <span
          class={`rounded-full px-2 py-0.5 font-mono text-xs ${MODE_CLASS[mode().mode ?? ''] ?? 'bg-surface-hover text-secondary'}`}
          data-testid={`access-mode-${card().name}`}
          title={modeTitle()}
        >
          {modeLabel()}
        </span>
      </div>
      <p class="mt-1 text-xs text-secondary" dir="auto">
        {card().description}
      </p>
      <CredentialHealthView
        name={card().name}
        health={health.latest}
        executorCredentials={card().executorCredentials.map(credential => credential.name)}
      />
      <button
        type="button"
        class="btn btn-secondary btn-sm mt-2"
        aria-expanded={wizardOpen()}
        aria-controls={`configure-credentials-${card().name}`}
        onClick={() => setWizardOpen(open => !open)}
        data-testid={`configure-credentials-open-${card().name}`}
      >
        {format(t`Configure Credentials`)}
      </button>
      <Show when={wizardOpen()}>
        <ConfigureCredentialsWizard
          card={card()}
          health={health.latest}
          rechecking={health.loading}
          onRecheck={() => void refetch()}
          onClose={() => setWizardOpen(false)}
        />
      </Show>
      <dl class="mt-2 space-y-1.5 text-xs">
        <div>
          <dt class="text-muted">{format(t`Allowed egress hosts`)}</dt>
          <dd>
            <Chips items={card().allowedEgressHosts} testId={`egress-${card().name}`} />
          </dd>
        </div>
        <div>
          <dt class="text-muted">
            {(() => {
              const count = card().readOnlyTools.length;
              return format(
                t({
                  comment: 'The placeholder is how many tools the list holds.',
                })`Read-only tools (${count})`,
              );
            })()}
          </dt>
          <dd>
            <Chips items={card().readOnlyTools} testId={`read-tools-${card().name}`} />
          </dd>
        </div>
        <div>
          <dt class="text-muted">
            {(() => {
              const count = card().writeGatedTools.length;
              return format(
                t({
                  comment: 'The placeholder is how many tools the list holds.',
                })`Write-gated tools (${count})`,
              );
            })()}
          </dt>
          <dd>
            <Chips
              items={card().writeGatedTools.map(tool => `${tool.tool} → ${tool.approvalCategory}`)}
              testId={`write-tools-${card().name}`}
              tone="bg-status-waiting-bg text-status-waiting-text"
            />
          </dd>
        </div>
        <div>
          <dt class="text-muted">{format(t`Forbidden tools`)}</dt>
          <dd>
            <Chips
              items={[
                ...card().forbiddenTools,
                ...(card().forbidsAllOtherTools ? [format(t`every other tool`)] : []),
              ]}
              testId={`forbidden-tools-${card().name}`}
              tone="bg-status-error-bg text-status-error-text"
            />
          </dd>
        </div>
      </dl>
    </article>
  );
}

/** A version as the cards show it (`v1.2.0`). */
function versionLabel(version: string): string {
  return format(t({ comment: 'A version number, e.g. v1.2.0.' })`v${version}`);
}

/** A preset member the catalog does not offer. */
function notOfferedLabel(name: string): string {
  return format(
    t({ comment: 'A preset member the catalog does not offer.' })`${name} (not offered)`,
  );
}

function PresetCardView(props: { card: PresetCard }) {
  const card = () => props.card;
  const label = () => {
    const title = card().title;
    return format(
      t({ comment: "The placeholder is a department preset's title." })`Preset ${title}`,
    );
  };
  return (
    <article
      class="rounded-xl border border-brand-primary/40 bg-surface-overlay p-4"
      aria-label={label()}
      data-testid={`preset-card-${card().name}`}
    >
      <p class="text-sm font-medium text-heading">
        <span dir="auto">{card().title}</span>{' '}
        <span class="font-mono text-[11px] text-muted" dir="ltr">
          {WITH_OPTION} {card().name}
        </span>
      </p>
      <p class="mt-1 text-xs text-secondary" dir="auto">
        {card().description}
      </p>
      <p class="mt-2 text-[11px] text-muted">
        {format(t({ comment: 'Followed by the connectors a preset enables.' })`Enables:`)}
      </p>
      <Chips
        items={card().members.map(member =>
          member.listed ? (member.title ?? member.name) : notOfferedLabel(member.name),
        )}
        testId={`preset-members-${card().name}`}
      />
    </article>
  );
}

function GroupView(props: {
  group: DepartmentGroup;
  getCredentialStatus: GetExtensionCredentialStatus;
}) {
  const headingId = () => `department-group-${props.group.id}`;
  return (
    <section
      aria-labelledby={headingId()}
      class="space-y-2"
      data-testid={`department-group-${props.group.id}`}
    >
      <h3 id={headingId()} class="text-sm font-semibold text-heading">
        {props.group.title}{' '}
        <span class="font-mono text-[11px] font-normal text-muted" dir="ltr">
          {props.group.departments.join(', ')}
        </span>
      </h3>
      <For each={props.group.presets}>{card => <PresetCardView card={card} />}</For>
      <div class="grid gap-2 md:grid-cols-2">
        <For each={props.group.connectors}>
          {card => (
            <ConnectorCardView card={card} getCredentialStatus={props.getCredentialStatus} />
          )}
        </For>
      </div>
    </section>
  );
}

/** The queue filter's choice that shows every proposal. */
const ALL_PROPOSALS_LABEL = t({
  comment: "The proposal queue's filter: every decision state.",
})`all`;

/** What an empty queue says, by its filter. */
const EMPTY_QUEUE_LABEL: Record<ProposalQueueFilter, Msg> = {
  pending: t`No pending proposals.`,
  approved: t`No approved proposals.`,
  rejected: t`No rejected proposals.`,
  all: t`No proposals.`,
};

function ProposalQueue(props: { list: ListConnectorProposals; decide: DecideConnectorProposals }) {
  const [filter, setFilter] = createSignal<ProposalQueueFilter>('pending');
  const [queue, { refetch }] = createResource(filter, current =>
    loadProposalQueue(props.list, current),
  );
  return (
    <section aria-labelledby="proposal-queue-title" class="space-y-2" data-testid="proposal-queue">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h3 id="proposal-queue-title" class="text-sm font-semibold text-heading">
            {format(t`Held write-gated tool calls`)}
          </h3>
          <p class="text-xs text-secondary">
            {format(t`Each call runs only once it is approved, exactly as shown.`)}
          </p>
        </div>
        <label class="flex items-center gap-2 text-xs text-secondary">
          {format(
            t({ ctx: 'filter', comment: "The proposal queue's filter by decision state." })`Status`,
          )}
          <select
            value={filter()}
            onChange={event => setFilter(event.currentTarget.value as ProposalQueueFilter)}
            class="rounded border border-bdr-subtle bg-surface-page px-2 py-1 text-xs text-heading focus-ring"
          >
            <For each={PROPOSAL_QUEUE_FILTERS}>
              {option => (
                <option value={option}>
                  {format(option === 'all' ? ALL_PROPOSALS_LABEL : PROPOSAL_STATUS_LABEL[option])}
                </option>
              )}
            </For>
          </select>
        </label>
      </div>
      {/* Keyed: each load produces a new state object, and the branch below
          is chosen from it, so the children re-render for every load. */}
      <Show
        when={queue()}
        keyed
        fallback={<p class="text-xs text-secondary">{format(t`Loading proposals…`)}</p>}
      >
        {current => {
          if (current.kind === 'unavailable') {
            return (
              <p class="text-xs text-secondary" data-testid="proposal-queue-unavailable">
                {format(
                  t`This server does not serve connector proposals; they are held only by a single-user server.`,
                )}
              </p>
            );
          }
          if (current.kind === 'error') {
            return (
              <p role="alert" class="text-xs text-status-error-text" dir="auto">
                {current.message}
              </p>
            );
          }
          return (
            <div class="space-y-2">
              <For
                each={current.cards}
                fallback={
                  <p class="text-xs text-secondary" data-testid="proposal-queue-empty">
                    {format(EMPTY_QUEUE_LABEL[filter()])}
                  </p>
                }
              >
                {card => (
                  <ConnectorProposalCardView
                    card={card}
                    decide={props.decide}
                    onSettled={reload => {
                      if (reload) void refetch();
                    }}
                  />
                )}
              </For>
            </div>
          );
        }}
      </Show>
    </section>
  );
}

export function DepartmentConnectors(props: { services?: DepartmentConnectorsTabServices }) {
  const services = () => props.services ?? liveDepartmentConnectorsServices;
  const [catalog] = createResource(() => loadDepartmentConnectors(services()));
  return (
    <div class="space-y-6" data-testid="department-connectors">
      <p class="text-sm text-secondary">
        {format(
          t`Department SaaS connectors and presets, grouped by department. Every tool a connector does not list as read-only or write-gated is refused. To enable one for a session, pass:`,
        )}{' '}
        <span class="font-mono text-heading" dir="ltr">
          {WITH_OPTION_USAGE}
        </span>
      </p>
      <Show
        when={!catalog.error}
        fallback={
          <p role="alert" class="text-sm text-status-error-text">
            {catalog.error instanceof Error
              ? catalog.error.message
              : format(t`Failed to load the connector catalog`)}
          </p>
        }
      >
        <Show
          when={catalog()}
          fallback={<p class="text-sm text-secondary">{format(t`Loading connectors…`)}</p>}
        >
          {state => (
            <>
              <Show when={state().problems.length > 0}>
                <ul
                  class="space-y-0.5 text-xs text-status-waiting-text"
                  data-testid="catalog-problems"
                >
                  <For each={state().problems}>{problem => <li dir="auto">{problem}</li>}</For>
                </ul>
              </Show>
              <For
                each={state().groups}
                fallback={
                  <p class="text-sm text-secondary">
                    {format(t`No department connectors offered.`)}
                  </p>
                }
              >
                {group => (
                  <GroupView
                    group={group}
                    getCredentialStatus={name => services().getExtensionCredentialStatus(name)}
                  />
                )}
              </For>
            </>
          )}
        </Show>
      </Show>
      <ProposalQueue
        list={query => services().listConnectorProposals(query)}
        decide={services().decideConnectorProposals}
      />
    </div>
  );
}
