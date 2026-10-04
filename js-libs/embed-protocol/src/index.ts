/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `@agent-harbor/embed-protocol` — the SDK <-> embed `postMessage` protocol for
 * Agent Harbor's bring-your-own-subscription third-party web integration.
 *
 * TPWI M11. See `src/protocol.ts` for the protocol itself and for why this
 * package is public and holds **both** roles rather than living on either side
 * of the open/commercial boundary.
 */

export * from './protocol.js';
export * from './origin-policy.js';
export * from './embed.js';
export * from './sdk.js';
export * from './framed-reauth.js';
// The generated red-team catalog (TPWI M13, discharging M11 residual 2). It is
// exported rather than kept internal because both the browser suite and the
// site-side SDK assert against it, and an artifact only one consumer can read is
// an artifact with one consumer.
export * from './generated/redteam-catalog.js';
// The shared canonicalizing tool-manifest parser (TPWI M14 deliverable 2) and
// the comparison that makes the site-side enforcement layer agree with what
// consent displayed (M13 residual 3). Exported for the same reason the catalog
// is: both parties to the protocol read them, and the site's page is one of the
// parties.
export * from './manifest.js';
export * from './manifest-agreement.js';
// The BYOS browser executor's browser-resident command discipline (TPWI M21).
// In this package for the same reason the protocol is: the receiving side is
// where every drop decision is made, and the site whose page hosts the executor
// has to be able to audit the thing that holds their plaintext credential.
export * from './byos-executor.js';
