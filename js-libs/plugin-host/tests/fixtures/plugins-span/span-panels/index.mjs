// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * span-panels — a test plugin for the panel placement hint `span`
 * (PF-AREQ1). Its manifest and its `registerPanel` calls declare, per panel:
 *
 * - `manifest-row`: `"row"` in the manifest only;
 * - `registered-row`: `"row"` at registration only;
 * - `unknown-string`: `"column"` in the manifest and `2` at registration;
 * - `unknown-number`: `2` in the manifest, nothing at registration;
 * - `none`: nothing anywhere.
 *
 * Each panel pushes two web frames, so a test can check that the hint is on
 * every frame and not only the first.
 */

const REGISTERED_SPAN = {
  'manifest-row': undefined,
  'registered-row': 'row',
  'unknown-string': 2,
  'unknown-number': undefined,
  none: undefined,
};

export function activate(ctx) {
  for (const [id, span] of Object.entries(REGISTERED_SPAN)) {
    const contributionId = ctx.registerPanel({ id, ...(span === undefined ? {} : { span }) });
    for (const n of [1, 2]) {
      ctx.pushWebFrame(contributionId, `<div class="${id}">frame ${n}</div>`, 'outer');
    }
  }
}
