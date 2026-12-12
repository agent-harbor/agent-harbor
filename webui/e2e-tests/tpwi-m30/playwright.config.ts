/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Standalone Playwright config for TPWI **M30**'s browser row,
 * `t_a_browser_completes_a_relay_upgrade_against_the_local_lane`.
 *
 * Unlike `tpwi-m22/`, which starts its own in-process RFC 6455 relay, this
 * suite drives the **real** local lane behind the workspace's **real**
 * development TLS edge. Nothing here is served by the test.
 *
 * # Three launch decisions, each with a measurement behind it
 *
 * 1. **`--host-resolver-rules` maps the hostname to `127.0.0.1:8443`,
 *    port included.** The edge's listener is `127.0.0.1:8443`
 *    (`infra/repro.nim`'s `DevEdgeHttpsPort`), and
 *    `relay/admission.rs`'s `REQUIRED_UPGRADE_ORIGIN` is
 *    `EMBED_RELAY_ORIGIN` — `https://embed.agent-harbor.test`, with **no
 *    port** — compared for *exact* equality. A document loaded from
 *    `https://embed.agent-harbor.test:8443/…` would therefore send
 *    `Origin: https://embed.agent-harbor.test:8443` and be refused 403 on
 *    origin grounds, because RFC 6454 serializes the port whenever it is not
 *    the scheme's default. Mapping the port in the resolver instead keeps the
 *    URL — and so the document origin, and so the `Origin` header — on the
 *    default 443, which is the one spelling the constant admits. This is why
 *    the suite does not copy `tpwi-m22`'s `location.host` idiom: that
 *    interpolates the port.
 * 2. **Every proxy variable is stripped from the browser's environment and
 *    `--no-proxy-server` is passed.** Measured in this workspace on
 *    2026-11-27: an ambient `https_proxy` makes a client `CONNECT <host>:<port>`
 *    through the proxy instead of the address the resolver rule names, and the
 *    proxy answers 502 for a `.test` name it cannot reach. The same fix is in
 *    `infra/services/nginx/dev-edge.sh`'s readiness probe (`--noproxy '*'`) and
 *    in `js-libs/embed-protocol`'s M29-C3 browser leg.
 * 3. **No `ignoreHTTPSErrors`, and no `--ignore-certificate-errors`.** The
 *    point of running this over the edge rather than over loopback is that the
 *    chain is verified, so turning verification off would delete the property
 *    the row is about. Chromium has no per-launch trust-anchor API; its anchor
 *    is the host's, and `infra/services/dev-certificates/default.nix`'s
 *    `security.pki.certificateFiles` is what puts the org development root CA
 *    there. The spec asserts the absence of both switches against this file's
 *    own text, so the claim cannot rot into a comment.
 */

import { defineConfig, devices } from '@playwright/test';

/** The edge's listener. One place, cited by the spec's precondition check. */
export const EDGE_HTTPS_PORT = 8443;

/**
 * The three retargeted origins the lane serves, each mapped to the edge's
 * listener including its port.
 *
 * All three, not only the relay one: two of the spec's controls navigate to
 * the canonical and callback origins, and an unmapped hostname fails to
 * resolve (no `.test` name resolves on these hosts, deliberately) rather than
 * failing the assertion the control is making.
 */
const RESOLVER_RULES = [
  'embed.agent-harbor.test',
  'agent-harbor.test',
  'callback.agent-harbor.test',
]
  .map(host => `MAP ${host} 127.0.0.1:${EDGE_HTTPS_PORT}`)
  .join(',');

const chromiumArgs = [
  '--no-sandbox',
  '--disable-setuid-sandbox',
  '--disable-gpu',
  '--disable-dev-shm-usage',
  // Chrome 143+ zygote process fails in NixOS CI — disable it.
  '--no-zygote',
  '--disable-features=VizDisplayCompositor',
  '--no-proxy-server',
  `--host-resolver-rules=${RESOLVER_RULES}`,
  ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
];

/** The ambient environment with every proxy variable removed. */
const browserEnv: Record<string, string> = {};
for (const [name, value] of Object.entries(process.env)) {
  if (value !== undefined && !/proxy/i.test(name)) {
    browserEnv[name] = value;
  }
}
browserEnv['no_proxy'] = '*';
browserEnv['NO_PROXY'] = '*';

const launchOptions = {
  args: chromiumArgs,
  env: browserEnv,
  ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
    ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE }
    : {}),
};

export default defineConfig({
  testDir: '.',
  fullyParallel: false,
  workers: 1,
  forbidOnly: !!process.env.CI,
  retries: 0,
  timeout: 120_000,
  reporter: [['list']],
  use: {
    // A developer's own locale never changes a test's result (specs/Localization.md § Tests).
    locale: 'en-US',
    ...devices['Desktop Chrome'],
    browserName: 'chromium',
    headless: true,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    launchOptions,
  },
  projects: [
    {
      name: 'tpwi-m30-browser',
      testMatch: '**/*.spec.ts',
    },
  ],
});
