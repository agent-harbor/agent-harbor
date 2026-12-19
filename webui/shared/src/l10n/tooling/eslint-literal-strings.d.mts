// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Types of eslint-literal-strings.mjs, which stays plain JavaScript so
// eslint.config.mjs can load it.

import type { ESLint, Rule } from 'eslint';

export declare const repoRoot: string;
export declare function namespaceOfPath(
  map: {
    namespaces: Record<string, string[]>;
    default: { namespace: string; root: string };
    excluded: string[];
  },
  path: string,
): string | undefined;
export declare function importsTheRuntime(source: string, filename: string, root?: string): boolean;
export declare const literalStringsRule: Rule.RuleModule;
export declare const l10nEslintPlugin: ESLint.Plugin;
export default l10nEslintPlugin;
