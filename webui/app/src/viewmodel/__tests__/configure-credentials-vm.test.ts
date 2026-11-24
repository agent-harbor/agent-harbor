/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Configure Credentials wizard view-model (Department SaaS Connectors M6,
 * operator decision H). Pure functions over wire catalog and
 * credential-status fixtures, with no stand-ins: the commands in the
 * fixtures are the text `Credential::add_command` produces for the same
 * declarations, which `crates/ah-rest-server/tests/connector_catalog.rs`
 * checks against every real built-in manifest, and
 * `crates/ah-rest-server/src/handlers/connector_catalog.rs`
 * (`declared_credentials_carry_the_shared_add_command`) checks per kind.
 * The view-model passes the command through unchanged, which the
 * "per kind and service" case below asserts.
 */

import { describe, expect, it } from 'vitest';
import type { ConnectorDeclaredCredentialNode } from '@agent-harbor/rest-client';
import {
  configureCredentialsModel,
  credentialStatus,
  routeText,
  sealingRoute,
  statusLabel,
} from '../configure-credentials-vm';
import { connectorCard } from '../department-connectors-vm';
import { credentialHealth } from '../connector-credential-health-vm';
import {
  CREDENTIAL_STATUSES,
  DOCUSIGN_NEEDS_SETUP,
  DOCUSIGN_PANDADOC,
  HUBSPOT_CRM,
  HUBSPOT_EXPIRED,
  MERCURY_BREX,
  NOTION_KNOWLEDGE,
  QUICKBOOKS_ACCOUNTING,
  STRIPE_CONNECTED,
  STRIPE_FINANCE,
  STRIPE_FROM_AN_OLDER_SERVER,
  STRIPE_WRITE_KEY_MISSING,
} from '~/test/fixtures/department-connectors';

/** The model of a fixture connector with the health its fixture status yields. */
function modelOf(entry: Parameters<typeof connectorCard>[0]) {
  return configureCredentialsModel(
    connectorCard(entry)!,
    credentialHealth(CREDENTIAL_STATUSES[entry.name]!),
  );
}

