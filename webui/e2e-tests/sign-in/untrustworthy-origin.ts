/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A name for the test hub that is not a potentially trustworthy origin, so
 * the browser treats `http://hub.test:<port>` as it treats the LAN hub's
 * `http://<name>:39030`: it sends no Fetch Metadata headers
 * (<https://w3c.github.io/webappsec-secure-contexts/#is-origin-trustworthy>).
 * `127.0.0.1` and `localhost` are trustworthy and would hide that. Chromium
 * resolves the name to the loopback hub through `--host-resolver-rules`
 * (`./playwright.config.ts`).
 */
export const UNTRUSTWORTHY_HUB_NAME = 'hub.test';
