/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI kit's build (specs/Design-System/UI-Kit.md § The shared foundation):
 * one source stylesheet, assets/ui-kit/ah-ui-kit.css, built twice.
 *
 * - The document build, for a document the kit owns (a question form, a
 *   standalone page): the source's selectors as written, its `@ah-document`
 *   blocks unwrapped, and first the generated defaults: every kit token of
 *   the bridge (`UI_KIT_TOKENS`) resolved in the Dark (Neon Cyan) and Light
 *   (Figma Clean) themes of app.css, so the defaults can never drift from
 *   the themes.
 * - The scoped build, for the WebUI's DOM and Storybook: everything inside
 *   `@layer ah-kit`, first the bridge rule (`--ah-x: var(--host)` on the kit
 *   root, so a theme switch reaches the kit with no script), then every
 *   rule with its selectors confined to `.ah-kit` and its descendants by a
 *   zero-specificity `:where()`; `@ah-document` blocks are dropped.
 *
 * Pure: strings in, strings out. The CLI (../build-ui-kit.ts) does the I/O,
 * and webui/app/src/__tests__/ui-kit-foundation.test.ts checks that the
 * committed builds equal a fresh build.
 *
 * Source conventions (the parser below is written for them, not for all of
 * CSS): no `/*` inside strings; `:root` and `html` name the kit root;
 * `@ah-document { … }` and `@ah-scoped { … }` hold rules for one build only.
 */

// The source table, not the package's build: this tool runs before any build.
import { UI_KIT_TONE_STATES, uiKitTokensFor } from '../../../shared/src/lib/ui-kit-tokens';

// ------------------------------------------------------------------ parse --

/** A node of a stylesheet: a rule or at-rule with a block, or a statement. */
export type CssNode =
  | { kind: 'block'; prelude: string; body: string }
  | { kind: 'statement'; text: string };

/** Drop comments (the sources keep no comment opener inside strings). */
export function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, '');
}

/**
 * The top-level nodes of `css` (comments already stripped): each block's
 * prelude and its body (the text between its braces, nested blocks
 * included), and each statement (`@import …;`, a declaration at this level).
 * Quotes and parentheses are respected, so `content: '{'` or `url(a;b)` do
 * not split a node.
 */
export function parseNodes(css: string): CssNode[] {
  const nodes: CssNode[] = [];
  let start = 0;
  let i = 0;
  let parens = 0;
  while (i < css.length) {
    const ch = css[i]!;
    if (ch === '"' || ch === "'") {
      i = skipString(css, i);
      continue;
    }
    if (ch === '(') parens++;
    else if (ch === ')') parens = Math.max(0, parens - 1);
    else if (ch === ';' && parens === 0) {
      const text = css.slice(start, i).trim();
      if (text) nodes.push({ kind: 'statement', text });
      start = i + 1;
    } else if (ch === '{' && parens === 0) {
      const end = matchingBrace(css, i);
      nodes.push({
        kind: 'block',
        prelude: css.slice(start, i).trim(),
        body: css.slice(i + 1, end),
      });
      i = end + 1;
      start = i;
      continue;
    }
    i++;
  }
  const rest = css.slice(start).trim();
  if (rest) nodes.push({ kind: 'statement', text: rest });
  return nodes;
}

function skipString(css: string, open: number): number {
  const quote = css[open];
  let i = open + 1;
  while (i < css.length && css[i] !== quote) i += css[i] === '\\' ? 2 : 1;
  return i + 1;
}

function matchingBrace(css: string, open: number): number {
  let depth = 0;
  for (let i = open; i < css.length; i++) {
    const ch = css[i]!;
    if (ch === '"' || ch === "'") {
      i = skipString(css, i) - 1;
    } else if (ch === '{') {
      depth++;
    } else if (ch === '}') {
      depth--;
      if (depth === 0) return i;
    }
  }
  throw new Error(`unbalanced brace at offset ${open}`);
}

