/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Department SaaS Connectors M6 — the Marketplace **Department Connectors**
 * tab: the connector and preset catalog grouped by department with each
 * connector's vault credential health badge (operator decision R), and the
 * cards of held write-gated tool calls with their role spend envelope and,
 * on a pending card, Approve & Execute / Reject with Feedback (operator
 * decision Q).
 *
 * Mock justification: `~/lib/api` is replaced by `vi.fn` stand-ins (the
 * repo's pattern for route tests, as in `marketplace.install.test.tsx`)
 * because this file tests the route's rendering of what the REST client
 * answers. The catalog endpoint is tested over a real server against the real
 * built-in manifests in `crates/ah-rest-server/tests/connector_catalog.rs`,
 * the proposal endpoints in `crates/ah-rest-server/tests/connector_proposals.rs`,
 * the credential status over a real server and vault in
 * `crates/ah-rest-server/tests/connector_credentials.rs`, the decisions with
 * the WebUI's credentials over a real server in the same proposals file, and
 * the client's requests in `js-libs/rest-client/tests/connector_catalog.test.ts`.
 *
 * Each card's Configure Credentials wizard (decision H) is covered here as
 * rendered: its steps, a copy (the clipboard is a recording stand-in passed
 * through the browser's `navigator.clipboard`, which jsdom lacks) and a
 * Re-check that asks the server again and refreshes the badge. Its
 * commands come from the catalog; their text is checked against the real
 * manifests in `crates/ah-rest-server/tests/connector_catalog.rs`.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import {
  APPROVED_BY_WEBUI,
  APPROVED_IN_BROWSER,
  CONNECTORS,
  CREDENTIAL_STATUSES,
  EXECUTED_REFUND,
  PENDING_REFUND,
  PRESETS,
  REJECTED_BY_WEBUI,
  STRIPE_FROM_AN_OLDER_SERVER,
  STRIPE_WRITE_KEY_MISSING,
} from '~/test/fixtures/department-connectors';

/** The server's reason for refusing a decision whose WebUI cookie it did not accept (an expired session). */
const COOKIE_REFUSAL =
  "the WebUI session cookie (`ah_ui_session`) decides a proposal only when the session is live and the request comes from the WebUI's own page (Sec-Fetch-Site: same-origin and X-AH-Requested-With: webui); sign in again with `ah webui --open`, or decide with `ah proposals approve|reject`";

const browseMarketplace = vi.hoisted(() => vi.fn());
const listExtensions = vi.hoisted(() => vi.fn());
const listSaasConnectors = vi.hoisted(() => vi.fn());
const listDepartmentPresets = vi.hoisted(() => vi.fn());
const listConnectorProposals = vi.hoisted(() => vi.fn());
const getExtensionCredentialStatus = vi.hoisted(() => vi.fn());
const approveConnectorProposal = vi.hoisted(() => vi.fn());
const rejectConnectorProposal = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', () => ({
  apiClient: {
    browseMarketplace,
    listExtensions,
    listSaasConnectors,
    listDepartmentPresets,
    listConnectorProposals,
    getExtensionCredentialStatus,
    approveConnectorProposal,
    rejectConnectorProposal,
  },
}));

import Marketplace from '../marketplace';

function renderMarketplace() {
  return render(() => (
    <MetaProvider>
      <Marketplace />
    </MetaProvider>
  ));
}

async function openConnectorsTab() {
  renderMarketplace();
  fireEvent.click(screen.getByRole('tab', { name: 'Department Connectors' }));
  await waitFor(() => expect(screen.getByTestId('department-group-finance')).toBeTruthy());
}