describe('configureCredentialsModel', () => {
  it('gives each declared credential the catalog command, per kind and service', () => {
    const declared: Array<[Parameters<typeof connectorCard>[0], string, string]> = [
      [
        STRIPE_FINANCE,
        'stripe-restricted-key',
        'ah credentials add --service stripe --credential stripe-restricted-key --kind api_key',
      ],
      [
        HUBSPOT_CRM,
        'hubspot-oauth',
        'ah credentials add --service hubspot --credential hubspot-oauth --kind oauth_subscription --client-id <ID>',
      ],
      [
        DOCUSIGN_PANDADOC,
        'pandadoc-token',
        'ah credentials add --service pandadoc --credential pandadoc-token --kind bearer_token',
      ],
    ];
    for (const [entry, name, command] of declared) {
      const step = modelOf(entry).steps.find(s => s.name === name)!;
      expect(step.addCommand).toBe(command);
      // The service is the declared one (decision H), never the Extension's name.
      expect(step.addCommand).toContain(`--service ${step.service} `);
      expect(step.addCommand).not.toContain(`--service ${entry.name}`);
    }
  });

  it('takes an OAuth credential through the sign-in and a static one through a prompt', () => {
    expect(sealingRoute('oauth_subscription')).toBe('oauth-sign-in');
    expect(sealingRoute('api_key')).toBe('prompted-secret');
    expect(sealingRoute('bearer_token')).toBe('prompted-secret');

    const hubspot = modelOf(HUBSPOT_CRM).steps[0]!;
    expect(hubspot.route).toBe('oauth-sign-in');
    expect(hubspot.routeText).toContain('replace <ID> with the client id');
    // The client-id question (issues/2026-11-19-…) is stated, not decided:
    // a service with no sign-in profile takes a pasted token.
    expect(hubspot.routeText).toContain('otherwise it prompts for a token');

    const stripe = modelOf(STRIPE_FINANCE).steps[0]!;
    expect(stripe.route).toBe('prompted-secret');
    expect(stripe.routeText).toContain('prompts in the terminal for the API key');
    expect(routeText('bearer_token')).toContain('for the token');
    for (const text of [stripe.routeText, routeText('bearer_token')]) {
      expect(text).toContain('Never paste the secret into this page');
    }
  });

  it('lists executor credentials after the session ones, labelled executor-only, with their state', () => {
    const model = modelOf(STRIPE_FINANCE);
    expect(model.steps.map(s => [s.index, s.role, s.name])).toEqual([
      [1, 'session', 'stripe-restricted-key'],
      [2, 'executor', 'stripe-write-key'],
    ]);
    const executor = model.steps[1]!;
    expect(executor.roleText).toContain('Executor-only, write-scoped');
    expect(executor.roleText).toContain('never an agent session');
    expect(executor.roleText).not.toContain('does not report');
    expect(executor.status).toMatchObject({
      kind: 'reported',
      state: 'sealed',
      ready: true,
      intersectedHosts: ['api.stripe.com'],
    });
    expect(statusLabel(executor.status)).toBe('ready');
    expect(executor.scopes).toEqual(['refunds:write']);
    expect(executor.addCommand).toBe(
      'ah credentials add --service stripe --credential stripe-write-key --kind api_key',
    );
    expect(model.summary).toBe(
      '1 of 1 session credential ready; 1 of 1 executor credential ready.',
    );
  });

  it('shows a missing executor credential as not sealed', () => {
    const model = configureCredentialsModel(
      connectorCard(STRIPE_FINANCE)!,
      credentialHealth(STRIPE_WRITE_KEY_MISSING),
    );
    const executor = model.steps[1]!;
    expect(executor.status).toMatchObject({ kind: 'reported', state: 'missing', ready: false });
    expect(statusLabel(executor.status)).toBe('not sealed in the vault');
    expect(model.summary).toBe(
      '1 of 1 session credential ready; 0 of 1 executor credential ready.',
    );
  });

  it('matches a step by name and role', () => {
    const health = credentialHealth(STRIPE_CONNECTED);
    expect(credentialStatus('stripe-write-key', 'executor', health).kind).toBe('reported');
    // The executor's credential is not a session credential of the same name.
    expect(credentialStatus('stripe-write-key', 'session', health)).toEqual({
      kind: 'not-in-status',
    });
  });

  it('says a server from before `role` does not report the executor credentials', () => {
    const model = configureCredentialsModel(
      connectorCard(STRIPE_FINANCE)!,
      credentialHealth(STRIPE_FROM_AN_OLDER_SERVER),
    );
    // The entry without a role is the session credential's.
    expect(model.steps[0]!.status).toMatchObject({ kind: 'reported', ready: true });
    expect(model.steps[1]!.status).toEqual({ kind: 'not-reported' });
    expect(statusLabel(model.steps[1]!.status)).toBe('status not reported by this server');
    expect(model.summary).toBe(
      '1 of 1 session credential ready; 1 executor credential (status not reported by this server).',
    );
    // QuickBooks against such a server: an empty answer, still a step to take.
    const empty = configureCredentialsModel(
      connectorCard(QUICKBOOKS_ACCOUNTING)!,
      credentialHealth({ name: 'quickbooks-accounting', vault: 'readable', credentials: [] }),
    );
    expect(empty.nothingToSetUp).toBe(false);
    expect(empty.steps[0]!.status).toEqual({ kind: 'not-reported' });
  });

  it('never says there is nothing to set up for a connector with only an executor credential', () => {
    // QuickBooks, operator option 4: the status lists only the executor's sign-in.
    const health = credentialHealth(CREDENTIAL_STATUSES['quickbooks-accounting']!);
    expect(health.kind === 'badge' && health.badge).toBe('Needs Setup');
    const model = configureCredentialsModel(connectorCard(QUICKBOOKS_ACCOUNTING)!, health);
    expect(model.nothingToSetUp).toBe(false);
    expect(model.sessionCount).toBe(0);
    expect(model.executorCount).toBe(1);
    expect(model.steps).toHaveLength(1);
    const step = model.steps[0]!;
    expect(step).toMatchObject({
      index: 1,
      role: 'executor',
      name: 'qbo-write-oauth',
      service: 'quickbooks',
      route: 'oauth-sign-in',
      status: { kind: 'reported', state: 'missing', ready: false },
      addCommand:
        'ah credentials add --service quickbooks --credential qbo-write-oauth --kind oauth_subscription --client-id <ID>',
    });
    expect(statusLabel(step.status)).toBe('not sealed in the vault');
    expect(model.summary).toBe('no session credentials; 0 of 1 executor credential ready.');
    expect(model.summary).not.toContain('nothing to set up');
  });

  it('says there is nothing to set up only when no credential of either role is declared', () => {
    const model = modelOf(MERCURY_BREX);
    expect(model.nothingToSetUp).toBe(true);
    expect(model.steps).toEqual([]);
    expect(model.summary).toBe(
      'This connector declares no credentials: there is nothing to set up.',
    );
  });

  it('reports each session credential from the badge’s answer', () => {
    const docusign = modelOf(DOCUSIGN_PANDADOC);
    expect(docusign.steps.map(s => [s.name, s.status.kind, statusLabel(s.status)])).toEqual([
      ['docusign-oauth', 'reported', 'not sealed in the vault'],
      ['pandadoc-token', 'reported', 'ready'],
    ]);
    expect(docusign.summary).toBe('1 of 2 session credentials ready.');

    const hubspot = modelOf(HUBSPOT_CRM).steps[0]!;
    expect(hubspot.status).toMatchObject({
      kind: 'reported',
      state: 'sealed',
      ready: false,
      problem: 'the access token has expired',
      expiresAt: '2025-11-15T00:00:00.000Z',
      intersectedHosts: ['api.hubapi.com'],
    });

    const stripe = modelOf(STRIPE_FINANCE).steps[0]!;
    expect(stripe.status).toMatchObject({ kind: 'reported', ready: true });
    expect(statusLabel(stripe.status)).toBe('ready');
    expect(STRIPE_CONNECTED.credentials[0]!.name).toBe(stripe.name);
    expect(DOCUSIGN_NEEDS_SETUP.credentials).toHaveLength(2);
    expect(HUBSPOT_EXPIRED.credentials[0]!.name).toBe(hubspot.name);
  });

  it('shows why the status is unavailable and while it is still checking', () => {
    const notion = modelOf(NOTION_KNOWLEDGE);
    expect(notion.steps[0]!.status).toEqual({
      kind: 'unavailable',
      reason:
        'The server cannot unlock its vault: the vault could not be unlocked: no OS keystore entry',
    });
    expect(notion.summary).toBe('1 session credential: status unavailable.');

    const checking = configureCredentialsModel(connectorCard(STRIPE_FINANCE)!, undefined);
    expect(checking.steps[0]!.status).toEqual({ kind: 'checking' });
    expect(checking.summary).toBe(
      '1 session credential: checking; 1 executor credential: checking.',
    );
    expect(
      configureCredentialsModel(connectorCard(STRIPE_FINANCE)!, { kind: 'loading' }).steps[0]!
        .status.kind,
    ).toBe('checking');
  });

  it('flags a session credential the status answer does not list', () => {
    expect(credentialStatus('stripe-restricted-key', 'session', { kind: 'none-declared' })).toEqual(
      {
        kind: 'not-in-status',
      },
    );
    expect(credentialStatus('other', 'session', credentialHealth(STRIPE_CONNECTED))).toEqual({
      kind: 'not-in-status',
    });
  });

  it('carries no secret: every string comes from the manifest or fixed prose', () => {
    const extra: ConnectorDeclaredCredentialNode = {
      name: 'n',
      service: 's',
      kind: 'api_key',
      scopes: [],
      addCommand: 'ah credentials add --service s --credential n --kind api_key',
    };
    const model = configureCredentialsModel(
      { name: 'c', title: 'C', credentials: [extra], executorCredentials: [] },
      undefined,
    );
    expect(Object.keys(model.steps[0]!).sort()).toEqual(
      [
        'addCommand',
        'index',
        'kind',
        'name',
        'role',
        'roleText',
        'route',
        'routeText',
        'scopes',
        'service',
        'status',
      ].sort(),
    );
  });
});
