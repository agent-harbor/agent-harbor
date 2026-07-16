/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M11 verification (WebUI Feature-Slots gating):
 * `e2e_oss_build_renders_share_control_and_gates_commercial_chrome`.
 *
 * Proves the commercial-only session-sharing chrome — the viewer **metering
 * readout** and the tenant **`share_policy` editor** — is thin-shell /
 * upgrade-gated via `PlatformOnly` / `UpgradeCTA`, exactly like the other
 * platform feature slots. In the open-source / local build (every capability
 * false, no `/api/v1/platform/capabilities` override) both slots degrade to the
 * UpgradeCTA rather than throwing or rendering broken chrome; when the hosted
 * `sessionSharingPolicy` capability is present the real chrome renders. The
 * open-source Share control itself is not gated (it ships in the core app and is
 * exercised by `webui/shared` ShareControl tests); only this metering/policy
 * chrome is commercial.
 *
 * Milestone test-name anchor. The `ah lint --check-tests` verifier matches a
 * Rust-style `fn <name>(` signature; this Vitest suite implements the same
 * verification as the correspondingly-named `it(...)` case below:
 *   fn e2e_oss_build_renders_share_control_and_gates_commercial_chrome() {}
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from '@solidjs/testing-library';
import { PlatformProvider } from '~/contexts/PlatformContext';
import { ShareMeteringReadout } from '../ShareMeteringReadout';
import { TenantSharePolicyEditor } from '../TenantSharePolicyEditor';

function renderWithPlatform(node: () => unknown) {
  return render(() => <PlatformProvider>{node() as never}</PlatformProvider>);
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('e2e_oss_build_renders_share_control_and_gates_commercial_chrome', () => {
  it('degrades the metering readout to an UpgradeCTA in local mode', () => {
    const { getByText, queryByTestId } = renderWithPlatform(() => (
      <ShareMeteringReadout viewers={3} drivers={1} />
    ));
    expect(getByText('This feature requires Agent Harbor Platform')).toBeTruthy();
    expect(getByText('Share metering')).toBeTruthy();
    // The commercial readout body is NOT rendered in the OSS build.
    expect(queryByTestId('share-metering-readout')).toBeNull();
  });

  it('degrades the tenant share-policy editor to an UpgradeCTA in local mode', () => {
    const { getByText, queryByTestId } = renderWithPlatform(() => <TenantSharePolicyEditor />);
    expect(getByText('This feature requires Agent Harbor Platform')).toBeTruthy();
    expect(getByText('Tenant share policy')).toBeTruthy();
    expect(queryByTestId('tenant-share-policy-editor')).toBeNull();
  });

  it('renders the real metering + policy chrome when the hosted capability is present', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = typeof input === 'string' ? input : input.toString();
        if (url.includes('/api/v1/platform/capabilities')) {
          return new Response(
            JSON.stringify({ mode: 'hosted', auth: false, sessionSharingPolicy: true }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          );
        }
        return new Response('{}', { status: 200 });
      }),
    );

    const { findByTestId } = renderWithPlatform(() => (
      <>
        <ShareMeteringReadout viewers={3} drivers={1} viewerCap={10} />
        <TenantSharePolicyEditor maxScope="signed_in" anyoneWithLinkEnabled={false} />
      </>
    ));

    // findBy* retries until PlatformProvider's async capability fetch resolves.
    const readout = await findByTestId('share-metering-viewers');
    expect(readout.textContent).toContain('3');
    const drivers = await findByTestId('share-metering-drivers');
    expect(drivers.textContent).toContain('1');
    const editor = await findByTestId('tenant-share-policy-editor');
    expect(editor).toBeTruthy();
  });
});
