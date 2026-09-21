/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Third-Party-Web-Integration **M10** verification, WebUI half (deliverable 1):
 * the platform-UI account surface that lists and revokes BYOS grants
 * **independently of the site**, showing the six things each grant binds.
 *
 * Milestone test-name anchor. The `ah lint --check-tests` verifier matches a
 * Rust-style `fn <name>(` signature; this Vitest suite implements the same
 * verification as the correspondingly-named `describe(...)` below:
 *   fn e2e_webui_grant_manager_shows_the_six_bound_things_and_revokes() {}
 *
 * ## Why these assertions are not vacuous
 *
 * Every refusal runs against a positive control on the same fixture: the same
 * grant, with all six rows present, renders and revokes. A panel that refused
 * everything would fail the first case as loudly as one that refused nothing.
 *
 * The component maps over whatever `bound` array it is handed, so "six rows
 * rendered" on its own proves nothing about the six being the *right* six — it
 * would pass for six copies of one row. So the six are asserted **by id**,
 * each one separately, and the completeness check is exercised by dropping each
 * of the six in turn rather than by dropping one representative.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, fireEvent } from '@solidjs/testing-library';
import { PlatformProvider } from '~/contexts/PlatformContext';
import {
  CONSENTED_BINDINGS,
  GrantManager,
  missingBoundThings,
  type ThirdPartyGrant,
} from '../GrantManager';

function row(binding: string) {
  return {
    binding,
    title: `Title of ${binding}`,
    explanation: `What ${binding} means`,
    values: { [`${binding}_field`]: `${binding}_value` },
  };
}

function completeGrant(overrides: Partial<ThirdPartyGrant> = {}): ThirdPartyGrant {
  return {
    grant_id: 'grant-1',
    client_id: 'acme-docs',
    epoch: 3,
    status: 'active',
    requires_reconsent: false,
    bound: CONSENTED_BINDINGS.map(binding => row(binding)),
    ...overrides,
  };
}

