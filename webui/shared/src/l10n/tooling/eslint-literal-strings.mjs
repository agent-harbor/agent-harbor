// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The literal-string rule of specs/Localization.md § Source-code checks
 * (L10N-AREQ1, L10N.T6): in a file that imports the localization runtime it
 * reports
 *
 * - JSX text and string-literal JSX children with a letter in them;
 * - string literals in the user-facing attributes `title`, `aria-label`,
 *   `placeholder`, `alt` and `label`;
 * - a `msg.<namespace>` typed ID of another namespace than the file's own
 *   (`webui/l10n/namespaces.json`).
 *
 * The rule applies only to files that import the runtime, so each extraction
 * task turns it on for its own files by extracting them and no task edits a
 * shared list (§ Source-code checks, "Rollout without a shared allowlist").
 * The option `everyFile` checks every file: `just l10n-literal-count` uses it
 * to count what is left in an area, including files that render text and do
 * not import the runtime yet.
 *
 * Plain JavaScript, because eslint.config.mjs loads it as it is. ESLint rule
 * API: https://eslint.org/docs/latest/extend/custom-rules
 */

import { readFileSync } from 'node:fs';
import { relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

/** The repository root: this file is webui/shared/src/l10n/tooling/. */
export const repoRoot = fileURLToPath(new URL('../../../../../', import.meta.url));

/** The modules that make a file "import the localization runtime". */
const RUNTIME_SOURCES = ['@agent-harbor/webui-shared/l10n', 'virtual:ah-l10n/msg'];

/** The attributes whose string value a user reads or hears. */
const USER_FACING_ATTRIBUTES = new Set(['title', 'aria-label', 'placeholder', 'alt', 'label']);

/** Text a translator would see: it has a letter in it. */
const HAS_LETTER = /\p{L}/u;

/**
 * The namespace of a repository-relative path: the longest matching prefix of
 * the map, else the default root's namespace. The same lookup as plugin.ts
 * `namespaceOf`; eslint-literal-strings.test.ts checks the two agree.
 *
 * @param {{ namespaces: Record<string, string[]>, default: { namespace: string, root: string }, excluded: string[] }} map
 * @param {string} path
 * @returns {string | undefined}
 */
export function namespaceOfPath(map, path) {
  const normalized = path.split(sep).join('/');
  const under = prefix =>
    normalized === prefix ||
    normalized.startsWith(`${prefix}/`) ||
    normalized.startsWith(`${prefix}.`);
  if (map.excluded.some(under)) return undefined;
  let best;
  for (const [namespace, prefixes] of Object.entries(map.namespaces)) {
    for (const prefix of prefixes) {
      if (under(prefix) && (best === undefined || prefix.length > best.length))
        best = { namespace, length: prefix.length };
    }
  }
  if (best) return best.namespace;
  return under(map.default.root) ? map.default.namespace : undefined;
}

/** `task-details` → `taskDetails`, the property name of its typed IDs. */
const camel = kebab => kebab.replace(/[-.]([a-z0-9])/g, (_, c) => c.toUpperCase());

let cachedMap;
function namespaceMap(root) {
  if (cachedMap === undefined || cachedMap.root !== root) {
    const text = readFileSync(`${root}/webui/l10n/namespaces.json`, 'utf8');
    cachedMap = { root, map: JSON.parse(text) };
  }
  return cachedMap.map;
}

/** The text of a string-valued expression, or undefined. */
function staticText(node) {
  if (node?.type === 'Literal' && typeof node.value === 'string') return node.value;
  if (node?.type === 'TemplateLiteral' && node.expressions.length === 0)
    return node.quasis.map(q => q.value.cooked ?? '').join('');
  return undefined;
}

/** @type {import('eslint').Rule.RuleModule} */
export const literalStringsRule = {
  meta: {
    type: 'problem',
    docs: {
      description: 'user-facing text goes through the localization API (specs/Localization.md)',
    },
    schema: [
      {
        type: 'object',
        properties: { everyFile: { type: 'boolean' }, root: { type: 'string' } },
        additionalProperties: false,
      },
    ],
    messages: {
      jsxText:
        'User-facing text {{text}} is not localized: use t`…` or a msg typed ID (specs/Localization.md § Message API).',
      attribute:
        'The {{name}} attribute {{text}} is not localized: use t`…` or a msg typed ID (specs/Localization.md § Message API).',
      otherNamespace:
        "msg.{{used}} is the {{used}} namespace's; this file is in {{own}} (specs/Localization.md § Namespaces).",
    },
  },
  create(context) {
    const options = context.options[0] ?? {};
    const root = options.root ?? repoRoot;
    let importsRuntime = options.everyFile === true;
    /** The local names `msg` is imported under. */
    const msgNames = new Set();
    const pending = [];
    const report = descriptor => pending.push(descriptor);
    const show = text =>
      JSON.stringify(text.trim().length > 40 ? `${text.trim().slice(0, 40)}…` : text.trim());

    return {
      ImportDeclaration(node) {
        if (!RUNTIME_SOURCES.includes(node.source.value)) return;
        importsRuntime = true;
        for (const specifier of node.specifiers) {
          if (specifier.type === 'ImportSpecifier' && specifier.imported.name === 'msg')
            msgNames.add(specifier.local.name);
        }
      },
      JSXText(node) {
        if (HAS_LETTER.test(node.value))
          report({ node, messageId: 'jsxText', data: { text: show(node.value) } });
      },
      JSXExpressionContainer(node) {
        // A string child: <p>{'Save'}</p>. Attribute values are handled below.
        if (node.parent?.type === 'JSXAttribute') return;
        const text = staticText(node.expression);
        if (text !== undefined && HAS_LETTER.test(text))
          report({ node, messageId: 'jsxText', data: { text: show(text) } });
      },
      JSXAttribute(node) {
        const name = node.name.type === 'JSXIdentifier' ? node.name.name : undefined;
        if (name === undefined || !USER_FACING_ATTRIBUTES.has(name)) return;
        const value =
          node.value?.type === 'JSXExpressionContainer' ? node.value.expression : node.value;
        const text = staticText(value);
        if (text !== undefined && HAS_LETTER.test(text))
          report({ node, messageId: 'attribute', data: { name, text: show(text) } });
      },
      MemberExpression(node) {
        if (node.object.type !== 'Identifier' || !msgNames.has(node.object.name)) return;
        if (node.computed || node.property.type !== 'Identifier') return;
        const path = relative(root, context.filename);
        const own = namespaceOfPath(namespaceMap(root), path);
        if (own !== undefined && node.property.name !== camel(own))
          report({ node, messageId: 'otherNamespace', data: { used: node.property.name, own } });
      },
      'Program:exit'() {
        if (!importsRuntime) return;
        for (const descriptor of pending) context.report(descriptor);
      },
    };
  },
};

/** The plugin eslint.config.mjs registers as `ah-l10n`. */
export const l10nEslintPlugin = {
  meta: { name: 'ah-l10n' },
  rules: { 'literal-strings': literalStringsRule },
};

export default l10nEslintPlugin;
