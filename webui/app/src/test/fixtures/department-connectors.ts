/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fixtures for the Department Connectors tab (Department SaaS Connectors
 * M6). The catalog entries mirror the built-in manifests under
 * `ah-lib/extensions/` as `GET /api/v1/extensions?category=saas-connector`
 * projects them (`crates/ah-rest-server/tests/connector_catalog.rs` checks
 * that projection against the real manifests); the proposal is the wire
 * `Proposal` of `specs/REST-Service/API.md` §"Proposals"; the credential
 * statuses are the wire `ExtensionCredentialStatusResponse` of
 * `specs/REST-Service/API.md` §"Extensions" (operator decision R), as
 * `crates/ah-rest-server/tests/connector_credentials.rs` reads them from a
 * real vault.
 */

import type {
  ConnectorCatalogExtension,
  ConnectorCatalogResponse,
  ConnectorProposal,
  ExtensionCredentialStatusResponse,
} from '@agent-harbor/rest-client';

export const STRIPE_FINANCE: ConnectorCatalogExtension = {
  name: 'stripe-finance',
  title: 'Stripe Finance & Billing Connector',
  version: '1.0.0',
  description: 'Read-only Stripe ledger and write-gated refund proposals.',
  categories: ['saas-connector'],
  source: 'built-in',
  dependsOn: [],
  connectorPolicy: {
    department: 'finance',
    allowedEgressHosts: ['api.stripe.com', 'files.stripe.com'],
    shieldPatterns: ['stripe_live_key', 'iban'],
    readOnlyTools: ['stripe.balance.get', 'stripe.invoices.list'],
    writeGatedTools: [
      {
        tool: 'stripe.refunds.create',
        approvalCategory: 'spend.approve',
        amountField: '$.amount_usd',
        artifactDir: 'departments/finance/outbox/refunds',
      },
      {
        tool: 'stripe.disputes.submit_evidence',
        approvalCategory: 'spend.approve',
        artifactDir: 'departments/finance/outbox/disputes',
      },
    ],
    forbiddenTools: ['stripe.payouts.create'],
  },
  accessMode: {
    default: 'write-gated',
    option: 'access_mode',
    values: ['read-only', 'write-gated'],
  },
  credentials: [
    {
      name: 'stripe-restricted-key',
      service: 'stripe',
      kind: 'api_key',
      scopes: ['balance:read', 'invoices:read'],
      addCommand:
        'ah credentials add --service stripe --credential stripe-restricted-key --kind api_key',
    },
  ],
  executorCredentials: [
    {
      name: 'stripe-write-key',
      service: 'stripe',
      kind: 'api_key',
      scopes: ['refunds:write'],
      addCommand:
        'ah credentials add --service stripe --credential stripe-write-key --kind api_key',
    },
  ],
};

export const MERCURY_BREX: ConnectorCatalogExtension = {
  name: 'mercury-brex-treasury',
  title: 'Mercury & Brex Treasury Connector',
  version: '1.0.0',
  description: 'Read-only treasury balances.',
  categories: ['saas-connector'],
  source: 'built-in',
  dependsOn: [],
  connectorPolicy: {
    department: 'finance',
    allowedEgressHosts: ['api.mercury.com'],
    shieldPatterns: [],
    readOnlyTools: ['mercury.accounts.list'],
    writeGatedTools: [],
    forbiddenTools: ['*'],
  },
  accessMode: { default: 'read-only', values: ['read-only'] },
};

export const HUBSPOT_CRM: ConnectorCatalogExtension = {
  name: 'hubspot-crm',
  title: 'HubSpot CRM Connector',
  version: '1.0.0',
  description: 'CRM pipeline reads.',
  categories: ['saas-connector'],
  source: 'built-in',
  dependsOn: [],
  connectorPolicy: {
    department: 'marketing',
    allowedEgressHosts: ['api.hubapi.com'],
    shieldPatterns: ['crm_contact_pii'],
    readOnlyTools: ['hubspot.deals.list'],
    writeGatedTools: [
      {
        tool: 'hubspot.contacts.update',
        approvalCategory: 'publication.approve',
        artifactDir: 'departments/marketing/outbox/crm',
      },
    ],
    forbiddenTools: [],
  },
  accessMode: {
    default: 'write-gated',
    option: 'access_mode',
    values: ['read-only', 'write-gated'],
  },
  credentials: [
    {
      name: 'hubspot-oauth',
      service: 'hubspot',
      kind: 'oauth_subscription',
      scopes: ['crm.objects.deals.read'],
      addCommand:
        'ah credentials add --service hubspot --credential hubspot-oauth --kind oauth_subscription --client-id <ID>',
    },
  ],
  executorCredentials: [
    {
      name: 'hubspot-write-oauth',
      service: 'hubspot',
      kind: 'oauth_subscription',
      scopes: ['crm.objects.deals.write'],
      addCommand:
        'ah credentials add --service hubspot --credential hubspot-write-oauth --kind oauth_subscription --client-id <ID>',
    },
  ],
};