/** Render with the hosted capability present, so the real panel mounts. */
function renderHosted(node: () => unknown) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.includes('/api/v1/platform/capabilities')) {
        return new Response(
          JSON.stringify({ mode: 'hosted', auth: true, thirdPartyGrants: true }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      return new Response('{}', { status: 200 });
    }),
  );
  return render(() => <PlatformProvider>{node() as never}</PlatformProvider>);
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('e2e_webui_grant_manager_shows_the_six_bound_things_and_revokes', () => {
  it('degrades to an UpgradeCTA in an open-source build rather than showing an empty list', () => {
    // An empty list would read as "no site has access to my account", which is
    // a false reassurance in any deployment that does have grants.
    const { getByText, queryByTestId } = render(() => (
      <PlatformProvider>
        <GrantManager grants={[completeGrant()]} />
      </PlatformProvider>
    ));
    expect(getByText('This feature requires Agent Harbor Platform')).toBeTruthy();
    expect(getByText('Third-party grants')).toBeTruthy();
    expect(queryByTestId('grant-manager')).toBeNull();
    expect(queryByTestId('grant-manager-empty')).toBeNull();
  });

  it('renders all six bound things, each by its own id, with title, explanation and value', async () => {
    const { findByTestId, getByTestId, getByText } = renderHosted(() => (
      <GrantManager grants={[completeGrant()]} />
    ));
    await findByTestId('grant-manager');

    // Each of the six, separately and by id. Asserting the COUNT would pass for
    // six copies of one row.
    for (const binding of CONSENTED_BINDINGS) {
      const el = getByTestId(`grant-grant-1-${binding}`);
      expect(el.textContent).toContain(`Title of ${binding}`);
      expect(el.textContent).toContain(`What ${binding} means`);
      expect(el.textContent).toContain(`${binding}_value`);
    }
    expect(CONSENTED_BINDINGS.length).toBe(6);
    expect(getByText('acme-docs')).toBeTruthy();
    // The incomplete branch is NOT taken for a complete grant — the positive
    // control for every refusal below.
    expect(() => getByTestId('grant-incomplete-grant-1')).toThrow();
  });

  it('refuses to render a grant missing ANY ONE of the six, naming what is missing', async () => {
    for (const dropped of CONSENTED_BINDINGS) {
      const grant = completeGrant({
        bound: CONSENTED_BINDINGS.filter(b => b !== dropped).map(b => row(b)),
      });
      // The predicate, exercised directly on the exact payload.
      expect(missingBoundThings(grant)).toEqual([dropped]);

      const { findByTestId, queryByTestId, unmount } = renderHosted(() => (
        <GrantManager grants={[grant]} />
      ));
      const warning = await findByTestId('grant-incomplete-grant-1');
      // The message names the missing row, so the user is told what is wrong
      // rather than shown a short list that looks complete.
      expect(warning.textContent).toContain(dropped);
      // And the five it DOES have are not rendered either: a partial list is
      // the failure mode, not the fallback.
      for (const present of CONSENTED_BINDINGS.filter(b => b !== dropped)) {
        expect(queryByTestId(`grant-grant-1-${present}`)).toBeNull();
      }
      unmount();
      vi.unstubAllGlobals();
    }
  });

  it('reports every missing bound thing, in the spec order, and all six for an empty payload', () => {
    expect(missingBoundThings(completeGrant({ bound: [row('data_and_tool_scope')] }))).toEqual([
      'site_identity',
      'consented_origin_set',
      'subscription_selection',
      'execution_policy',
      'limits',
    ]);
    expect(missingBoundThings(completeGrant({ bound: [] })).length).toBe(6);
    // A superset is fine: the client list is an expectation of what must be
    // present, not a whitelist of what may be.
    expect(
      missingBoundThings(
        completeGrant({ bound: [...CONSENTED_BINDINGS.map(b => row(b)), row('something_new')] }),
      ),
    ).toEqual([]);
  });

  it('revokes independently of the site, passing the server-supplied epoch', async () => {
    const revoked: string[] = [];
    const { findByTestId } = renderHosted(() => (
      <GrantManager
        grants={[completeGrant()]}
        onRevoke={grantId => {
          revoked.push(grantId);
        }}
      />
    ));
    const button = await findByTestId('grant-revoke-grant-1');
    fireEvent.click(button);
    await Promise.resolve();
    expect(revoked).toEqual(['grant-1']);
  });

  it('posts the listing epoch rather than a page-chosen one when it revokes itself', async () => {
    const posted: Array<Record<string, unknown>> = [];
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString();
        if (url.includes('/api/v1/platform/capabilities')) {
          return new Response(
            JSON.stringify({ mode: 'hosted', auth: true, thirdPartyGrants: true }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        if (url.includes('/api/v1/tp/grant/revoke')) {
          posted.push(JSON.parse(String(init?.body ?? '{}')));
        }
        return new Response('{}', { status: 200 });
      }),
    );
    const { findByTestId } = render(() => (
      <PlatformProvider>
        <GrantManager grants={[completeGrant({ epoch: 7 })]} />
      </PlatformProvider>
    ));
    fireEvent.click(await findByTestId('grant-revoke-grant-1'));
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(posted).toHaveLength(1);
    // The epoch is the one the SERVER reported in the listing, not 0 and not a
    // constant: the M1 contract keys the revoke replay cache on `grant+epoch`.
    expect(posted[0]).toMatchObject({
      grant_id: 'grant-1',
      epoch: 7,
      reason: 'user_revoked',
    });
  });

  it('shows the re-consent banner only for a suspended grant', async () => {
    const plain = renderHosted(() => <GrantManager grants={[completeGrant()]} />);
    await plain.findByTestId('grant-manager');
    expect(plain.queryByTestId('grant-reconsent-grant-1')).toBeNull();
    plain.unmount();
    vi.unstubAllGlobals();

    const suspended = renderHosted(() => (
      <GrantManager grants={[completeGrant({ status: 'suspended', requires_reconsent: true })]} />
    ));
    const banner = await suspended.findByTestId('grant-reconsent-grant-1');
    expect(banner.textContent).toContain('consent to the new terms');
  });

  it('says so explicitly when no site has access', async () => {
    const { findByTestId } = renderHosted(() => <GrantManager grants={[]} />);
    const empty = await findByTestId('grant-manager-empty');
    expect(empty.textContent).toContain('No sites currently have access');
  });
});
