// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The literal-string rule of specs/Localization.md § Source-code checks
 * (L10N-AREQ1, L10N.T6): in a file that imports the localization runtime it
 * reports
 *
 * - JSX text, and the string literals a JSX child expression can produce
 *   (conditionals, `||`/`??`/`&&`, templates by their fixed text), with a
 *   letter in them;
 * - the same in user-facing attributes: `title`, `alt`, `label`,
 *   `placeholder` and the ARIA text attributes on any element, and a
 *   component's text props (`text`, `message`, `fallback`, `emptyMessage`,
 *   …);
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
import { dirname, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

/** The repository root: this file is webui/shared/src/l10n/tooling/. */
export const repoRoot = fileURLToPath(new URL('../../../../../', import.meta.url));

/** The modules that make a file "import the localization runtime". */
const RUNTIME_SOURCES = ['@agent-harbor/webui-shared/l10n', 'virtual:ah-l10n/msg'];

/** The attributes whose string value a user reads or hears. */
/**
 * Whether an import source is the localization runtime: its package name, the
 * virtual typed-ID module, or (inside webui/shared) a relative path to
 * webui/shared/src/l10n or its index.
 */
export function importsTheRuntime(source, filename, root = repoRoot) {
  if (RUNTIME_SOURCES.includes(source)) return true;
  if (!source.startsWith('.')) return false;
  const target = relative(root, resolve(dirname(filename), source))
    .split(sep)
    .join('/');
  return /^webui\/shared\/src\/l10n(\/index(\.[cm]?[jt]sx?)?)?$/.test(target);
}

/** The attributes whose string value a user reads or hears, on any element. */
const USER_FACING_ATTRIBUTES = new Set([
  'title',
  'alt',
  'label',
  'placeholder',
  'aria-label',
  'aria-description',
  'aria-placeholder',
  'aria-roledescription',
  'aria-valuetext',
]);

/**
 * A component's text props: `text`, `message`, `fallback` (Solid's `<Show>`
 * and `<Suspense>` render it), … and names ending in one of those words
 * (`emptyMessage`, `confirmLabel`). Components only: on a DOM
 * element the attributes above are the whole list.
 */
const COMPONENT_TEXT_PROP =
  /^(text|label|title|message|caption|tooltip|heading|description|placeholder|subtitle|hint|fallback|.+(Label|Text|Message|Title|Caption|Tooltip|Heading|Description|Placeholder|Subtitle|Hint|Fallback))$/;

/** Whether `name` on `element` (a JSXOpeningElement) carries user-facing text. */
function isUserFacing(name, element) {
  if (USER_FACING_ATTRIBUTES.has(name)) return true;
  const tag = element?.name;
  const isComponent =
    tag?.type === 'JSXMemberExpression' ||
    (tag?.type === 'JSXIdentifier' && /^[A-Z]/.test(tag.name));
  return isComponent && COMPONENT_TEXT_PROP.test(name);
}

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
/**
 * The string literals an expression can evaluate to: the expression itself,
 * both branches of a conditional, both sides of `||` and `??`, the right side
 * of `&&`, through type assertions and parentheses. A template literal counts
 * by its fixed text, its expressions shown as {…}. Strings held in variables,
 * objects or written to the DOM are out of reach (specs/Localization.md §
 * Source-code checks).
 *
 * @returns {{ node: object, text: string }[]}
 */
function literalTexts(node) {
  if (!node) return [];
  switch (node.type) {
    case 'Literal':
      return typeof node.value === 'string' ? [{ node, text: node.value }] : [];
    case 'TemplateLiteral':
      return [{ node, text: node.quasis.map(q => q.value.cooked ?? '').join('{…}') }];
    case 'ConditionalExpression':
      return [...literalTexts(node.consequent), ...literalTexts(node.alternate)];
    case 'LogicalExpression':
      return node.operator === '&&'
        ? literalTexts(node.right)
        : [...literalTexts(node.left), ...literalTexts(node.right)];
    case 'TSAsExpression':
    case 'TSSatisfiesExpression':
    case 'TSNonNullExpression':
    case 'TSTypeAssertion':
    case 'ChainExpression':
      return literalTexts(node.expression);
    default:
      return [];
  }
}

/** The literal texts of `node` with a letter in them, for reporting. */
const reportable = node =>
  literalTexts(node).filter(t => HAS_LETTER.test(t.text.replaceAll('{…}', '')));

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
        if (!importsTheRuntime(node.source.value, context.filename, root)) return;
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
        for (const found of reportable(node.expression))
          report({ node: found.node, messageId: 'jsxText', data: { text: show(found.text) } });
      },
      JSXAttribute(node) {
        const name = node.name.type === 'JSXIdentifier' ? node.name.name : undefined;
        if (name === undefined || !isUserFacing(name, node.parent)) return;
        const value =
          node.value?.type === 'JSXExpressionContainer' ? node.value.expression : node.value;
        for (const found of reportable(value))
          report({
            node: found.node,
            messageId: 'attribute',
            data: { name, text: show(found.text) },
          });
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
