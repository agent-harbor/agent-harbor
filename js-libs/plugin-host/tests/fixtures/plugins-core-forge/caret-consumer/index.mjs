// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { runProbe } from '../probe.mjs';

/** @param {any} ctx */
export async function activate(ctx) {
  await runProbe(ctx);
}
