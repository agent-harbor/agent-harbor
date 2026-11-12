// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: Apache-2.0
//
// The package's DEFAULT suite: every `tests/t_*.test.ts` except the one TPWI
// M29 C3 row, which needs a real Chromium and the installed
// `/etc/mcl-dev-certs/codetracer.test` leaf.
//
// It is excluded here rather than made to skip itself. A test that skips when a
// precondition is absent reports `ok` and exits 0, which is indistinguishable
// from a pass — so the C3 row FAILS loudly when the certificate is missing, and
// the way to not run it is to not select it. `just js-libs-embed-check` must
// stay runnable on a machine with no browser and no dev certificate; the row
// runs from `just test-tpwi-m29-c3`, through
// `vitest.tpwi-m29-c3.config.ts`.
import { configDefaults, defineConfig } from 'vitest/config';

export default defineConfig({
  test: {
    exclude: [
      ...configDefaults.exclude,
      'tests/t_the_embed_sdk_agrees_with_upstreams_own_manifest_vectors.test.ts',
    ],
  },
});