/** Split on commas outside parentheses and brackets (a selector list). */
export function splitTopLevel(text: string, separator = ','): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i]!;
    if (ch === '"' || ch === "'") {
      i = skipString(text, i) - 1;
    } else if (ch === '(' || ch === '[') {
      depth++;
    } else if (ch === ')' || ch === ']') {
      depth--;
    } else if (ch === separator && depth === 0) {
      parts.push(text.slice(start, i).trim());
      start = i + 1;
    }
  }
  parts.push(text.slice(start).trim());
  return parts.filter(Boolean);
}

/** The custom-property declarations directly in a block's body. */
export function customProperties(body: string): Record<string, string> {
  const tokens: Record<string, string> = {};
  for (const node of parseNodes(body)) {
    if (node.kind !== 'statement') continue;
    const m = /^(--[\w-]+)\s*:\s*([\s\S]*)$/.exec(node.text);
    if (m) tokens[m[1]!] = m[2]!.replace(/\s+/g, ' ').trim();
  }
  return tokens;
}

// ----------------------------------------------------------------- themes --

export type Tokens = Record<string, string>;

/**
 * The custom properties of every top-level block of app.css whose selector
 * list names `selector` exactly (`:root`, `:root.light`,
 * `:root[data-theme='fjord']`, `@theme`), merged in source order: what the
 * cascade gives an element matching only that selector.
 */
export function tokensOfSelector(appCss: string, selector: string): Tokens | null {
  let found = false;
  const tokens: Tokens = {};
  for (const node of parseNodes(stripComments(appCss))) {
    if (node.kind !== 'block') continue;
    const selectors = splitTopLevel(node.prelude.replace(/"/g, "'"));
    if (!selectors.includes(selector)) continue;
    found = true;
    Object.assign(tokens, customProperties(node.body));
  }
  return found ? tokens : null;
}

/**
 * The tokens in effect at the root for a theme of the registry
 * (Themes.md THM-4): the dark `:root` blocks and Tailwind's `@theme`, the
 * light block for a light-based theme, then the theme's own block.
 */
export function themeTokens(appCss: string, theme: { id: string; base: 'dark' | 'light' }): Tokens {
  const root = tokensOfSelector(appCss, ':root');
  if (!root) throw new Error('app.css has no :root block');
  const own =
    theme.id === 'dark' || theme.id === 'light'
      ? {}
      : tokensOfSelector(appCss, `:root[data-theme='${theme.id}']`);
  if (!own) throw new Error(`app.css has no block for the theme ${theme.id}`);
  return {
    ...(tokensOfSelector(appCss, '@theme') ?? {}),
    ...root,
    ...(theme.base === 'light' ? (tokensOfSelector(appCss, ':root.light') ?? {}) : {}),
    ...own,
  };
}

/** `value` with every `var()` replaced by what it resolves to in `tokens`. */
export function resolveVars(tokens: Tokens, value: string, seen: string[] = []): string {
  return value.replace(
    /var\(\s*(--[\w-]+)\s*(?:,\s*([^()]*(?:\([^()]*\)[^()]*)*))?\)/g,
    (_, name: string, fallback?: string) => {
      if (seen.includes(name)) throw new Error(`cycle through ${name}`);
      const next = tokens[name] ?? fallback;
      if (next === undefined) throw new Error(`${name} is not defined`);
      return resolveVars(tokens, next.trim(), [...seen, name]);
    },
  );
}

/** Every kit token of a context resolved in a theme: `{ '--ah-text': '#f7f5fd', … }`. */
export function resolveKitTokens(
  appCss: string,
  theme: { id: string; base: 'dark' | 'light' },
  context: Parameters<typeof uiKitTokensFor>[0],
): Tokens {
  const tokens = themeTokens(appCss, theme);
  const kit: Tokens = {};
  for (const [name, host] of Object.entries(uiKitTokensFor(context))) {
    kit[name] = resolveVars(tokens, `var(${host})`);
  }
  return kit;
}

// ---------------------------------------------------------------- scoping --

/** The kit root, at no specificity. */
export const KIT_ROOT = ':where(.ah-kit)';
/** The kit root or anything inside it, at no specificity. */
export const KIT_SCOPE = ':where(.ah-kit, .ah-kit *)';

/**
 * A selector confined to the kit: `:root`/`html` become the kit root, and any
 * other selector's first compound gains {@link KIT_SCOPE} (before a
 * pseudo-element), so `.ah-panel` matches a kit root that is itself a panel,
 * `table th` a header inside a kit, and nothing outside `.ah-kit` ever
 * matches. `:where()` keeps the source's specificity.
 */
export function scopeSelector(selector: string): string {
  const s = selector.trim();
  const root = /^(?::root|html)(?![\w-])/.exec(s);
  if (root) return KIT_ROOT + s.slice(root[0].length);
  const end = firstCompoundEnd(s);
  const compound = s.slice(0, end);
  const pseudoElement = indexAtDepth0(compound, '::');
  const at = pseudoElement < 0 ? compound.length : pseudoElement;
  return `${compound.slice(0, at)}${KIT_SCOPE}${compound.slice(at)}${s.slice(end)}`;
}

/** Where the first compound selector ends (at a combinator), at depth 0. */
function firstCompoundEnd(selector: string): number {
  let depth = 0;
  for (let i = 0; i < selector.length; i++) {
    const ch = selector[i]!;
    if (ch === '(' || ch === '[') depth++;
    else if (ch === ')' || ch === ']') depth--;
    else if (depth === 0 && /[\s>+~]/.test(ch)) return i;
  }
  return selector.length;
}

function indexAtDepth0(text: string, needle: string): number {
  let depth = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i]!;
    if (ch === '(' || ch === '[') depth++;
    else if (ch === ')' || ch === ']') depth--;
    else if (depth === 0 && text.startsWith(needle, i)) return i;
  }
  return -1;
}

