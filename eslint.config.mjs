import { defineConfig, globalIgnores } from 'eslint/config';
import { fileURLToPath } from 'node:url';
import js from '@eslint/js';
import globals from 'globals';
import tseslint from 'typescript-eslint';
import solid from 'eslint-plugin-solid/configs/typescript';
import storybook from 'eslint-plugin-storybook';
import { createTypeScriptImportResolver } from 'eslint-import-resolver-typescript';
import { flatConfigs as importConfigs } from 'eslint-plugin-import-x';

import { l10nEslintPlugin } from './webui/shared/src/l10n/tooling/eslint-literal-strings.mjs';

export default defineConfig(
  globalIgnores([
    // Transpiled third-party artifacts extracted from the AntiGravity IDE
    // bundle while researching its session-file format (see
    // docs/research/AntiGravity-Session-File-Format.md). They landed in the
    // repo ROOT by accident in 779fb0c1b and are machine-generated, so they
    // are neither ours to lint nor part of any tsconfig project.
    'extract_files.js',
    // Site-pack scripts (`[[site_packs.scripts]]` of an Extension,
    // specs/Extensions.md "The [[site_packs]] piece") are not modules: the
    // browser host runs each as the body of an async function, so they use
    // top-level `await` and `return`, which no ESLint source type accepts
    // together. They are exercised by the site-pack e2e tests
    // (crates/ah-cli/tests/browser_bundled_site_packs.rs).
    'ah-lib/extensions/*/scripts/**',
    'languageServer.js',
    'main.js',
    'paths.js',
    'read_asar_header.js',
    '**/out',
    '**/build',
    '**/*.md',
    '**/.vinxi',
    '**/.output',
    '**/.next',
    '.tmp/**',
    '.yarn/**',
    '.pnp.cjs',
    '.pnp.loader.mjs',
    '.prettierrc.cjs',
    'vendor',
    '.obsidian',
    'electron-app/node_modules/**',
    'electron-app/dist/**',
    'webui/canvas-replay/dist/**',
    'electron-app/dist-electron/**',
    'electron-app/release/**',
    'electron-app/resources/webui-static/**',
    'electron-app/test-results/**',
    'fixtures',
  ]),
  {
    files: ['**/*.{js,mjs,cjs,ts,mts,cts,jsx,tsx}'],
    languageOptions: {
      globals: { ...globals.browser, ...globals.node },
      parserOptions: {
        // Suppress noisy multi-project warnings when multiple tsconfig files are present.
        projectService: {
          noWarnOnMultipleProjects: true,
          defaultProject: 'tsconfig.eslint.json',
          // The scripts/ directory contains ~40 TypeScript utility scripts that are
          // not part of any project's tsconfig.json. We need to allow them to fall
          // through to the default project for linting.
          // See: https://typescript-eslint.io/troubleshooting/typed-linting#allowdefaultproject-glob-too-wide
          maximumDefaultProjectFileMatchCount_THIS_WILL_SLOW_DOWN_LINTING: 200,
          // Allow root-level config files, dist outputs, and utility scripts.
          // webui/app test files (*.test.ts, __tests__/*) are covered by
          // tsconfig.test.json via project references in webui/app/tsconfig.json.
          // See: https://typescript-eslint.io/blog/project-service/
          allowDefaultProject: [
            'eslint.config.mjs',
            'packages/*/tests/*.ts',
            'packages/*/vitest.config.ts',
            'ah-lib/tests/*.ts',
            'ah-lib/vitest.config.ts',
            'js-libs/*/tests/*.ts',
            'js-libs/*/vitest.config.ts',
            // A package may carry a second, named vitest configuration for a
            // suite its default run must not select -- `embed-protocol`'s
            // `vitest.tpwi-m29-c3.config.ts` selects the one TPWI M29 C3 row,
            // which needs a browser and the installed dev certificate.
            'js-libs/*/vitest.*.config.ts',
            'js-libs/*/dist/*.{js,ts,tsx,jsx,cjs,mjs,d.ts}',
            'packages/*/dist/*.{js,ts,tsx,jsx,cjs,mjs,d.ts}',
            'webui/app/.storybook/*.{js,jsx,ts,tsx}',
            'webui/shared/vite.config.ts',
            'webui/shared/vitest.config.ts',
            'webui/shared/src/__tests__/*.ts',
            'webui/canvas-replay/vite.config.ts',
            'webui/canvas-replay/vite.static.config.ts',
            'webui/canvas-replay/vitest.config.ts',
            'webui/canvas-replay/src/__tests__/*.{ts,tsx}',
            'webui/shared/src/lib/*.test.ts',
            'webui/shared/src/l10n/*.test.ts',
            'webui/shared/src/l10n/tooling/*.test.ts',
            // The literal-string rule is plain JavaScript so this file can load it.
            'webui/shared/src/l10n/tooling/*.mjs',
            'webui/shared/src/viewmodel/*.test.ts',
            'apps/*/.storybook/*.{js,jsx,ts,tsx}',
            // PostCSS configs sit outside every tsconfig `include`, so without
            // this `just website-lint` fails on the config file itself before it
            // ever reaches the site sources.
            'apps/*/postcss.config.mjs',
            // The custom-form helper the REST server serves as it stands
            // (assets/feedback-kit/, specs/Agent-Feedback.md § The feedback kit).
            'assets/feedback-kit/*.js',
            'assets/ui-kit/*.js',
            // The chart module's types (ah-chart.d.ts), for its TypeScript callers.
            'assets/ui-kit/*.d.ts',
            'scripts/*.ts',
            'scripts/extractors/*.ts',
            'scripts/cloud-agents/*.ts',
            'crates/*/test-harness/*.ts',
            'crates/ah-cli/src/browser_local_runtime.js',
            'crates/ah-cli/src/browser_playwright_runtime.js',
            'crates/ah-cli/src/browser_usage_runtime.js',
            'crates/ah-cli/src/browser_real_sites_flow.js',
            // A workload a Rust test feeds to node inside a seccomp sandbox, so
            // it belongs to no tsconfig and the project service refused to
            // parse it at all: `0:0 Parsing error: ... was not found by the
            // project service`. Same situation as the three browser runtimes
            // above, and the same remedy.
            //
            // Not solved by widening the `fixtures` ignore, which is the other
            // thing that looks like it should work: that entry is a bare name,
            // so it matches the directory and not its contents, and the 82
            // lintable files under a `fixtures/` directory are linted today.
            // Making it `**/fixtures/**` would drop all 82 out of linting to
            // fix one parse error.
            'crates/*/tests/fixtures/*.js',
            // The reference plugins plugin-host ships (hello-panel,
            // promotion-monitor) are plain ESM loaded by a worker with no build
            // step, so no tsconfig includes them: same parse error, same remedy.
            'js-libs/plugin-host/plugins/*/*.mjs',
            // Recorded agent hook registrations: the capture plugins OpenCode
            // and Amp loaded (from their own config dirs, with no build step)
            // while their native hook payloads were recorded. They belong to
            // no tsconfig: same parse error, same remedy.
            'crates/ah-agents/tests/fixtures/agent-hooks/*/*/registration.plugin.ts',
          ],
        },
      },
    },
  },
  {
    files: ['webui/e2e-tests/**/*.{ts,tsx}'],
    languageOptions: {
      parserOptions: {
        projectService: {
          noWarnOnMultipleProjects: true,
          defaultProject: 'webui/e2e-tests/tsconfig.json',
        },
      },
    },
  },
  {
    files: ['electron-app/**/*.{js,mjs,cjs,ts,mts,cts,jsx,tsx}'],
    languageOptions: {
      parserOptions: {
        projectService: false,
        project: ['./electron-app/tsconfig.eslint.json'],
        tsconfigRootDir: fileURLToPath(new URL('.', import.meta.url)),
      },
    },
    rules: {
      // Keep at least one type-information-dependent rule active so a broken
      // Electron TypeScript project cannot silently degrade lint to syntax only.
      '@typescript-eslint/no-for-in-array': 'error',
    },
  },
  js.configs.recommended,
  tseslint.configs.strict,
  importConfigs.recommended,
  importConfigs.typescript,
  ...storybook.configs['flat/recommended'],

  {
    ...solid,
    settings: {
      'import-x/resolver-next': [
        createTypeScriptImportResolver({
          alwaysTryTypes: true,
          noWarnOnMultipleProjects: true,
          // Workspace package manifests intentionally publish generated
          // `dist` entry points, but a clean checkout has no ignored build
          // output yet. Keep lint strict without making it depend on a prior
          // build by falling back to the corresponding source entry points.
          fallback: {
            '@agent-harbor/sdk$': [
              fileURLToPath(new URL('./js-libs/sdk/src/index.ts', import.meta.url)),
            ],
            '@agent-harbor/embed-protocol$': [
              fileURLToPath(new URL('./js-libs/embed-protocol/src/index.ts', import.meta.url)),
            ],
            '@agent-harbor/workflow-sdk$': [
              fileURLToPath(new URL('./packages/workflow-sdk/src/index.ts', import.meta.url)),
            ],
            '@agent-harbor/milestones-file$': [
              fileURLToPath(new URL('./js-libs/milestones-file/src/index.ts', import.meta.url)),
            ],
            '@agent-harbor/rest-client$': [
              fileURLToPath(new URL('./js-libs/rest-client/src/index.ts', import.meta.url)),
            ],
            '@agent-harbor/sse-client$': [
              fileURLToPath(new URL('./js-libs/sse-client/src/index.ts', import.meta.url)),
            ],
            '@agent-harbor/canvas-replay$': [
              fileURLToPath(new URL('./webui/canvas-replay/src/index.ts', import.meta.url)),
            ],
          },
          project: [
            'docs/*/tsconfig*.json',
            'webui/**/tsconfig*.json',
            'electron-app/tsconfig*.json',
            'apps/**/tsconfig*.json',
            'packages/**/tsconfig*.json',
            'js-libs/**/tsconfig*.json',
            'ide-plugins/**/tsconfig*.json',
            'platform/**/tsconfig*.json',
          ],
        }),
      ],
    },

    rules: {
      '@typescript-eslint/no-unused-vars': [
        'error',
        {
          argsIgnorePattern: '^_',
          varsIgnorePattern: '^_',
        },
      ],
      '@typescript-eslint/no-explicit-any': 'off',
      '@typescript-eslint/no-non-null-assertion': 'off',
      'import-x/no-named-as-default-member': 'off',
    },
  },
  {
    files: ['**/next-env.d.ts'],
    rules: {
      'import-x/no-unresolved': 'off',
    },
  },
  {
    // A CommonJS workload a Rust test feeds to `node` inside a seccomp
    // sandbox. `require()` is how it loads anything -- it is not a module in
    // any bundler's graph and never will be -- so the rule against it is
    // checking a convention this file is deliberately outside of.
    files: ['crates/*/tests/fixtures/*.js'],
    rules: {
      '@typescript-eslint/no-require-imports': 'off',
    },
  },
  {
    files: ['js-libs/*/dist/*.{js,ts,tsx,jsx,cjs,mjs,d.ts}'],
    rules: {
      'import-x/no-unresolved': 'off',
      '@typescript-eslint/no-unused-vars': 'off',
    },
  },
  {
    files: ['webui/app/src/**/__tests__/*.{ts,tsx}', 'webui/app/src/test/**/*.{ts,tsx}'],
    rules: {
      'import-x/no-unresolved': 'off',
    },
  },
  {
    // `ah-recording:<scenario>` is a virtual module of the WebUI's Vite plugin
    // (webui/app/vite/ah-recording-plugin.ts), typed by its ambient declaration;
    // `ah-tui-capture:…` likewise (vite/ah-tui-capture-plugin.ts, WTA-AREQ15).
    files: ['webui/app/src/**/*.{ts,tsx}'],
    rules: {
      'import-x/no-unresolved': ['error', { ignore: ['^ah-recording:', '^ah-tui-capture:'] }],
    },
  },
  {
    // User-facing text goes through the localization API
    // (specs/Localization.md § Source-code checks). The rule reports only in
    // files that import the runtime, so each extraction task turns it on for
    // its own files; `just l10n-literal-count` counts what is left in an area.
    files: ['webui/*/src/**/*.{ts,tsx}', 'electron-app/src/**/*.{ts,tsx}'],
    ignores: ['**/*.{test,spec,stories,type-test}.{ts,tsx}', '**/__tests__/**'],
    plugins: { 'ah-l10n': l10nEslintPlugin },
    rules: { 'ah-l10n/literal-strings': 'error' },
  },
  {
    // Compile-time type tests. These files have no runtime behaviour and are
    // not run by vitest; their assertions are `@ts-expect-error` directives
    // enforced by `tsc --noEmit` (`just test-sdk`), which FAILS if a marked
    // line compiles cleanly.
    //
    // Two rules are structurally incompatible with that style, and neither
    // checks anything eslint could otherwise verify here:
    //   - `no-unused-expressions` — a bare `value.undeclaredField;` IS the
    //     assertion; the statement exists only to carry the directive above it.
    //   - `no-unused-vars` — the `as const` schema literals are consumed via
    //     `typeof schema` in `InferSchema<...>`, which the rule counts as
    //     "only used as a type". Renaming them to `_schema` to satisfy it
    //     would obscure what is under test.
    files: ['**/*.type-test.ts'],
    rules: {
      '@typescript-eslint/no-unused-expressions': 'off',
      '@typescript-eslint/no-unused-vars': 'off',
    },
  },
);
