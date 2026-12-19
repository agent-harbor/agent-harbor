// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The portable subset of a question form (specs/Agent-Feedback.md § The
 * portable subset: forms that render without a browser), as data and as a
 * validator.
 *
 * - {@link FEEDBACK_PORTABLE_SUBSET} is the allowlist: the elements,
 *   attributes, classes and CSS a client with no browser engine can map to
 *   its own controls. It admits the UI kit's classes and the ARIA state
 *   attributes the kit styles (specs/Design-System/UI-Kit.md § The portable
 *   subset). webui/app/scripts/build-ui-kit.ts writes it as
 *   assets/feedback-kit/feedback-portable-subset.json, the file a server or
 *   another client reads.
 * - {@link validatePortableForm} checks one page against it and reports
 *   `{ conforms, violations }`, each violation with its file and line.
 *
 * Media and vector graphics (AFB-AREQ7): `<audio>` with `<source>` whose
 * source is a file of the content directory or a `data:` URL, and inline
 * `<svg>` limited to {@link FeedbackPortableSubset.svg}'s safe vector subset
 * (no script, `foreignObject`, animation, filter, image, external reference
 * or event handler). A FastHTML client renders them through add-on modules it
 * compiles in only where needed.
 *
 * The subset admits `<video>` media and author `<script>` (AFB-AREQ6): an
 * inline script, or one whose `src` is a file of the content directory, runs
 * within the surface's sandbox. Agents still prefer markup and declarative
 * charts and write script only when interactivity strongly improves the
 * operator's decision (UIK-AREQ4). External script and media URLs stay
 * outside the subset. A form outside the subset still works in the WebUI's
 * iframe; such a form is `portable: false`.
 *
 * The validator reads a parsed `Document` (a browser's DOMParser, or jsdom)
 * and, for line numbers, the page's source text.
 */

/** The UI kit's classes (assets/ui-kit/ah-ui-kit.css and the question layer). */
const KIT_CLASSES = [
  // Layout.
  'ah-kit',
  'ah-stack',
  'ah-row',
  'ah-grow',
  'ah-grid',
  'ah-split',
  'ah-card',
  'ah-compare',
  'ah-callout',
  'ah-toolbar',
  'ah-empty',
  // Controls and marks.
  'ah-tabs',
  'ah-segmented',
  'ah-chip',
  'ah-badge',
  'ah-dot',
  'ah-btn-primary',
  'ah-btn-ghost',
  'ah-btn-danger',
  // Data display.
  'ah-table',
  'ah-detail',
  'ah-scroll-x',
  'ah-kpi-strip',
  'ah-stacked-bar',
  'ah-chart',
  'ah-chart-legend',
  // Text helpers.
  'ah-muted',
  'ah-mono',
  'ah-nowrap',
  // Tones.
  'ah-tone-active',
  'ah-tone-queued',
  'ah-tone-waiting',
  'ah-tone-warning',
  'ah-tone-error',
  'ah-tone-success',
  'ah-tone-paused',
  'ah-tone-skipped',
  'ah-tone-neutral',
  // The question layer.
  'ah-actions',
  'ah-start',
  'ah-missing-note',
  'ah-diff',
  'ah-annotation-layer',
  'ah-annotation-pin',
  'ah-annotation-note',
  'ah-file-ref',
  'ah-file-sidebar',
] as const;

export interface FeedbackPortableSubset {
  version: number;
  /** Elements a form's body may hold. */
  elements: string[];
  /** The document's frame, admitted only as the kit's page skeleton (below). */
  documentElements: string[];
  /** Attributes any admitted element may carry. */
  attributes: string[];
  /** Attributes only the named element may carry, beyond {@link attributes} (media). */
  elementAttributes: Record<string, string[]>;
  /** Enumerated attributes and their values (`preload`). */
  attributeValues: Record<string, string[]>;
  /** ARIA attributes (the states the kit styles, and a label) and their values. */
  aria: Record<string, string[] | null>;
  /** `role` values. */
  roles: string[];
  /** `input` types. */
  inputTypes: string[];
  /** The kit's classes; other `ah-` classes are not the kit's and are reported. */
  kitClasses: string[];
  /** Class names a kit class reads on its children (`ah-diff`'s lines, `num` cells). */
  kitChildClasses: string[];
  /**
   * The only stylesheet a portable page links, and the kit's helper script
   * (other scripts are inline or files of the content directory).
   */
  kitStylesheet: string;
  kitScript: string;
  /**
   * The safe vector subset of inline SVG (AFB-AREQ7; FastHTML Standard § 5).
   * Names are case-sensitive, as an HTML parser leaves them in the SVG
   * namespace (`clipPath`, `viewBox`).
   */
  svg: {
    /** Elements an `<svg>` may hold (the root included). */
    elements: string[];
    /** Attributes they may carry. A `url()` in a value may only name a fragment (`url(#clip)`). */
    attributes: string[];
    /**
     * Named so a client and an author see why: never admitted inside `<svg>`
     * (any element not in {@link elements} is outside the subset too).
     * `animate*` stands for every element whose name starts with `animate`.
     */
    forbidden: string[];
  };
  css: {
    /** Properties author CSS (a `<style>` element or a `style` attribute) may set. */
    properties: string[];
    /** Kit variables an author may set (a grid's column minimum, a frame's aspect). */
    customProperties: string[];
    /** The values `display` may take. */
    display: string[];
    /** Selectors: element, class and id, with descendant and child combinators. */
    selector: string;
  };
}

export const FEEDBACK_PORTABLE_SUBSET: Readonly<FeedbackPortableSubset> = Object.freeze({
  version: 2,
  elements: [
    // Text and structure.
    'div',
    'section',
    'header',
    'footer',
    'article',
    'aside',
    'main',
    'nav',
    'p',
    'h1',
    'h2',
    'h3',
    'h4',
    'h5',
    'h6',
    'span',
    'strong',
    'em',
    'b',
    'i',
    'small',
    'mark',
    'sub',
    'sup',
    'abbr',
    'time',
    'code',
    'kbd',
    'samp',
    'pre',
    'blockquote',
    'ul',
    'ol',
    'li',
    'dl',
    'dt',
    'dd',
    'hr',
    'br',
    'details',
    'summary',
    'figure',
    'figcaption',
    // Tables.
    'table',
    'caption',
    'thead',
    'tbody',
    'tfoot',
    'tr',
    'th',
    'td',
    // Media and links (audio and video: AFB-AREQ6/7; sources: files of the
    // content directory or data: URLs).
    'img',
    'audio',
    'video',
    'source',
    'a',
    // Inline vector graphics; what it holds is checked against svg below.
    'svg',
    // Author script (AFB-AREQ6): inline, or a file of the content directory.
    'script',
    // Controls.
    'form',
    'label',
    'fieldset',
    'legend',
    'input',
    'select',
    'option',
    'optgroup',
    'textarea',
    'button',
    'output',
    'progress',
    'meter',
    // Author CSS (checked against css below).
    'style',
  ],
  documentElements: ['html', 'head', 'body', 'meta', 'title', 'link'],
  attributes: [
    'name',
    'value',
    'type',
    'min',
    'max',
    'step',
    'low',
    'high',
    'optimum',
    'checked',
    'selected',
    'multiple',
    'disabled',
    'placeholder',
    'required',
    'rows',
    'cols',
    'maxlength',
    'id',
    'for',
    'class',
    'alt',
    'src',
    'href',
    'colspan',
    'rowspan',
    'open',
    'style',
    'title',
    'lang',
    'dir',
    'datetime',
    'width',
    'height',
    'tabindex',
    'data-ah-required',
    'data-ah-choice',
    'data-ah-submit',
    'data-ah-secondary',
    'data-ah-cancel',
    'data-ah-type',
    'data-ah-multiple',
    'data-ah-title',
    'data-ah-chart',
    'data-ah-annotatable',
  ],
  elementAttributes: {
    audio: ['controls', 'preload', 'muted', 'loop'],
    video: ['poster', 'controls', 'muted', 'loop', 'playsinline', 'autoplay'],
    source: [],
  },
  attributeValues: {
    preload: ['none', 'metadata', 'auto'],
  },
  aria: {
    'aria-selected': ['true', 'false'],
    'aria-pressed': ['true', 'false', 'mixed'],
    'aria-sort': ['ascending', 'descending', 'none', 'other'],
    'aria-expanded': ['true', 'false'],
    'aria-hidden': ['true', 'false'],
    'aria-label': null,
  },
  roles: [
    'tablist',
    'tab',
    'tabpanel',
    'group',
    'img',
    'note',
    'status',
    'region',
    'list',
    'listitem',
  ],
  inputTypes: [
    'text',
    'number',
    'range',
    'checkbox',
    'radio',
    'email',
    'url',
    'date',
    'search',
    'hidden',
  ],
  kitClasses: [...KIT_CLASSES],
  kitChildClasses: ['add', 'del', 'hunk', 'file', 'num'],
  kitStylesheet: '/api/v1/feedback-kit.css',
  kitScript: '/api/v1/feedback-client.js',
  svg: {
    elements: [
      'svg',
      'g',
      'defs',
      'clipPath',
      'rect',
      'line',
      'polyline',
      'polygon',
      'circle',
      'ellipse',
      'path',
      'text',
      'tspan',
    ],
    attributes: [
      // Frame.
      'viewBox',
      'preserveAspectRatio',
      'clipPathUnits',
      'xmlns',
      'width',
      'height',
      // Geometry.
      'x',
      'y',
      'x1',
      'y1',
      'x2',
      'y2',
      'cx',
      'cy',
      'r',
      'rx',
      'ry',
      'd',
      'points',
      'dx',
      'dy',
      // Paint and stroke.
      'fill',
      'stroke',
      'stroke-width',
      'stroke-linecap',
      'stroke-linejoin',
      'stroke-dasharray',
      'opacity',
      'fill-opacity',
      'stroke-opacity',
      'transform',
      'clip-path',
      // Text.
      'text-anchor',
      'dominant-baseline',
      'font-family',
      'font-size',
      'font-weight',
      // Identity and accessibility.
      'id',
      'class',
      'role',
      'aria-label',
      'aria-hidden',
    ],
    forbidden: [
      'script',
      'foreignObject',
      'animate*',
      'set',
      'filter',
      'image',
      'use',
      'a',
      'style',
      'on* attributes',
      'href',
      'xlink:href',
    ],
  },
  css: {
    properties: [
      'display',
      'flex',
      'flex-direction',
      'flex-wrap',
      'flex-grow',
      'flex-shrink',
      'flex-basis',
      'flex-flow',
      'grid-template-columns',
      'grid-template-rows',
      'grid-column',
      'grid-row',
      'grid-auto-flow',
      'gap',
      'row-gap',
      'column-gap',
      'align-items',
      'align-self',
      'justify-content',
      'justify-items',
      'margin',
      'margin-top',
      'margin-right',
      'margin-bottom',
      'margin-left',
      'padding',
      'padding-top',
      'padding-right',
      'padding-bottom',
      'padding-left',
      'border',
      'border-top',
      'border-right',
      'border-bottom',
      'border-left',
      'border-width',
      'border-style',
      'border-color',
      'width',
      'height',
      'min-width',
      'min-height',
      'max-width',
      'max-height',
      'color',
      'background-color',
      'border-radius',
      'font-size',
      'font-weight',
      'font-style',
      'text-align',
      'line-height',
    ],
    customProperties: ['--ah-grid-min', '--ah-aspect'],
    display: ['block', 'inline', 'flex', 'grid', 'none'],
    selector: 'element, class and id selectors, descendant and child combinators',
  },
} satisfies FeedbackPortableSubset);

/** The allowlist as the JSON file the build writes (assets/feedback-kit/feedback-portable-subset.json). */
export function feedbackPortableSubsetJson(): string {
  return `${JSON.stringify(FEEDBACK_PORTABLE_SUBSET, null, 2)}\n`;
}

export type PortableViolationKind =
  | 'element'
  | 'attribute'
  | 'class'
  | 'property'
  | 'value'
  | 'selector'
  | 'at-rule';

export interface PortableViolation {
  file: string;
  /** 1-based; 0 when the source does not say. */
  line: number;
  kind: PortableViolationKind;
  /** The element, attribute, class, property or selector that is outside the subset. */
  name: string;
  /** Why, when the name alone does not say (`script content`, `url()`, …). */
  detail?: string;
}

export interface PortableReport {
  conforms: boolean;
  violations: PortableViolation[];
}

export interface ValidateOptions {
  /** The file's path in the content directory (default `index.html`). */
  file?: string;
  /** The page's source, for line numbers. */
  source?: string;
  /** Stop after this many violations (default 50). */
  limit?: number;
}

/** The source with comments blanked (newlines kept), so tag counting skips them. */
function blankComments(source: string): string {
  return source.replace(/<!--[\s\S]*?-->/g, c => c.replace(/[^\n]/g, ' '));
}

/** Line of the `index`th `<tag` in `source` (document order), or 0. */
function lineOfTag(source: string, tag: string, index: number): number {
  const re = new RegExp(`<${tag}(?=[\\s/>])`, 'gi');
  let m: RegExpExecArray | null;
  let i = 0;
  while ((m = re.exec(source))) {
    if (i === index) return source.slice(0, m.index).split('\n').length;
    i++;
  }
  return 0;
}

/** The attributes the page skeleton's elements may carry (html and body: the general ones). */
const SKELETON_ATTRIBUTES: Record<string, Set<string>> = {
  head: new Set(),
  meta: new Set(['charset', 'name', 'content', 'http-equiv']),
  title: new Set(),
  link: new Set(['rel', 'href']),
};

/** The attributes a `script` may carry: its source, a classic or data type, and an id (a data block's). */
const SCRIPT_ATTRIBUTES = new Set(['src', 'type', 'id']);

/** `script` types a sandboxed page runs as a classic script, or keeps as data. */
const SCRIPT_TYPES = new Set(['', 'text/javascript', 'application/json']);

const SELECTOR_PART = /^(?:[a-z][a-z0-9-]*|\*)?(?:[.#][A-Za-z_-][\w-]*)*$/;

/** Whether one selector uses only element, class and id selectors and the two combinators. */
export function isPortableSelector(selector: string): boolean {
  const parts = selector
    .trim()
    .replace(/\s*>\s*/g, ' > ')
    .split(/\s+/)
    .filter(part => part !== '>');
  return parts.length > 0 && parts.every(part => part !== '' && SELECTOR_PART.test(part));
}

/** The declarations of a rule body or a style attribute: `[property, value]`. */
function declarations(body: string): Array<[string, string]> {
  const out: Array<[string, string]> = [];
  let depth = 0;
  let start = 0;
  const push = (text: string) => {
    const colon = text.indexOf(':');
    if (colon < 0) {
      if (text.trim()) out.push([text.trim(), '']);
      return;
    }
    out.push([text.slice(0, colon).trim().toLowerCase(), text.slice(colon + 1).trim()]);
  };
  for (let i = 0; i < body.length; i++) {
    const ch = body[i];
    if (ch === '(') depth++;
    else if (ch === ')') depth = Math.max(0, depth - 1);
    else if (ch === ';' && depth === 0) {
      push(body.slice(start, i));
      start = i + 1;
    }
  }
  push(body.slice(start));
  return out.filter(([name]) => name !== '');
}

/** Why a declaration is outside the subset, or null when it is inside. */
function declarationProblem(
  subset: Readonly<FeedbackPortableSubset>,
  property: string,
  value: string,
): { kind: PortableViolationKind; name: string; detail?: string } | null {
  const custom = property.startsWith('--');
  if (
    custom
      ? !subset.css.customProperties.includes(property)
      : !subset.css.properties.includes(property)
  ) {
    return { kind: 'property', name: property };
  }
  const v = value.replace(/!important\s*$/i, '').trim();
  for (const m of v.matchAll(/var\(\s*(--[\w-]+)/g)) {
    if (!m[1]!.startsWith('--ah-'))
      return { kind: 'value', name: property, detail: `var(${m[1]})` };
  }
  const fn = /\b(url|expression|image-set|attr|element|env)\s*\(/i.exec(v);
  if (fn) return { kind: 'value', name: property, detail: `${fn[1]!.toLowerCase()}()` };
  if (property === 'display' && !subset.css.display.includes(v.toLowerCase())) {
    return { kind: 'value', name: property, detail: v };
  }
  return null;
}

interface StyleSheetProblem {
  offset: number;
  kind: PortableViolationKind;
  name: string;
  detail?: string;
}

/** The problems of a `<style>` element's text, with each one's offset in it. */
function styleSheetProblems(
  subset: Readonly<FeedbackPortableSubset>,
  css: string,
): StyleSheetProblem[] {
  const text = css.replace(/\/\*[\s\S]*?\*\//g, c => c.replace(/[^\n]/g, ' '));
  const problems: StyleSheetProblem[] = [];
  let i = 0;
  while (i < text.length) {
    const open = text.indexOf('{', i);
    if (open < 0) {
      const rest = text.slice(i).trim();
      if (rest.startsWith('@')) {
        problems.push({ offset: i, kind: 'at-rule', name: rest.split(/[\s;]/)[0]! });
      }
      break;
    }
    const prelude = text.slice(i, open);
    const preludeStart = i + (prelude.length - prelude.trimStart().length);
    // A statement at-rule before the block (`@import url(x);`).
    const statements = prelude.split(';');
    for (const statement of statements.slice(0, -1)) {
      if (statement.trim().startsWith('@')) {
        problems.push({
          offset: preludeStart,
          kind: 'at-rule',
          name: statement.trim().split(/\s/)[0]!,
        });
      }
    }
    const head = statements[statements.length - 1]!.trim();
    let depth = 1;
    let close = open + 1;
    while (close < text.length && depth > 0) {
      if (text[close] === '{') depth++;
      else if (text[close] === '}') depth--;
      close++;
    }
    const body = text.slice(open + 1, close - 1);
    if (head.startsWith('@')) {
      problems.push({ offset: preludeStart, kind: 'at-rule', name: head.split(/[\s{]/)[0]! });
    } else {
      for (const selector of head.split(',')) {
        if (!isPortableSelector(selector)) {
          problems.push({ offset: preludeStart, kind: 'selector', name: selector.trim() });
        }
      }
      for (const [property, value] of declarations(body)) {
        const problem = declarationProblem(subset, property, value);
        if (problem) problems.push({ offset: open + 1 + body.indexOf(property), ...problem });
      }
    }
    i = close;
  }
  return problems;
}

/** Whether `href` stays where a native client can follow it: not script, not a data document. */
function linkProblem(href: string): string | null {
  const scheme = /^\s*([a-z][a-z0-9+.-]*):/i.exec(href)?.[1]?.toLowerCase();
  if (scheme === 'javascript' || scheme === 'vbscript' || scheme === 'data')
    return `${scheme}: URL`;
  return null;
}

/**
 * Whether `src` is a file of the content directory, or a `data:` URL of one
 * of the `dataTypes` media types (`image/`, `audio/`, `video/`, …; none for a
 * script). Anything with a scheme (`https:`, `javascript:`), a
 * protocol-relative (`//host`) or root-relative (`/x`) path, or a `..` step is
 * outside it: a native client resolves sources against the content directory
 * only, and the form's CSP forbids CDNs.
 */
function contentSourceProblem(src: string, dataTypes: readonly string[]): string | null {
  const s = src.trim();
  if (s === '') return 'empty source';
  const data = /^data:([a-z]+\/)/i.exec(s);
  if (data) {
    return dataTypes.includes(data[1]!.toLowerCase())
      ? null
      : 'not a file of the content directory';
  }
  if (/^[a-z][a-z0-9+.-]*:/i.test(s) || s.startsWith('//') || s.startsWith('/')) {
    return 'not a file of the content directory';
  }
  if (s.split(/[/?#\\]/).includes('..')) return 'leaves the content directory';
  return null;
}

const SVG_NS = 'http://www.w3.org/2000/svg';

/** What a media element's `src` may be a `data:` URL of. */
const MEDIA_DATA_TYPES: Record<string, readonly string[]> = {
  img: ['image/'],
  audio: ['audio/'],
  video: ['video/'],
  source: ['audio/', 'video/'],
};

/** A script's `src` is a file of the content directory, never a `data:` URL. */
const SCRIPT_DATA_TYPES: readonly string[] = [];

/** The media elements a `source` may sit in. */
const SOURCE_PARENTS = new Set(['audio', 'video']);

/**
 * Why an element inside `<svg>` is outside the safe vector subset, or null.
 * An HTML parser puts everything under `<svg>` in the SVG namespace until a
 * `foreignObject` or an HTML breakout tag, so this sees each SVG element.
 */
function svgElementProblem(subset: Readonly<FeedbackPortableSubset>, tag: string): string | null {
  if (subset.svg.elements.includes(tag)) return null;
  const forbidden =
    subset.svg.forbidden.includes(tag) ||
    (tag.startsWith('animate') && subset.svg.forbidden.includes('animate*'));
  return forbidden ? 'forbidden in svg' : 'not in the safe SVG subset';
}

/** Why an SVG attribute is outside the subset, or null. Names are case-sensitive. */
function svgAttributeProblem(
  subset: Readonly<FeedbackPortableSubset>,
  name: string,
  value: string,
): { name: string; detail?: string } | null {
  if (/^on/i.test(name)) return { name, detail: 'event handler' };
  if (!subset.svg.attributes.includes(name)) {
    return /^(?:xlink:)?href$/i.test(name) ? { name, detail: 'external reference' } : { name };
  }
  if (name === 'role' && !subset.roles.includes(value)) return { name, detail: value };
  if (name in subset.aria) {
    const values = subset.aria[name];
    if (values && !values.includes(value)) return { name, detail: value };
  }
  // The namespace declaration is the one value that is a URL: only SVG's own.
  if (name === 'xmlns') return value === SVG_NS ? null : { name, detail: value };
  // Paint and clip references may name a fragment of this page, nothing else.
  for (const m of value.matchAll(/url\(\s*(['"]?)([^'")]*)\1\s*\)/gi)) {
    if (!m[2]!.startsWith('#')) return { name, detail: 'url() outside the page' };
  }
  // No allowed attribute takes a URL; one that holds a scheme is a smuggled reference.
  if (name !== 'aria-label' && /\b(?:javascript|vbscript|data|https?):/i.test(value)) {
    return { name, detail: 'URL' };
  }
  return null;
}

/**
 * Validates one page of a question form against the portable subset.
 * `doc` is the page parsed (DOMParser or jsdom, scripts not run).
 */
export function validatePortableForm(
  doc: Document,
  options: ValidateOptions = {},
  subset: Readonly<FeedbackPortableSubset> = FEEDBACK_PORTABLE_SUBSET,
): PortableReport {
  const file = options.file ?? 'index.html';
  const limit = options.limit ?? 50;
  const source = options.source === undefined ? undefined : blankComments(options.source);
  const violations: PortableViolation[] = [];
  const seenTags = new Map<string, number>();
  const kitClasses = new Set(subset.kitClasses);
  const attributes = new Set(subset.attributes);
  const elements = new Set(subset.elements);

  const report = (
    el: Element | null,
    index: number,
    v: Omit<PortableViolation, 'file' | 'line'>,
  ) => {
    if (violations.length >= limit) return;
    const tag = el?.localName ?? '';
    const line = source && el ? lineOfTag(source, tag, index) : 0;
    violations.push({ file, line, ...v });
  };

  // A script: inline, the kit's helper, or a file of the content directory;
  // never an external URL. Its text is the author's and is not checked.
  const scriptProblems = (el: Element, index: number) => {
    for (const attr of [...el.attributes]) {
      if (!SCRIPT_ATTRIBUTES.has(attr.name.toLowerCase())) {
        report(el, index, { kind: 'attribute', name: attr.name.toLowerCase() });
      }
    }
    const type = (el.getAttribute('type') ?? '').trim().toLowerCase();
    if (!SCRIPT_TYPES.has(type)) {
      report(el, index, { kind: 'attribute', name: 'type', detail: type });
    }
    const src = el.getAttribute('src');
    if (src === null || src === subset.kitScript) return;
    const problem = contentSourceProblem(src, SCRIPT_DATA_TYPES);
    if (problem) {
      report(el, index, { kind: 'element', name: 'script', detail: `src ${src}: ${problem}` });
    }
  };

  const all = doc.documentElement
    ? [doc.documentElement, ...doc.documentElement.querySelectorAll('*')]
    : [];
  // An SVG element reported as outside the subset: its content is not read
  // (a `foreignObject`'s HTML, a `script`'s text), one violation says it all.
  const dropped: Element[] = [];
  for (const el of all) {
    const tag = el.localName;
    const index = seenTags.get(tag) ?? 0;
    seenTags.set(tag, index + 1);
    if (dropped.some(root => root.contains(el))) continue;
    const inHead = el.closest('head') !== null;

    // Inline vector graphics (AFB-AREQ7). Checked before the skeleton, whose
    // `script` and `title` would otherwise claim an SVG element of that name.
    // The `<svg>` root itself is an admitted body element.
    if (el.namespaceURI === SVG_NS) {
      const inSvg = el.parentElement?.namespaceURI === SVG_NS;
      const problem = inSvg || tag !== 'svg' ? svgElementProblem(subset, tag) : null;
      if (problem || (tag === 'svg' && !inSvg && (inHead || !elements.has('svg')))) {
        report(el, index, { kind: 'element', name: tag, ...(problem ? { detail: problem } : {}) });
        dropped.push(el);
        continue;
      }
      for (const attr of [...el.attributes]) {
        const bad = svgAttributeProblem(subset, attr.name, attr.value);
        if (bad) report(el, index, { kind: 'attribute', ...bad });
      }
      for (const cls of el.classList) {
        if (cls.startsWith('ah-') && !kitClasses.has(cls))
          report(el, index, { kind: 'class', name: cls });
      }
      continue;
    }
    // HTML inside an svg (an HTML breakout ends the svg, so this is a
    // foreignObject's content, already dropped, or a parser quirk).
    if (el.parentElement?.namespaceURI === SVG_NS) {
      report(el, index, { kind: 'element', name: tag, detail: 'HTML inside svg' });
      dropped.push(el);
      continue;
    }

    // The page skeleton: html, head, body, and in the head the charset and
    // viewport, a title, the kit's stylesheet and its helper.
    if (subset.documentElements.includes(tag)) {
      if (tag === 'link') {
        const ok =
          el.getAttribute('rel') === 'stylesheet' &&
          el.getAttribute('href') === subset.kitStylesheet;
        if (!ok)
          report(el, index, {
            kind: 'element',
            name: 'link',
            detail: el.getAttribute('href') ?? '',
          });
      } else if ((tag === 'meta' || tag === 'title') && !inHead) {
        report(el, index, { kind: 'element', name: tag });
      }
      const allowed = SKELETON_ATTRIBUTES[tag] ?? attributes;
      for (const attr of [...el.attributes]) {
        if (!allowed.has(attr.name.toLowerCase())) {
          report(el, index, { kind: 'attribute', name: attr.name.toLowerCase() });
        }
      }
      continue;
    }
    if (inHead && tag !== 'style' && tag !== 'script') {
      report(el, index, { kind: 'element', name: tag });
      continue;
    }
    if (!elements.has(tag)) {
      report(el, index, { kind: 'element', name: tag });
      continue;
    }

    if (tag === 'script') {
      scriptProblems(el, index);
      continue;
    }

    for (const attr of [...el.attributes]) {
      const name = attr.name.toLowerCase();
      if (name === 'role') {
        if (!subset.roles.includes(attr.value))
          report(el, index, { kind: 'attribute', name, detail: attr.value });
      } else if (name.startsWith('aria-')) {
        if (!(name in subset.aria)) {
          report(el, index, { kind: 'attribute', name });
        } else {
          const values = subset.aria[name];
          if (values && !values.includes(attr.value)) {
            report(el, index, { kind: 'attribute', name, detail: attr.value });
          }
        }
      } else if (!attributes.has(name) && !subset.elementAttributes[tag]?.includes(name)) {
        report(el, index, { kind: 'attribute', name });
      } else if (name in subset.attributeValues) {
        if (!subset.attributeValues[name]!.includes(attr.value.toLowerCase()))
          report(el, index, { kind: 'attribute', name, detail: attr.value });
      }
    }

    // Other classes are the author's (styled by its own portable CSS); an
    // `ah-` class the kit does not define (a renamed one) has no mapping.
    for (const cls of el.classList) {
      if (cls.startsWith('ah-') && !kitClasses.has(cls))
        report(el, index, { kind: 'class', name: cls });
    }

    if (tag === 'input') {
      const type = (el.getAttribute('type') ?? 'text').toLowerCase();
      if (!subset.inputTypes.includes(type))
        report(el, index, { kind: 'attribute', name: 'type', detail: type });
    }
    if (tag === 'button') {
      const type = (el.getAttribute('type') ?? 'submit').toLowerCase();
      if (type !== 'button' && type !== 'submit')
        report(el, index, { kind: 'attribute', name: 'type', detail: type });
    }
    const dataTypes = MEDIA_DATA_TYPES[tag];
    if (dataTypes && (tag === 'img' || tag === 'source' || el.hasAttribute('src'))) {
      // An img or a source needs its file; audio and video may take theirs
      // from their source children.
      const problem = contentSourceProblem(el.getAttribute('src') ?? '', dataTypes);
      if (problem) report(el, index, { kind: 'attribute', name: 'src', detail: problem });
    }
    if (tag === 'video' && el.hasAttribute('poster')) {
      const problem = contentSourceProblem(el.getAttribute('poster') ?? '', ['image/']);
      if (problem) report(el, index, { kind: 'attribute', name: 'poster', detail: problem });
    }
    if (tag === 'source' && !SOURCE_PARENTS.has(el.parentElement?.localName ?? '')) {
      report(el, index, { kind: 'element', name: 'source', detail: 'outside audio or video' });
    }
    if (tag === 'a') {
      const problem = linkProblem(el.getAttribute('href') ?? '');
      if (problem) report(el, index, { kind: 'attribute', name: 'href', detail: problem });
    }
    const style = el.getAttribute('style');
    if (style !== null) {
      for (const [property, value] of declarations(style)) {
        const problem = declarationProblem(subset, property, value);
        if (problem) report(el, index, problem);
      }
    }
    if (tag === 'style') {
      const css = el.textContent ?? '';
      const start = source && lineOfTag(source, 'style', index);
      for (const problem of styleSheetProblems(subset, css)) {
        if (violations.length >= limit) break;
        // The line inside the style element: its tag's line plus the newlines before the problem.
        const line = start ? start + css.slice(0, problem.offset).split('\n').length - 1 : 0;
        violations.push({
          file,
          line,
          kind: problem.kind,
          name: problem.name,
          ...(problem.detail ? { detail: problem.detail } : {}),
        });
      }
    }
  }
  return { conforms: violations.length === 0, violations };
}