/** At-rules whose blocks hold rules (scoped inside), not declarations or frames. */
const GROUPING_AT_RULES = /^@(media|supports|container|layer)\b/;

type Build = 'document' | 'scoped';

/** The nodes of a source for one build, re-serialized, one rule per line group. */
function emit(css: string, build: Build, indent: string): string {
  const out: string[] = [];
  for (const node of parseNodes(css)) {
    if (node.kind === 'statement') {
      if (node.text.startsWith('@import')) {
        throw new Error('the UI kit source must not @import (the portable subset forbids it)');
      }
      out.push(`${indent}${node.text};`);
      continue;
    }
    const { prelude, body } = node;
    if (prelude === '@ah-document' || prelude === '@ah-scoped') {
      if ((prelude === '@ah-document') === (build === 'document')) {
        const inner = emit(body, build, indent);
        if (inner) out.push(inner);
      }
      continue;
    }
    if (GROUPING_AT_RULES.test(prelude)) {
      out.push(`${indent}${prelude} {\n${emit(body, build, indent + '  ')}\n${indent}}`);
      continue;
    }
    if (prelude.startsWith('@')) {
      // @keyframes, @font-face, @property: global names, kept as written; a
      // block of frames holds one declaration block per frame.
      const frames = parseNodes(body);
      const inner = frames.every(frame => frame.kind === 'statement')
        ? declarationsText(body, indent)
        : `\n${frames
            .map(frame =>
              frame.kind === 'block'
                ? `${indent}  ${frame.prelude} {${declarationsText(frame.body, indent + '  ')}}`
                : `${indent}  ${frame.text};`,
            )
            .join('\n')}\n${indent}`;
      out.push(`${indent}${prelude} {${inner}}`);
      continue;
    }
    const selectors = splitTopLevel(prelude);
    const head = build === 'scoped' ? selectors.map(scopeSelector) : selectors;
    out.push(`${indent}${head.join(`,\n${indent}`)} {${declarationsText(body, indent)}}`);
  }
  return out.join('\n');
}