export const DOCUSIGN_PANDADOC: ConnectorCatalogExtension = {
  name: 'docusign-pandadoc-legal',
  title: 'DocuSign & PandaDoc Legal Connector',
  version: '1.0.0',
  description: 'Read-only contract intake and clause diffs.',
  categories: ['saas-connector'],
  source: 'built-in',
  dependsOn: [],
  connectorPolicy: {
    department: 'legal',
    allowedEgressHosts: ['api.pandadoc.com', 'account.docusign.com'],
    shieldPatterns: ['contract_signatory_pii'],
    readOnlyTools: ['pandadoc.documents.list', 'legal.clauses.diff'],
    writeGatedTools: [],
    forbiddenTools: ['pandadoc.documents.delete'],
  },
  accessMode: { default: 'read-only', values: ['read-only'] },
  credentials: [
    {
      name: 'docusign-oauth',
      service: 'docusign',
      kind: 'oauth_subscription',
      scopes: ['signature'],
      addCommand:
        'ah credentials add --service docusign --credential docusign-oauth --kind oauth_subscription --client-id <ID>',
    },
    {
      name: 'pandadoc-token',
      service: 'pandadoc',
      kind: 'bearer_token',
      scopes: ['read'],
      addCommand:
        'ah credentials add --service pandadoc --credential pandadoc-token --kind bearer_token',
    },
  ],
};

export const NOTION_KNOWLEDGE: ConnectorCatalogExtension = {
  name: 'notion-knowledge',
  title: 'Notion Knowledge Connector',
  version: '1.0.0',
  description: 'Notion search and a one-way Markdown mirror.',
  categories: ['saas-connector'],
  source: 'built-in',
  dependsOn: [],
  connectorPolicy: {
    department: 'ops',
    allowedEgressHosts: ['api.notion.com'],
    shieldPatterns: [],
    readOnlyTools: ['notion.search'],
    writeGatedTools: [],
    forbiddenTools: [],
  },
  accessMode: { default: 'read-only', values: ['read-only'] },
  credentials: [
    {
      name: 'notion-token',
      service: 'notion',
      kind: 'bearer_token',
      scopes: ['read_content'],
      addCommand:
        'ah credentials add --service notion --credential notion-token --kind bearer_token',
    },
  ],
};

/**
 * QuickBooks under operator option 4: no session credential, one executor
 * sign-in (`qbo-write-oauth`), which the credential status reports with role
 * `executor`.
 */
export const QUICKBOOKS_ACCOUNTING: ConnectorCatalogExtension = {
  name: 'quickbooks-accounting',
  title: 'QuickBooks Accounting Connector',
  version: '1.0.0',
  description: 'QuickBooks reads and journal entries, each run only once approved.',
  categories: ['saas-connector'],
  source: 'built-in',
  dependsOn: [],
  connectorPolicy: {
    department: 'finance',
    allowedEgressHosts: ['quickbooks.api.intuit.com'],
    shieldPatterns: ['tax_id_ein_ssn'],
    readOnlyTools: [],
    writeGatedTools: [
      {
        tool: 'quickbooks.journal_entries.create',
        approvalCategory: 'spend.approve',
        amountField: '$.total_usd',
        artifactDir: 'departments/finance/outbox/journal-entries',
      },
    ],
    forbiddenTools: ['*'],
  },
  accessMode: { default: 'write-gated', values: ['write-gated'] },
  executorCredentials: [
    {
      name: 'qbo-write-oauth',
      service: 'quickbooks',
      kind: 'oauth_subscription',
      scopes: ['com.intuit.quickbooks.accounting'],
      addCommand:
        'ah credentials add --service quickbooks --credential qbo-write-oauth --kind oauth_subscription --client-id <ID>',
    },
  ],
};

