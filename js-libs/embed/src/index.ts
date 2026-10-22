/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `@agent-harbor/embed` — the site-facing embed SDK for Agent Harbor's
 * bring-your-own-subscription third-party web integration.
 *
 * TPWI **M13**. The spec's own illustrative import (line 605) is
 * `@agent-harbor/embed`, and this is it.
 *
 * # Why this is a separate, public package
 *
 * The same reason M11 gives for `@agent-harbor/embed-protocol`, sharpened. From
 * the site's perspective the SDK is **AH-authored code running with full access
 * to their page**, and TPWI makes the reduction of that trust to *verification*
 * a production contract rather than an optional mitigation. A site that must
 * pin, review and self-host this bundle has to be able to **read** it; a
 * closed-source enforcement layer is not one a site can audit, and the thing it
 * is enforcing against is an AH-served iframe.
 *
 * What is here:
 *
 * | Module          | TPWI M13 deliverable                                            |
 * | --------------- | --------------------------------------------------------------- |
 * | `state`         | 1 — the typed state machine and the nine-code error taxonomy     |
 * | `restore`       | 2 — grant restore by client class; the reference authorizes none |
 * | `enforcement`   | 6 — the site-side enforcement layer over the tool channel        |
 * | `release`       | 3-5 — the site's own check that its `<script>` tag is pinned     |
 * | `init`          | M27 — initialization refuses when consent and the site part      |
 *
 * What is **not** here, and where it is instead: the reproducible build, the
 * append-only transparency log and the signed release manifest are the
 * publisher's half and live in the commercial platform
 * (`third_party::sdk`), because they are what AH must do rather than what the
 * site must do. The `postMessage` protocol both roles share is
 * `@agent-harbor/embed-protocol`.
 */

export * from './state.js';
export * from './restore.js';
export * from './enforcement.js';
export * from './release.js';
export * from './init.js';

// The TYPE only. `mintConsentAgreement` is deliberately NOT re-exported: the
// witness must be obtainable solely from `initSiteEnforcement`, and the package's
// `exports` map carries only `"."`, so no deep import reaches the minter either.
export type { ConsentAgreement } from './consent-agreement.js';