describe('renders department connectors catalog and write-gated proposal approval cards', () => {
  beforeEach(() => {
    browseMarketplace.mockResolvedValue({ registry: '', extensions: [] });
    listExtensions.mockResolvedValue({ default: [], installed: [], clamped: [] });
    listSaasConnectors.mockResolvedValue(CONNECTORS);
    listDepartmentPresets.mockResolvedValue(PRESETS);
    getExtensionCredentialStatus.mockImplementation(async (name: string) => {
      const status = CREDENTIAL_STATUSES[name];
      if (!status) throw Object.assign(new Error('Not Found'), { status: 404 });
      return status;
    });
    listConnectorProposals.mockImplementation(async (query: { status?: string }) => ({
      proposals: [PENDING_REFUND, EXECUTED_REFUND].filter(
        p => query.status === undefined || p.status === query.status,
      ),
    }));
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('keeps the Extensions tab first and loads the connector catalog only when its tab opens', async () => {
    renderMarketplace();
    const extensions = screen.getByRole('tab', { name: 'Extensions' });
    expect(extensions.getAttribute('aria-selected')).toBe('true');
    expect(screen.getByRole('tabpanel').getAttribute('aria-labelledby')).toBe(extensions.id);
    expect(listSaasConnectors).not.toHaveBeenCalled();

    // Arrow keys move between the tabs (WAI-ARIA tabs pattern).
    fireEvent.keyDown(extensions, { key: 'ArrowRight' });
    const connectors = screen.getByRole('tab', { name: 'Department Connectors' });
    expect(connectors.getAttribute('aria-selected')).toBe('true');
    expect(document.activeElement).toBe(connectors);
    await waitFor(() => expect(listSaasConnectors).toHaveBeenCalledTimes(1));
    expect(listDepartmentPresets).toHaveBeenCalledTimes(1);
  });

  it('groups Finance, Marketing and Legal connectors with mode, hosts and tiers', async () => {
    await openConnectorsTab();
    const headings = screen
      .getAllByRole('heading', { level: 3 })
      .map(h => h.textContent?.split(' ')[0]);
    expect(headings.slice(0, 4)).toEqual(['Finance', 'Marketing', 'Legal', 'Other']);

    const finance = screen.getByTestId('department-group-finance');
    const stripe = within(finance).getByTestId('connector-card-stripe-finance');
    expect(within(stripe).getByTestId('access-mode-stripe-finance').textContent).toContain(
      'write-gated (default)',
    );
    expect(within(stripe).getByTestId('egress-stripe-finance').textContent).toContain(
      'api.stripe.com',
    );
    expect(within(stripe).getByTestId('write-tools-stripe-finance').textContent).toContain(
      'stripe.refunds.create → spend.approve',
    );
    expect(within(stripe).getByTestId('forbidden-tools-stripe-finance').textContent).toContain(
      'stripe.payouts.create',
    );
    const mercury = within(finance).getByTestId('connector-card-mercury-brex-treasury');
    expect(
      within(mercury).getByTestId('forbidden-tools-mercury-brex-treasury').textContent,
    ).toContain('every other tool');

    const marketing = screen.getByTestId('department-group-marketing');
    expect(within(marketing).getByTestId('connector-card-hubspot-crm')).toBeTruthy();

    const legal = screen.getByTestId('department-group-legal');
    expect(within(legal).getByTestId('connector-card-notion-knowledge')).toBeTruthy();
    const docusign = within(legal).getByTestId('connector-card-docusign-pandadoc-legal');
    expect(
      within(docusign).getByTestId('access-mode-docusign-pandadoc-legal').textContent?.trim(),
    ).toBe('read-only');
    const suite = within(legal).getByTestId('preset-members-legal-suite');
    expect(suite.textContent).toContain('DocuSign & PandaDoc Legal Connector');
    expect(suite.textContent).toContain('google-workspace-docs (not offered)');

    const other = screen.getByTestId('department-group-other');
    expect(within(other).getByTestId('connector-card-acme-hris')).toBeTruthy();
    expect(within(other).getByTestId('access-mode-acme-hris').textContent).toContain(
      'mode not declared',
    );
  });

  it('badges each connector card from its credential status', async () => {
    await openConnectorsTab();
    await waitFor(() =>
      expect(screen.getByTestId('credential-badge-stripe-finance').textContent).toBe('Connected'),
    );
    expect(getExtensionCredentialStatus).toHaveBeenCalledWith('stripe-finance');
    expect(screen.getByTestId('credential-health-stripe-finance').textContent).toContain(
      'released to api.stripe.com',
    );
    await waitFor(() =>
      expect(screen.getByTestId('credential-badge-hubspot-crm').textContent).toBe('Token Expired'),
    );
    expect(screen.getByTestId('credential-health-hubspot-crm').textContent).toContain(
      'token expires 2025-11-15T00:00:00.000Z',
    );
    const docusign = screen.getByTestId('credential-health-docusign-pandadoc-legal');
    await waitFor(() =>
      expect(
        within(docusign).getByTestId('credential-badge-docusign-pandadoc-legal').textContent,
      ).toBe('Needs Setup'),
    );
    expect(docusign.textContent).toContain('docusign-oauth (oauth_subscription, session): missing');
    expect(docusign.textContent).toContain('not sealed in the vault');

    // No badge: nothing declared, a locked vault, and a connector with no status (404).
    await waitFor(() =>
      expect(screen.getByTestId('credential-health-mercury-brex-treasury').textContent).toContain(
        'No credentials needed',
      ),
    );
    await waitFor(() =>
      expect(screen.getByTestId('credential-unavailable-notion-knowledge').textContent).toContain(
        'cannot unlock its vault',
      ),
    );
    await waitFor(() =>
      expect(screen.getByTestId('credential-unavailable-acme-hris').textContent).toContain(
        'does not report credential status',
      ),
    );
    for (const name of ['mercury-brex-treasury', 'notion-knowledge', 'acme-hris']) {
      expect(screen.queryByTestId(`credential-badge-${name}`)).toBeNull();
    }
  });

  it('opens the Configure Credentials wizard with each declared credential and its command', async () => {
    const writeText = vi.fn(async (_text: string) => {});
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    await openConnectorsTab();
    const stripe = screen.getByTestId('connector-card-stripe-finance');
    await waitFor(() =>
      expect(within(stripe).getByTestId('credential-badge-stripe-finance').textContent).toBe(
        'Connected',
      ),
    );
    const open = within(stripe).getByRole('button', { name: 'Configure Credentials' });
    expect(open.getAttribute('aria-expanded')).toBe('false');
    fireEvent.click(open);
    expect(open.getAttribute('aria-expanded')).toBe('true');
    const wizard = within(stripe).getByTestId('configure-credentials-stripe-finance');
    expect(open.getAttribute('aria-controls')).toBe(wizard.id);

    // The session credential, ready, then the executor credential, labelled.
    const session = within(wizard).getByTestId('wizard-step-stripe-finance-stripe-restricted-key');
    expect(
      within(session).getByTestId('wizard-step-stripe-finance-stripe-restricted-key-command')
        .textContent,
    ).toBe('ah credentials add --service stripe --credential stripe-restricted-key --kind api_key');
    expect(
      within(session).getByTestId('wizard-step-stripe-finance-stripe-restricted-key-status')
        .textContent,
    ).toContain('ready');
    const executor = within(wizard).getByTestId('wizard-step-stripe-finance-stripe-write-key');
    expect(
      within(executor).getByTestId('wizard-step-stripe-finance-stripe-write-key-role').textContent,
    ).toBe('executor-only · write-scoped');
    expect(
      within(executor).getByTestId('wizard-step-stripe-finance-stripe-write-key-status')
        .textContent,
    ).toContain('ready');
    expect(within(stripe).getByTestId('credential-health-stripe-finance').textContent).toContain(
      'stripe-write-key (api_key, executor): sealed',
    );
    expect(executor.textContent).toContain('refunds:write');
    // The page asks for no secret.
    expect(wizard.querySelector('input, textarea')).toBeNull();

    fireEvent.click(
      within(executor).getByRole('button', { name: 'Copy the command for stripe-write-key' }),
    );
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith(
        'ah credentials add --service stripe --credential stripe-write-key --kind api_key',
      ),
    );
    await waitFor(() => expect(within(executor).getByText('Copied')).toBeTruthy());

    // Re-check asks the server again; the badge follows the new answer.
    getExtensionCredentialStatus.mockImplementation(async (name: string) => {
      if (name !== 'stripe-finance') return CREDENTIAL_STATUSES[name]!;
      return {
        ...CREDENTIAL_STATUSES[name]!,
        credentials: [
          {
            name: 'stripe-restricted-key',
            role: 'session' as const,
            kind: 'api_key',
            state: 'missing' as const,
          },
          STRIPE_WRITE_KEY_MISSING.credentials[1]!,
        ],
      };
    });
    const before = getExtensionCredentialStatus.mock.calls.length;
    fireEvent.click(within(wizard).getByTestId('configure-credentials-recheck-stripe-finance'));
    await waitFor(() =>
      expect(within(stripe).getByTestId('credential-badge-stripe-finance').textContent).toBe(
        'Needs Setup',
      ),
    );
    expect(getExtensionCredentialStatus.mock.calls.length).toBe(before + 1);
    expect(
      within(session).getByTestId('wizard-step-stripe-finance-stripe-restricted-key-status')
        .textContent,
    ).toContain('not sealed in the vault');
    expect(
      within(executor).getByTestId('wizard-step-stripe-finance-stripe-write-key-status')
        .textContent,
    ).toContain('not sealed in the vault');

    fireEvent.click(within(wizard).getByRole('button', { name: 'Close' }));
    expect(within(stripe).queryByTestId('configure-credentials-stripe-finance')).toBeNull();
  });

  it('badges a card Needs Setup for a missing executor credential', async () => {
    getExtensionCredentialStatus.mockImplementation(async (name: string) =>
      name === 'stripe-finance' ? STRIPE_WRITE_KEY_MISSING : CREDENTIAL_STATUSES[name]!,
    );
    await openConnectorsTab();
    const health = screen.getByTestId('credential-health-stripe-finance');
    await waitFor(() =>
      expect(within(health).getByTestId('credential-badge-stripe-finance').textContent).toBe(
        'Needs Setup',
      ),
    );
    expect(health.textContent).toContain('stripe-restricted-key (api_key, session): sealed');
    expect(health.textContent).toContain('stripe-write-key (api_key, executor): missing');
  });

  it('says a server from before `role` does not report the executor credentials', async () => {
    getExtensionCredentialStatus.mockImplementation(async (name: string) => {
      if (name === 'stripe-finance') return STRIPE_FROM_AN_OLDER_SERVER;
      if (name === 'quickbooks-accounting') {
        return { name, vault: 'readable', credentials: [] };
      }
      return CREDENTIAL_STATUSES[name]!;
    });
    await openConnectorsTab();
    await waitFor(() =>
      expect(screen.getByTestId('credential-badge-stripe-finance').textContent).toBe('Connected'),
    );
    const stripe = screen.getByTestId('credential-health-stripe-finance');
    expect(stripe.textContent).toContain('stripe-restricted-key (api_key, session): sealed');
    expect(
      within(stripe).getByTestId('credential-executor-unreported-stripe-finance').textContent,
    ).toContain('stripe-write-key');
    const quickbooks = screen.getByTestId('connector-card-quickbooks-accounting');
    await waitFor(() =>
      expect(
        within(quickbooks).getByTestId('credential-executor-only-quickbooks-accounting'),
      ).toBeTruthy(),
    );
    expect(quickbooks.textContent).not.toContain('No credentials needed');
  });

  it('gives QuickBooks its executor step and Needs Setup instead of "nothing to set up"', async () => {
    await openConnectorsTab();
    const card = screen.getByTestId('connector-card-quickbooks-accounting');
    await waitFor(() =>
      expect(within(card).getByTestId('credential-badge-quickbooks-accounting').textContent).toBe(
        'Needs Setup',
      ),
    );
    expect(card.textContent).not.toContain('No credentials needed');
    expect(
      within(card).getByTestId('credential-health-quickbooks-accounting').textContent,
    ).toContain('qbo-write-oauth (oauth_subscription, executor): missing');
    fireEvent.click(within(card).getByRole('button', { name: 'Configure Credentials' }));
    const wizard = within(card).getByTestId('configure-credentials-quickbooks-accounting');
    expect(
      within(wizard).getByTestId('configure-credentials-summary-quickbooks-accounting').textContent,
    ).toBe('no session credentials; 0 of 1 executor credential ready.');
    expect(
      within(wizard).getByTestId('wizard-step-quickbooks-accounting-qbo-write-oauth-status')
        .textContent,
    ).toContain('not sealed in the vault');
    expect(wizard.textContent).not.toContain('not reported');
    expect(
      within(wizard).getByTestId('wizard-step-quickbooks-accounting-qbo-write-oauth-command')
        .textContent,
    ).toBe(
      'ah credentials add --service quickbooks --credential qbo-write-oauth --kind oauth_subscription --client-id <ID>',
    );
    expect(wizard.textContent).not.toContain('nothing to set up');

    // A connector that declares nothing says so, with no step.
    const mercury = screen.getByTestId('connector-card-mercury-brex-treasury');
    fireEvent.click(within(mercury).getByRole('button', { name: 'Configure Credentials' }));
    const empty = within(mercury).getByTestId('configure-credentials-mercury-brex-treasury');
    expect(empty.textContent).toContain('there is nothing to set up');
    expect(within(empty).queryByRole('listitem')).toBeNull();
  });

  it('renders held proposals with parameters, authority, route and receipt', async () => {
    await openConnectorsTab();
    await waitFor(() =>
      expect(screen.getByTestId(`proposal-card-${PENDING_REFUND.id}`)).toBeTruthy(),
    );
    expect(listConnectorProposals).toHaveBeenLastCalledWith({ status: 'pending' });
    const pending = screen.getByTestId(`proposal-card-${PENDING_REFUND.id}`);
    expect(within(pending).getByTestId('proposal-authority').textContent).toBe('spend.approve');
    expect(within(pending).getByTestId('proposal-amount').textContent).toBe('$150.00');
    expect(within(pending).getByTestId('proposal-session').textContent).toBe(
      PENDING_REFUND.session_id,
    );
    const args = within(pending).getByTestId('proposal-arguments');
    expect(args.textContent).toContain('charge');
    expect(args.textContent).toContain('"ch_123"');
    expect(args.textContent).toContain('metadata.reason');
    expect(within(pending).getByTestId('proposal-route').textContent).toContain('finance_lead');
    expect(within(pending).getByTestId('proposal-route').textContent).toContain('notified');
    expect(within(pending).getByTestId('proposal-spend-envelope').textContent).toContain(
      "finance_lead's per-request envelope covers $150.00",
    );
    expect(within(pending).queryByTestId('proposal-receipt')).toBeNull();

    // The pending card offers both decisions (decision Q); no CLI fallback.
    expect(within(pending).getByRole('button', { name: 'Approve & Execute' })).toBeTruthy();
    expect(within(pending).getByRole('button', { name: 'Reject with Feedback' })).toBeTruthy();
    const tab = screen.getByTestId('department-connectors');
    expect(tab.textContent).not.toMatch(/ah proposals (approve|reject)/);

    // The status filter shows decided proposals with their receipts.
    fireEvent.change(screen.getByLabelText('Status'), { target: { value: 'approved' } });
    await waitFor(() =>
      expect(screen.getByTestId(`proposal-card-${EXECUTED_REFUND.id}`)).toBeTruthy(),
    );
    expect(listConnectorProposals).toHaveBeenLastCalledWith({ status: 'approved' });
    const executed = screen.getByTestId(`proposal-card-${EXECUTED_REFUND.id}`);
    expect(within(executed).getByTestId('proposal-decision').textContent).toContain('dana');
    expect(within(executed).getByTestId('proposal-receipt').textContent).toContain(
      'effect_performed',
    );
    expect(within(executed).getByTestId('proposal-receipt').textContent).toContain('re_1');
    // A decided card offers no decision.
    expect(within(executed).queryByTestId('proposal-actions')).toBeNull();
  });

  async function pendingCard() {
    await openConnectorsTab();
    await waitFor(() =>
      expect(screen.getByTestId(`proposal-card-${PENDING_REFUND.id}`)).toBeTruthy(),
    );
    return screen.getByTestId(`proposal-card-${PENDING_REFUND.id}`);
  }

  it('approves after confirmation, shows the answered card and reloads the queue', async () => {
    approveConnectorProposal.mockResolvedValue(APPROVED_BY_WEBUI);
    const card = await pendingCard();
    const loads = listConnectorProposals.mock.calls.length;
    fireEvent.click(within(card).getByRole('button', { name: 'Approve & Execute' }));
    const confirm = within(card).getByTestId('proposal-approve-confirm');
    expect(confirm.textContent).toContain('Approve and run stripe.refunds.create for $150.00 now?');
    expect(approveConnectorProposal).not.toHaveBeenCalled();
    fireEvent.input(within(confirm).getByLabelText('Note (optional)'), {
      target: { value: 'checked the charge' },
    });
    fireEvent.click(within(confirm).getByRole('button', { name: 'Confirm Approve & Execute' }));
    await waitFor(() =>
      expect(approveConnectorProposal).toHaveBeenCalledWith(PENDING_REFUND.id, {
        note: 'checked the charge',
      }),
    );
    // The queue is loaded again (the approved proposal leaves `pending`).
    await waitFor(() => expect(listConnectorProposals.mock.calls.length).toBeGreaterThan(loads));
    expect(rejectConnectorProposal).not.toHaveBeenCalled();
  });

  it('rejects only with feedback, which is sent as the note', async () => {
    rejectConnectorProposal.mockResolvedValue(REJECTED_BY_WEBUI);
    // The queue keeps answering the pending refund, so the card stays and
    // shows the answer it was given.
    const card = await pendingCard();
    fireEvent.click(within(card).getByRole('button', { name: 'Reject with Feedback' }));
    const form = within(card).getByTestId('proposal-reject-form');
    const send = within(form).getByRole('button', { name: 'Reject' }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    const field = within(form).getByLabelText('Feedback for the agent (required)');
    fireEvent.input(field, { target: { value: '   ' } });
    expect(send.disabled).toBe(true);
    fireEvent.input(field, { target: { value: 'Refund the original card instead' } });
    expect(send.disabled).toBe(false);
    fireEvent.click(send);
    await waitFor(() =>
      expect(rejectConnectorProposal).toHaveBeenCalledWith(
        PENDING_REFUND.id,
        'Refund the original card instead',
      ),
    );
    expect(approveConnectorProposal).not.toHaveBeenCalled();
  });

  it('shows the decided card the server answered', async () => {
    rejectConnectorProposal.mockResolvedValue(REJECTED_BY_WEBUI);
    // Reloading would replace the card; hold the reload so the answered card
    // is what the test sees.
    const card = await pendingCard();
    listConnectorProposals.mockImplementation(() => new Promise(() => {}));
    fireEvent.click(within(card).getByRole('button', { name: 'Reject with Feedback' }));
    const form = within(card).getByTestId('proposal-reject-form');
    fireEvent.input(within(form).getByLabelText('Feedback for the agent (required)'), {
      target: { value: 'Refund the original card instead' },
    });
    fireEvent.click(within(form).getByRole('button', { name: 'Reject' }));
    await waitFor(() =>
      expect(within(card).getByTestId('proposal-status').textContent).toBe('rejected'),
    );
    const decision = within(card).getByTestId('proposal-decision').textContent;
    expect(decision).toContain('owner');
    expect(decision).toContain('with the desktop app');
    expect(decision).toContain('Refund the original card instead');
    expect(within(card).queryByTestId('proposal-actions')).toBeNull();
  });

  // In a plain browser the WebUI decides with its session cookie (operator
  // decision Q): the answered card names the WebUI as the proof.
  it('shows a decision made in a plain browser as made with the WebUI', async () => {
    approveConnectorProposal.mockResolvedValue(APPROVED_IN_BROWSER);
    const card = await pendingCard();
    listConnectorProposals.mockImplementation(() => new Promise(() => {}));
    fireEvent.click(within(card).getByRole('button', { name: 'Approve & Execute' }));
    fireEvent.click(within(card).getByRole('button', { name: 'Confirm Approve & Execute' }));
    await waitFor(() =>
      expect(within(card).getByTestId('proposal-status').textContent).toBe('approved'),
    );
    expect(within(card).getByTestId('proposal-decision').textContent).toContain('with the WebUI');
    expect(within(card).queryByTestId('proposal-actions')).toBeNull();
  });

  // A cookie the server does not accept (an expired session) is refused: the
  // card shows that reason.
  it("shows a refused decision's reason and keeps the card pending", async () => {
    approveConnectorProposal.mockRejectedValue(
      Object.assign(new Error('Forbidden'), {
        status: 403,
        apiError: {
          type: 'about:blank',
          title: 'Forbidden',
          status: 403,
          detail: COOKIE_REFUSAL,
        },
      }),
    );
    const card = await pendingCard();
    fireEvent.click(within(card).getByRole('button', { name: 'Approve & Execute' }));
    fireEvent.click(within(card).getByRole('button', { name: 'Confirm Approve & Execute' }));
    await waitFor(() => expect(within(card).getByTestId('proposal-decision-error')).toBeTruthy());
    const alert = within(card).getByTestId('proposal-decision-error');
    expect(alert.getAttribute('role')).toBe('alert');
    expect(alert.textContent).toContain('Not allowed to decide this proposal');
    expect(alert.textContent).toContain(COOKIE_REFUSAL);
    expect(within(card).getByTestId('proposal-status').textContent).toBe('pending');
  });

  it('says so when the server serves no proposals, and shows catalog failures', async () => {
    listConnectorProposals.mockRejectedValue(
      Object.assign(new Error('Not Found'), { status: 404 }),
    );
    await openConnectorsTab();
    await waitFor(() => expect(screen.getByTestId('proposal-queue-unavailable')).toBeTruthy());
    cleanup();

    listSaasConnectors.mockRejectedValue(new Error('catalog unavailable'));
    renderMarketplace();
    fireEvent.click(screen.getByRole('tab', { name: 'Department Connectors' }));
    await waitFor(() => expect(screen.getByText('catalog unavailable')).toBeTruthy());
    expect(screen.getByText('catalog unavailable').getAttribute('role')).toBe('alert');
  });
});