/** A rule body as indented declarations (the kit's rules never nest). */
function declarationsText(body: string, indent: string): string {
  const nodes = parseNodes(body);
  const lines = nodes.map(node => {
    if (node.kind === 'block') {
      throw new Error(`the UI kit source must not nest rules: ${node.prelude}`);
    }
    // One space between tokens and none just inside parentheses, so the
    // build does not depend on how a formatter wrapped the source.
    const text = node.text.replace(/\s+/g, ' ').replace(/\(\s+/g, '(').replace(/\s+\)/g, ')');
    return `${indent}  ${text};`;
  });
  return lines.length ? `\n${lines.join('\n')}\n${indent}` : '';
}

// ----------------------------------------------------------------- builds --

export const GENERATED_HEADER = (
  what: string,
  from = 'assets/ui-kit/ah-ui-kit.css and webui/app/src/app.css',
  section = 'The shared foundation',
) => `/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * GENERATED by webui/app/scripts/build-ui-kit.ts from
 * ${from}: do not edit.
 * ${what}
 * specs/Design-System/UI-Kit.md § ${section}.
 */
`;

function tokenBlock(
  selector: string,
  scheme: 'dark' | 'light',
  tokens: Tokens,
  indent = '',
): string {
  const lines = Object.entries(tokens).map(([name, value]) => `${indent}  ${name}: ${value};`);
  return `${indent}${selector} {\n${indent}  color-scheme: ${scheme};\n${lines.join('\n')}\n${indent}}`;
}

/** The generated defaults of the document build: Dark, Light, and the OS's choice. */
export function documentDefaults(appCss: string): string {
  const dark = resolveKitTokens(appCss, { id: 'dark', base: 'dark' }, 'feedback');
  const light = resolveKitTokens(appCss, { id: 'light', base: 'light' }, 'feedback');
  return [
    '/* Defaults: the Dark (Neon Cyan) theme; Light (Figma Clean) when the host',
    "   says so (<html data-theme='light'>) or, with no host, when the OS",
    '   prefers it. A host that sends tokens sets them on <html> over these. */',
    tokenBlock(':root', 'dark', dark),
    tokenBlock(":root[data-theme='light']", 'light', light),
    '@media (prefers-color-scheme: light) {',
    tokenBlock(':root:not([data-theme])', 'light', light, '  '),
    '}',
  ].join('\n');
}

/** The document build: the generated defaults, then the source as written. */
export function buildDocument(source: string, appCss: string): string {
  return [
    GENERATED_HEADER('The document build: for a document the kit owns.'),
    documentDefaults(appCss),
    '',
    emit(stripComments(source), 'document', ''),
    '',
  ].join('\n');
}

/** The bridge rule: every kit token as a live reference to its WebUI token. */
export function bridgeRule(context: Parameters<typeof uiKitTokensFor>[0] = 'panel'): string {
  const lines = Object.entries(uiKitTokensFor(context)).map(
    ([kit, host]) => `    ${kit}: var(${host});`,
  );
  return `  ${KIT_ROOT} {\n${lines.join('\n')}\n  }`;
}

/** The scoped build: the bridge rule, then the source confined to `.ah-kit`, in `@layer ah-kit`. */
export function buildScoped(source: string): string {
  return [
    GENERATED_HEADER('The scoped build: for the WebUI DOM and Storybook, inside .ah-kit only.'),
    '@layer ah-kit {',
    bridgeRule('panel'),
    emit(stripComments(source), 'scoped', '  '),
    '}',
    '',
  ].join('\n');
}

/**
 * The Extension Page Kit's layer (assets/ui-kit/extension-kit.css), confined to
 * `.ah-kit` in `@layer ah-kit` like the scoped build, which it follows: it
 * carries no bridge rule of its own (the scoped build's sets the tokens).
 */
export function buildExtensionScoped(source: string): string {
  return [
    GENERATED_HEADER(
      'The Extension Page Kit layer: loaded after ah-ui-kit.scoped.css, inside .ah-kit only.',
      'assets/ui-kit/extension-kit.css',
      'The Extension Page Kit',
    ),
    '@layer ah-kit {',
    emit(stripComments(source), 'scoped', '  '),
    '}',
    '',
  ].join('\n');
}

