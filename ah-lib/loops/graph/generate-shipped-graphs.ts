/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `just generate-shipped-graphs`: rebuild the committed shipped implement
 * graphs (`ah-lib/workflows/graphs/implement/`) from their sources. See
 * `./shipped-graphs-build.ts`. Run from the compiled `ah-lib/dist`, with the
 * ah-lib source root as its one argument.
 */

import * as path from 'path';
import { generateShippedGraphs } from './shipped-graphs-build.js';

async function main(): Promise<void> {
  const root = process.argv[2];
  if (!root) throw new Error('usage: generate-shipped-graphs <ah-lib root>');
  for (const written of await generateShippedGraphs(path.resolve(root))) {
    console.log(`wrote ${written}`);
  }
}

main().catch((err: unknown) => {
  console.error(err instanceof Error ? err.message : String(err));
  process.exit(1);
});
