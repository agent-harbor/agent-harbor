/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Test configuration: the library build's own Vite config (Solid compiled
 * with `ssr: true`, so components render to strings in the node environment)
 * plus source aliases.
 *
 * The aliases make every import of this package and of the REST contract
 * mirror resolve to source. Tests that drive another surface's real
 * rendering code (the WebUI's feedback component, the editor's banner, the
 * tray's menu -- see viewmodel/mockup-disclaimer-vm.test.ts) import modules
 * that reach this package through its published name; without the alias they
 * would load a previously built `dist/` and test stale code beside the
 * source the test itself imports.
 */

import { fileURLToPath } from 'node:url';
import { defineConfig, mergeConfig } from 'vitest/config';

import viteConfig from './vite.config';

const sourceRoot = fileURLToPath(new URL('./src', import.meta.url));
const restClientSource = fileURLToPath(
  new URL('../../js-libs/rest-client/src/index.ts', import.meta.url),
);

export default mergeConfig(
  viteConfig,
  defineConfig({
    test: {
      alias: [
        { find: /^@agent-harbor\/webui-shared\/(.*)$/, replacement: `${sourceRoot}/$1` },
        { find: /^@agent-harbor\/rest-client$/, replacement: restClientSource },
      ],
    },
  }),
);