/** Every kit token the source's rules read with `var()`. */
export function tokensRead(source: string): Set<string> {
  return new Set([...stripComments(source).matchAll(/var\(\s*(--ah-[\w-]+)/g)].map(m => m[1]!));
}

/** Every kit token the source itself declares (its constants). */
export function tokensDeclared(source: string): Set<string> {
  return new Set([...stripComments(source).matchAll(/(--ah-[\w-]+)\s*:/g)].map(m => m[1]!));
}

/**
 * The CSS named colours (https://www.w3.org/TR/css-color-4/#named-colors) and
 * system colours (https://www.w3.org/TR/css-color-4/#css-system-colors), lower
 * case: each is a colour literal a kit or plugin stylesheet must not write.
 */
const NAMED_COLOURS = new Set(
  (
    'aliceblue antiquewhite aqua aquamarine azure beige bisque black blanchedalmond blue ' +
    'blueviolet brown burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk ' +
    'crimson cyan darkblue darkcyan darkgoldenrod darkgray darkgreen darkgrey darkkhaki ' +
    'darkmagenta darkolivegreen darkorange darkorchid darkred darksalmon darkseagreen ' +
    'darkslateblue darkslategray darkslategrey darkturquoise darkviolet deeppink deepskyblue ' +
    'dimgray dimgrey dodgerblue firebrick floralwhite forestgreen fuchsia gainsboro ghostwhite ' +
    'gold goldenrod gray green greenyellow grey honeydew hotpink indianred indigo ivory khaki ' +
    'lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral lightcyan ' +
    'lightgoldenrodyellow lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen ' +
    'lightskyblue lightslategray lightslategrey lightsteelblue lightyellow lime limegreen linen ' +
    'magenta maroon mediumaquamarine mediumblue mediumorchid mediumpurple mediumseagreen ' +
    'mediumslateblue mediumspringgreen mediumturquoise mediumvioletred midnightblue mintcream ' +
    'mistyrose moccasin navajowhite navy oldlace olive olivedrab orange orangered orchid ' +
    'palegoldenrod palegreen paleturquoise palevioletred papayawhip peachpuff peru pink plum ' +
    'powderblue purple rebeccapurple red rosybrown royalblue saddlebrown salmon sandybrown ' +
    'seagreen seashell sienna silver skyblue slateblue slategray slategrey snow springgreen ' +
    'steelblue tan teal thistle tomato turquoise violet wheat white whitesmoke yellow ' +
    'yellowgreen accentcolor accentcolortext activetext buttonborder buttonface buttontext ' +
    'canvas canvastext field fieldtext graytext highlight highlighttext linktext mark ' +
    'marktext selecteditem selecteditemtext visitedtext'
  ).split(' '),
);

/**
 * Colour literals and WebUI tokens in kit or plugin CSS (data: URLs, such as
 * the check mask, aside): a `var()` of anything but a kit token (`--ah-*`), a
 * hex colour, a colour function, or a named or system colour in a
 * declaration's value (outside its strings and custom property names).
 * `transparent` and `currentColor` are not literals: they name no colour.
 */
export function kitTokenViolations(css: string): string[] {
  const text = stripComments(css).replace(/url\(\s*(["'])data:[\s\S]*?\1\s*\)/g, 'url()');
  const found: string[] = [];
  for (const m of text.matchAll(/var\(\s*(--(?!ah-)[\w-]+)/g)) found.push(`WebUI token ${m[1]}`);
  for (const m of text.matchAll(/#[0-9a-f]{3,8}\b/gi)) found.push(`colour ${m[0]}`);
  for (const m of text.matchAll(/\b(rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\(/gi)) {
    found.push(`colour function ${m[0]}`);
  }
  // Each declaration's value: after a property name that starts the text or
  // follows `{` or `;`.
  for (const m of text.matchAll(/(?:^|[{;])\s*(-{0,2}[a-z][\w-]*)\s*:([^;{}]*)/gi)) {
    const value = m[2]!.replace(/(["'])[\s\S]*?\1/g, ' ').replace(/--[\w-]+/g, ' ');
    for (const word of value.match(/[a-z]+/gi) ?? []) {
      if (NAMED_COLOURS.has(word.toLowerCase())) found.push(`named colour ${word} (${m[1]})`);
    }
  }
  return found;
}

/** The tone states, re-exported for the source checks. */
export const TONE_STATES = UI_KIT_TONE_STATES;

// ---------------------------------------------------------- question kit --

export const FEEDBACK_KIT_HEADER = `/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * GENERATED by webui/app/scripts/build-ui-kit.ts from
 * assets/ui-kit/ah-ui-kit.css, assets/feedback-kit/question-layer.css and
 * webui/app/src/app.css: do not edit.
 *
 * The Question Kit (specs/Design-System/UI-Kit.md § The Question Kit),
 * served at GET /api/v1/feedback-kit.css: the shared foundation's document
 * build (assets/ui-kit/built/ah-ui-kit.css), then the question layer.
 * Link it from a custom form's index.html and write plain semantic HTML; the
 * reference is feedback-kit.md.
 */
`;

/** The marker between the document build and the question layer. */
export const QUESTION_LAYER_MARK =
  '/* ---- the question layer (assets/feedback-kit/question-layer.css) ---- */';

/**
 * feedback-kit.css: the document build of the foundation (its own header
 * replaced), then the question layer, serialized as the builds are.
 */
export function buildFeedbackKit(source: string, appCss: string, layer: string): string {
  const documentBuild = buildDocument(source, appCss);
  const header = GENERATED_HEADER('The document build: for a document the kit owns.');
  if (!documentBuild.startsWith(header)) throw new Error('the document build lost its header');
  return [
    FEEDBACK_KIT_HEADER,
    documentBuild.slice(header.length).trimEnd(),
    '',
    QUESTION_LAYER_MARK,
    emit(stripComments(layer), 'document', ''),
    '',
  ].join('\n');
}

export const CHART_MODULE_BEGIN = '// @ah-chart-module:begin';
export const CHART_MODULE_END = '// @ah-chart-module:end';

/**
 * The chart module (assets/ui-kit/ah-chart.js, an ES module) as a classic
 * script's local `AhChart`: its exports become an object, its body runs in a
 * function of its own so its names cannot clash with the page helper's.
 */
export function chartModuleAsScript(chart: string, indent = '  '): string {
  const body = chart
    // The licence header: the helper carries its own.
    .replace(/^(\/\/[^\n]*\n)+\n?/, '')
    .replace(/^export (?=(?:async )?function |const |let |class )/gm, '');
  const exported = [
    ...chart.matchAll(/^export (?:async )?(?:function|const|let|class) ([A-Za-z_$][\w$]*)/gm),
  ].map(m => m[1]!);
  if (exported.length === 0) throw new Error('the chart module exports nothing');
  if (/^export\b/m.test(body))
    throw new Error('the chart module has an export form the build does not inline');
  if (/^import\b/m.test(body)) throw new Error('the chart module must not import');
  const lines = [
    'var AhChart = (function () {',
    "  'use strict';",
    ...body
      .trimEnd()
      .split('\n')
      .map(line => (line ? `  ${line}` : '')),
    `  return { ${exported.join(', ')} };`,
    '})();',
  ];
  return lines.map(line => (line ? `${indent}${line}` : '')).join('\n');
}

/** feedback-client.js with the chart module inlined between its markers. */
export function inlineChartModule(client: string, chart: string): string {
  const begin = client.indexOf(CHART_MODULE_BEGIN);
  const end = client.indexOf(CHART_MODULE_END);
  if (begin < 0 || end < begin) throw new Error('feedback-client.js has no chart module markers');
  const lineStart = client.lastIndexOf('\n', begin) + 1;
  const indent = client.slice(lineStart, begin);
  return `${client.slice(0, begin + CHART_MODULE_BEGIN.length)}\n${chartModuleAsScript(chart, indent)}\n${indent}${client.slice(end)}`;
}
