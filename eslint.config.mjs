import { defineConfig, globalIgnores } from 'eslint/config';
import js from '@eslint/js';
import globals from 'globals';
import tseslint from 'typescript-eslint';
import solid from 'eslint-plugin-solid/configs/typescript';
import storybook from 'eslint-plugin-storybook';
import { createTypeScriptImportResolver } from 'eslint-import-resolver-typescript';
import { flatConfigs as importConfigs } from 'eslint-plugin-import-x';

export default defineConfig(
  globalIgnores([
    '**/out',
    '**/build',
    '**/*.md',
    '**/.vinxi',
    '**/.output',
    '**/.next',
    '.yarn/**',
    '.pnp.cjs',
    '.pnp.loader.mjs',
    '.prettierrc.cjs',
    'vendor',
    '.obsidian',
    'electron-app',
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
          // webui/app test files are excluded from webui/app/tsconfig.json (they have
          // pre-existing strict-mode type errors). They fall through to the default
          // project for linting. The limit must accommodate ~60 test files plus config
          // files from other workspaces.
          // See: https://typescript-eslint.io/troubleshooting/typed-linting#allowdefaultproject-glob-too-wide
          maximumDefaultProjectFileMatchCount_THIS_WILL_SLOW_DOWN_LINTING: 80,
          // Allow test files and config files that are not in any tsconfig.json
          // (** globs are not supported here, so each directory must be listed)
          allowDefaultProject: [
            'packages/loop-driver/tests/*.ts',
            'packages/loop-driver/vitest.config.ts',
            'js-libs/*/tests/*.ts',
            'js-libs/*/vitest.config.ts',
            'js-libs/*/dist/*.{js,ts,tsx,jsx,cjs,mjs,d.ts}',
            'packages/*/dist/*.{js,ts,tsx,jsx,cjs,mjs,d.ts}',
            'webui/app/.storybook/*.{js,jsx,ts,tsx}',
            // webui/app test files and test utilities
            'webui/app/src/viewmodel/__tests__/*.{ts,tsx}',
            'webui/app/src/state/__tests__/*.{ts,tsx}',
            'webui/app/src/services/*.test.{ts,tsx}',
            'webui/app/src/test/*.{ts,tsx}',
            'webui/app/src/test/__tests__/*.{ts,tsx}',
            'webui/app/src/test/livestore/*.{ts,tsx}',
            'webui/app/src/components/ui/*.test.{ts,tsx}',
            'webui/app/src/components/ui/__tests__/*.{ts,tsx}',
            'webui/app/src/components/task-feed/draft/*.test.{ts,tsx}',
            'webui/app/src/components/task-feed/draft/__tests__/*.{ts,tsx}',
            'webui/app/src/components/task-feed/session/*.test.{ts,tsx}',
            'webui/app/src/contexts/__tests__/*.{ts,tsx}',
            'webui/app/src/routes/__tests__/*.{ts,tsx}',
            'scripts/*.ts',
            'scripts/extractors/*.ts',
            'scripts/cloud-agents/*.ts',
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
          project: [
            'docs/*/tsconfig*.json',
            'webui/**/tsconfig*.json',
            'apps/**/tsconfig*.json',
            'packages/**/tsconfig*.json',
            'js-libs/**/tsconfig*.json',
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
);