/** An installed connector of a department the spec names no group for. */
export const HR_CONNECTOR: ConnectorCatalogExtension = {
  name: 'acme-hris',
  version: '0.1.0',
  description: 'An installed HR connector.',
  categories: ['saas-connector'],
  source: 'installed',
  dependsOn: [],
  connectorPolicy: {
    department: 'hr',
    allowedEgressHosts: ['api.acme-hris.example'],
    shieldPatterns: [],
    readOnlyTools: ['hris.people.list'],
    writeGatedTools: [],
    forbiddenTools: [],
  },
};

export const LEGAL_SUITE: ConnectorCatalogExtension = {
  name: 'legal-suite',
  title: 'Legal & Knowledge Department Connectors',
  version: '1.0.0',
  description: 'Enables the three legal and knowledge connectors together.',
  categories: ['department-preset'],
  source: 'built-in',
  dependsOn: ['docusign-pandadoc-legal', 'google-workspace-docs', 'notion-knowledge'],
};

export const CONNECTORS: ConnectorCatalogResponse = {
  extensions: [
    DOCUSIGN_PANDADOC,
    HR_CONNECTOR,
    HUBSPOT_CRM,
    MERCURY_BREX,
    NOTION_KNOWLEDGE,
    QUICKBOOKS_ACCOUNTING,
    STRIPE_FINANCE,
  ],
  problems: [],
};

export const PRESETS: ConnectorCatalogResponse = {
  extensions: [LEGAL_SUITE],
  problems: [],
};

export const PENDING_REFUND: ConnectorProposal = {
  id: 'prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B',
  extension: 'stripe-finance',
  department: 'finance',
  tool: 'stripe.refunds.create',
  approval_category: 'spend.approve',
  arguments: { amount_usd: 150, charge: 'ch_123', metadata: { reason: 'duplicate' } },
  amount_usd: 150,
  session_id: '01HVZ6K9T1N8S6M3V3Q3F0X5B7',
  artifact_path: 'departments/finance/outbox/refunds/prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6B.md',
  summary: 'Refund $150.00 on charge ch_123',
  supporting_documents: ['departments/finance/inbox/stripe/ch_123.json'],
  created_at: '2026-11-15T09:30:00Z',
  routing: {
    category: 'spend.approve',
    amount_usd: 150,
    chain: ['finance_lead', 'founder_owner'],
    levels: [
      { role: 'finance_lead', people: ['dana'], covering: ['dana'], role_covers: true },
      { role: 'founder_owner', people: ['sam'], covering: ['sam'], role_covers: true },
    ],
    notify_level: 0,
    outcome: 'routed',
  },
  status: 'pending',
  escalations: [],
  execution: { state: 'not_started' },
};

export const EXECUTED_REFUND: ConnectorProposal = {
  ...PENDING_REFUND,
  id: 'prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6C',
  status: 'approved',
  decision: { subject: 'local-owner', person: 'dana', at: '2026-11-15T10:00:00Z', note: 'ok' },
  execution: {
    state: 'executed',
    receipt: {
      outcome: 'effect_performed',
      idempotency_key: 'prop_01JD3Z5Q8R9T0V1W2X3Y4Z5A6C',
      status: 200,
      response: { id: 're_1' },
      at: '2026-11-15T10:00:01Z',
      attempts: 1,
    },
  },
};

/**
 * {@link PENDING_REFUND} as the server answers it after the WebUI rejected it
 * with feedback (operator decision Q: the local owner, proven by the desktop
 * app's GUI token).
 */
export const REJECTED_BY_WEBUI: ConnectorProposal = {
  ...PENDING_REFUND,
  status: 'rejected',
  decision: {
    subject: 'owner',
    at: '2026-11-18T09:00:00Z',
    note: 'Refund the original card instead',
    credential: 'gui_token',
  },
};

/**
 * {@link PENDING_REFUND} as the server answers it after the WebUI approved it
 * from the desktop app (its GUI token) and the connector answered 2xx.
 */
export const APPROVED_BY_WEBUI: ConnectorProposal = {
  ...PENDING_REFUND,
  status: 'approved',
  decision: { subject: 'owner', at: '2026-11-18T09:00:00Z', credential: 'gui_token' },
  execution: {
    state: 'executed',
    receipt: {
      outcome: 'effect_performed',
      idempotency_key: PENDING_REFUND.id,
      status: 200,
      response: { id: 're_2' },
      at: '2026-11-18T09:00:01Z',
      attempts: 1,
    },
  },
};

/**
 * {@link PENDING_REFUND} as the server answers it after the WebUI approved it
 * in a plain browser (operator decision Q: the local owner, proven by the
 * WebUI's session cookie from its own page) and the connector answered 2xx.
 */
