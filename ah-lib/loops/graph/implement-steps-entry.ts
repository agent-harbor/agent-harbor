/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The entry point `just generate-shipped-graphs` bundles into
 * `ah-lib/workflows/graphs/implement/implement-steps.mjs`, the step script the
 * shipped implement graphs pin. Kept apart from `./implement-steps.ts` so that
 * importing the steps (from a test, from the generator) runs nothing.
 */

import { main } from './implement-steps.js';

main().catch((err: unknown) => {
  process.stderr.write(`${err instanceof Error ? err.message : String(err)}\n`);
  process.exit(1);
});