export const APPROVED_IN_BROWSER: ConnectorProposal = {
  ...APPROVED_BY_WEBUI,
  decision: { subject: 'owner', at: '2026-11-20T09:00:00Z', credential: 'webui_session' },
};

// =============================================================================
// Credential statuses (`GET /api/v1/extensions/{name}/credential-status`)
// =============================================================================

/** The session's read key and the executor's write key, both sealed and released. */
export const STRIPE_CONNECTED: ExtensionCredentialStatusResponse = {
  name: 'stripe-finance',
  vault: 'readable',
  credentials: [
    {
      name: 'stripe-restricted-key',
      role: 'session',
      kind: 'api_key',
      state: 'sealed',
      service: 'stripe',
      intersectedHosts: ['api.stripe.com'],
    },
    {
      name: 'stripe-write-key',
      role: 'executor',
      kind: 'api_key',
      state: 'sealed',
      service: 'stripe',
      intersectedHosts: ['api.stripe.com'],
    },
  ],
};

/** The session's read key sealed, the executor's write key not: approved writes would fail. */
export const STRIPE_WRITE_KEY_MISSING: ExtensionCredentialStatusResponse = {
  ...STRIPE_CONNECTED,
  credentials: [
    STRIPE_CONNECTED.credentials[0]!,
    { name: 'stripe-write-key', role: 'executor', kind: 'api_key', state: 'missing' },
  ],
};

/**
 * Stripe as a server from before `role` answers it (`specs/REST-Service/API.md`
 * §"Extensions", "Versioning"): no `role`, and only the session credential.
 */
export const STRIPE_FROM_AN_OLDER_SERVER: ExtensionCredentialStatusResponse = {
  name: 'stripe-finance',
  vault: 'readable',
  credentials: [
    {
      name: 'stripe-restricted-key',
      kind: 'api_key',
      state: 'sealed',
      service: 'stripe',
      intersectedHosts: ['api.stripe.com'],
    },
  ],
};

/** A sealed OAuth bundle whose access token expired (2025-11-15T00:00:00Z). */
export const HUBSPOT_EXPIRED: ExtensionCredentialStatusResponse = {
  name: 'hubspot-crm',
  vault: 'readable',
  credentials: [
    {
      name: 'hubspot-oauth',
      role: 'session',
      kind: 'oauth_subscription',
      state: 'sealed',
      service: 'hubspot',
      oauth: { expiresAt: 1763164800, expired: true, refreshTokenStored: true },
      intersectedHosts: ['api.hubapi.com'],
    },
    {
      name: 'hubspot-write-oauth',
      role: 'executor',
      kind: 'oauth_subscription',
      state: 'sealed',
      service: 'hubspot',
      oauth: { expiresAt: 4102444800, expired: false, refreshTokenStored: true },
      intersectedHosts: ['api.hubapi.com'],
    },
  ],
};

/** One credential sealed, the other not in the vault. */
export const DOCUSIGN_NEEDS_SETUP: ExtensionCredentialStatusResponse = {
  name: 'docusign-pandadoc-legal',
  vault: 'readable',
  credentials: [
    {
      name: 'pandadoc-token',
      role: 'session',
      kind: 'bearer_token',
      state: 'sealed',
      service: 'pandadoc',
      intersectedHosts: ['api.pandadoc.com'],
    },
    { name: 'docusign-oauth', role: 'session', kind: 'oauth_subscription', state: 'missing' },
  ],
};

/** The credential status of each fixture connector, by name. */
export const CREDENTIAL_STATUSES: Record<string, ExtensionCredentialStatusResponse> = {
  'stripe-finance': STRIPE_CONNECTED,
  'hubspot-crm': HUBSPOT_EXPIRED,
  'docusign-pandadoc-legal': DOCUSIGN_NEEDS_SETUP,
  'mercury-brex-treasury': { name: 'mercury-brex-treasury', vault: 'readable', credentials: [] },
  // Option 4: the only credential is the executor's, and it is not sealed.
  'quickbooks-accounting': {
    name: 'quickbooks-accounting',
    vault: 'readable',
    credentials: [
      { name: 'qbo-write-oauth', role: 'executor', kind: 'oauth_subscription', state: 'missing' },
    ],
  },
  'notion-knowledge': {
    name: 'notion-knowledge',
    vault: 'locked',
    vaultProblem: 'the vault could not be unlocked: no OS keystore entry',
    credentials: [
      { name: 'notion-token', role: 'session', kind: 'bearer_token', state: 'unknown' },
    ],
  },
};
