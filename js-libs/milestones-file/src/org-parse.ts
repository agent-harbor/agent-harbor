/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Iterative driver for the `orga` org-mode parser.
 *
 * WHY THIS FILE EXISTS
 * ====================
 * `orga`'s own `parse()` drives its rule table with a function that calls
 * itself once per token — `advance()` in `orga/dist/parse/index.js`, where
 * every recursive call sits in tail position and JavaScript has no tail-call
 * elimination. Recursion depth therefore grows with the SIZE OF THE DOCUMENT,
 * not with its nesting, so a large enough file blows the stack no matter how
 * shallow its headline tree is:
 *
 *   $ ah implement --dry-run specs/Public/ah-workflow-commands.milestones.org
 *   Error in rigid implement loop: Maximum call stack size exceeded
 *
 * The threshold sat near 95 KB, which put most real campaign files in
 * `specs/Public/` over it. `node --stack-size=4000` does not move it, because
 * a limit that has to be raised per file size is not a bound at all.
 *
 * WHAT THIS FILE DOES
 * ===================
 * It reuses orga's tokenizer, context and every one of its rule actions
 * VERBATIM, and replaces only the driver: the `return advance()` tail calls
 * become `continue` in a loop, so the driver runs in constant stack depth.
 * Nothing about the grammar changes, which is the point — this is a mechanical
 * transformation of the same state machine, so the AST it produces is the AST
 * orga produces, byte for byte, on every file orga could already parse.
 *
 * The one-to-one correspondence with upstream is deliberate and worth keeping:
 * if `orga` is ever upgraded, diff its `parser()` against `advance()` below.
 *
 * @see js-libs/milestones-file/tests/org-parse.test.ts — pins the equivalence
 * @see specs/Public/ah-workflow-commands.milestones.org — M28
 */

import { withDefault } from 'orga/dist/options.js';
import { tokenize } from 'orga/dist/tokenize/index.js';
import { createContext } from 'orga/dist/parse/context.js';
import { test } from 'orga/dist/parse/index.js';
import { isPhrasingContent } from 'orga/dist/utils.js';
import block from 'orga/dist/parse/block.js';
import footnote from 'orga/dist/parse/footnote.js';
import keyword from 'orga/dist/parse/keyword.js';
import latex from 'orga/dist/parse/latex.js';
import list from 'orga/dist/parse/list.js';
import paragraph from 'orga/dist/parse/paragraph.js';
import section from 'orga/dist/parse/section.js';
import table from 'orga/dist/parse/table.js';

type Handler = { name: string; rules: Array<{ test: unknown; action: unknown }> };

/**
 * orga's root rule table, copied verbatim from `orga/dist/parse/index.js`.
 *
 * The actions are the imported upstream implementations, so the only thing
 * reproduced here is the dispatch order.
 */
const main: Handler = {
  name: 'main',
  rules: [
    {
      test: 'emptyLine',
      action: function (_: any, context: any) {
        const { consume, exit } = context;
        context.attributes = {};
        exit('footnote', false);
        consume();
      },
    },
    { test: 'newline', action: (_: any, { discard }: any) => discard() },
    { test: 'stars', action: section },
    { test: 'keyword', action: keyword },
    { test: 'list.item.bullet', action: list },
    { test: 'block.begin', action: block },
    { test: 'latex.begin', action: latex },
    { test: /^table\./, action: table },
    {
      test: 'hr',
      action: (token: any, { lexer, push }: any) => {
        lexer.eat();
        push(token);
      },
    },
    { test: isPhrasingContent, action: paragraph },
    { test: 'footnote.label', action: footnote },
    // catch all
    {
      test: /.*/,
      action: (_: any, { lexer }: any) => {
        lexer.eat();
      },
    },
    { test: 'EOF', action: () => 'break' },
  ],
};

/**
 * The stack-safe equivalent of `orga`'s `parser()`.
 *
 * Every `return advance()` in upstream becomes `continue advancing` here; every
 * other branch is byte-identical to upstream's.
 */
function makeIterativeParser(lexer: any, options: any): { parse: () => any } {
  const context: any = createContext(lexer, options);
  const end = lexer.toOffset(options.range?.end || Infinity);
  const handlerStack: Handler[] = [main];

  function handler(): Handler | undefined {
    return handlerStack.length > 0 ? handlerStack[handlerStack.length - 1] : undefined;
  }

  let lexerLocation = lexer.save();
  let maxStaleIterations = 10;

  function finish(): any {
    context.exitTo('document');
    context.exit('document');
    // align the end position
    context.tree.position.end = lexer.toPoint(lexer.now);
    return context.tree;
  }

  /**
   * One "advance" of upstream's state machine, run to completion in a loop.
   *
   * Returns either the finished document, or — exactly as upstream does — the
   * offset at which a top-level block ended, which `parse()` below trampolines.
   */
  function advance(): any {
    advancing: for (;;) {
      const current = handler();
      if (!current && lexer.now >= end) {
        return finish();
      }
      // prevent infinite loop
      if (maxStaleIterations === 0) {
        throw new Error(`it's stuck. \n${context.state}`);
      }

      let nothingMatches = true;
      // `current` may be undefined here only when `lexer.now < end`, which is
      // upstream's behaviour too (it dereferences `handler()` unconditionally).
      for (const { test: _test, action } of (current as Handler).rules) {
        const token = lexer.peek();
        const predicates = Array.isArray(_test) ? _test : [_test];
        if (!predicates.some((p: any) => test(token as any, p))) continue;
        nothingMatches = false;
        if (typeof action !== 'function') {
          handlerStack.push(action as Handler);
          continue advancing;
        }
        const control = (action as (t: any, c: any) => any)(token, context);
        if (typeof control === 'object') {
          handlerStack.push(control as Handler);
          continue advancing;
        }
        if (control === 'break') {
          handlerStack.pop();
          // return the offset if the block is finished
          if (lexer.peek() && context.parent.type === 'document') {
            return lexer.peek().position.start.offset;
          }
          continue advancing;
        }
        if (control === 'next') {
          continue;
        }
        break;
      }

      if (nothingMatches) {
        handlerStack.pop();
        continue advancing;
      }

      if (lexer.save() === lexerLocation) {
        maxStaleIterations -= 1;
      } else {
        lexerLocation = lexer.save();
        maxStaleIterations = 10;
      }
    }
  }

  return {
    parse() {
      for (;;) {
        const tree = advance();
        if (typeof tree === 'number') continue;
        return tree;
      }
    },
  };
}

/** Parse one self-contained string with the stack-safe driver. */
function parseWhole(text: string, options: Record<string, unknown>): any {
  const { range, ...rest } = withDefault(options as any) as any;
  const start = range?.start;
  const lexer = tokenize(text, {
    ...rest,
    range: start ? { start, end: Infinity } : undefined,
  } as any);
  return makeIterativeParser(lexer, { ...rest, range }).parse();
}

// =============================================================================
// Chunked parsing
// =============================================================================
// The stack fix above makes a large file PARSE. It does not make it parse
// QUICKLY, and the reason is a second size-dependent cost in the same
// dependency chain: `text-kit`'s reader answers every regex match by copying
// the text from the cursor to the END OF THE RANGE it was created with, and
// orga's tokenizer tries about a dozen such regexes per token. With the whole
// document as the range that is O(size) work per token, i.e. quadratic overall
// — 4.2 s for this campaign's 450 KB file, and over four MINUTES for a file ten
// times that.
//
// The range is fixed when the reader is built, so the only way to bound it from
// outside the dependency is to hand the tokenizer a smaller document. Org gives
// a natural, exact boundary for that: a headline can only ever start a new
// section, so the text between one headline and the next is parseable on its
// own and yields the same nodes it would yield in place. We split there, parse
// each piece, translate the piece-local positions back to absolute ones through
// the whole document's line index, and re-nest the sections by level.
//
// The result is linear in file size with a constant set by the largest section
// rather than by the file, and — because the pieces are exactly the sections
// orga would have produced anyway — byte-identical to orga's own AST. The test
// suite pins that identity against orga itself on every `.milestones.org` in
// `specs/Public/` that orga can still parse.

/** A `^\*+[ \t]` headline line: where a chunk starts. */
interface Boundary {
  offset: number;
  level: number;
}

/**
 * Offsets of every headline line in `text`.
 *
 * Deliberately blind to `#+begin_…`/`#+end_…` blocks, because orga is too: its
 * block handler answers a `stars` token by RESTORING the lexer and re-reading
 * the block opener as plain text (`orga/dist/parse/block.js`), so a headline
 * inside a block aborts the block there as well. Skipping block bodies here
 * would make this splitter disagree with the parser it is feeding.
 */
function headlineBoundaries(text: string): Boundary[] {
  const boundaries: Boundary[] = [];
  const pattern = /^(\*+)[ \t]/gm;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    boundaries.push({ offset: match.index, level: (match[1] as string).length });
    // Continue from the end of the matched line start; `gm` already advances.
  }
  return boundaries;
}

/**
 * Start offset of every line, for offset → Point translation.
 *
 * Mirrors `text-kit`'s `core()`, which derives its line table from
 * `text.split(/^/gm)` — so a trailing newline does NOT open a further line.
 */
function lineStarts(text: string): number[] {
  const starts = [0];
  for (let i = 0; i + 1 < text.length; i++) {
    if (text.charCodeAt(i) === 10 /* \n */) starts.push(i + 1);
  }
  return starts;
}

interface Point {
  line: number;
  column: number;
  offset: number;
}

/**
 * The absolute `Point` for an offset, reproducing `text-kit`'s `core.toPoint`
 * (including its end-of-file special case) so translated positions are the
 * positions a whole-document parse would have produced.
 */
function makeToPoint(text: string, starts: number[]): (offset: number) => Point {
  const eof = (): Point => {
    const lastStart = starts[starts.length - 1] as number;
    return { line: starts.length, column: text.length - lastStart + 1, offset: text.length };
  };
  return (offset: number): Point => {
    if (offset <= 0) return { line: 1, column: 1, offset: 0 };
    if (offset >= text.length) return eof();
    // Binary search for the last line start <= offset.
    let lo = 0;
    let hi = starts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if ((starts[mid] as number) <= offset) lo = mid;
      else hi = mid - 1;
    }
    return { line: lo + 1, column: offset - (starts[lo] as number) + 1, offset };
  };
}

/**
 * Rewrite every position in a chunk's AST from chunk-local to absolute.
 *
 * Iterative on purpose: this walk must not reintroduce the depth problem the
 * driver above just removed.
 */
function translatePositions(nodes: any[], base: number, toPoint: (offset: number) => Point): void {
  const stack: any[] = [...nodes];
  while (stack.length > 0) {
    const node = stack.pop();
    if (!node || typeof node !== 'object') continue;
    const position = node.position;
    if (position) {
      // Build a fresh position rather than mutating: chunk nodes may share
      // point objects, and mutation would translate a shared point twice.
      node.position = {
        start: toPoint((position.start?.offset ?? 0) + base),
        end: toPoint((position.end?.offset ?? 0) + base),
      };
    }
    const children = node.children;
    if (Array.isArray(children)) {
      for (const child of children) stack.push(child);
    }
  }
}

/** Offset just past the newline that terminates the line starting at `from`. */
function lineEndAfter(text: string, from: number): number {
  const newline = text.indexOf('\n', from);
  return newline === -1 ? text.length : newline + 1;
}

/**
 * Drop the lookahead headline's nodes, wherever the parse nested them.
 *
 * Everything at or past `limit` belongs to the next chunk; nothing that starts
 * before it can be affected, because the headline token closes whatever was
 * open at exactly that offset — which is what the whole-document parse does too.
 */
function pruneBeyond(nodes: any[], limit: number): any[] {
  const kept = nodes.filter(node => (node.position?.start?.offset ?? 0) < limit);
  const stack: any[] = [...kept];
  while (stack.length > 0) {
    const node = stack.pop();
    if (!Array.isArray(node?.children)) continue;
    node.children = node.children.filter(
      (child: any) => (child.position?.start?.offset ?? 0) < limit,
    );
    for (const child of node.children) stack.push(child);
  }
  return kept;
}

/** orga's `addProp` accumulation, applied across chunk documents. */
function mergeProperty(properties: Record<string, unknown>, key: string, value: unknown): void {
  const existing = properties[key];
  if (existing === undefined) {
    properties[key] = value;
    return;
  }
  if (Array.isArray(existing)) {
    existing.push(value);
    return;
  }
  properties[key] = [existing, value];
}

/**
 * Drop-in replacement for `orga`'s `parse()`.
 *
 * Same signature, same AST — no recursion proportional to input size, and no
 * per-token cost proportional to input size either.
 */
export function parse(text: string, options: Record<string, unknown> = {}): unknown {
  // A caller-supplied range means the caller is parsing a slice already; leave
  // that path exactly as upstream has it.
  if (options['range'] !== undefined) {
    return parseWhole(text, options);
  }

  const boundaries = headlineBoundaries(text);
  if (boundaries.length === 0) {
    return parseWhole(text, options);
  }

  const starts = lineStarts(text);
  const toPoint = makeToPoint(text, starts);

  const properties: Record<string, unknown> = {};
  const children: any[] = [];
  const sectionStack: any[] = [];

  const appendNode = (node: any): void => {
    if (sectionStack.length > 0) {
      (sectionStack[sectionStack.length - 1] as any).children.push(node);
    } else {
      children.push(node);
    }
  };

  const openSection = (section: any, index: number): void => {
    const level = section.level as number;
    while (
      sectionStack.length > 0 &&
      (sectionStack[sectionStack.length - 1].level as number) >= level
    ) {
      sectionStack.pop();
    }
    appendNode(section);
    sectionStack.push(section);
    // A section runs to the next headline at its own level or above — NOT to
    // the next headline of any level, which is where its chunk stopped.
    let end = text.length;
    for (let next = index + 1; next < boundaries.length; next++) {
      if ((boundaries[next] as Boundary).level <= level) {
        end = (boundaries[next] as Boundary).offset;
        break;
      }
    }
    section.position = { start: section.position.start, end: toPoint(end) };
  };

  const consumeChunk = (base: number, limit: number, boundaryIndex: number): void => {
    if (limit <= base) return;
    // A chunk is parsed with the FOLLOWING headline line still attached, then
    // that headline's nodes are pruned. Without it the chunk's last line would
    // be its end-of-file, and text-kit reports a final blank line differently
    // from an interior one — the trailing `newline` token would go missing and
    // the last `emptyLine` would gain a character. One line of lookahead makes
    // the piece indistinguishable from the same text parsed in place.
    const lookahead = limit < text.length ? lineEndAfter(text, limit) : text.length;
    const chunk = parseWhole(text.slice(base, lookahead), options);
    for (const [key, value] of Object.entries(chunk.properties ?? {})) {
      mergeProperty(properties, key, value);
    }
    translatePositions(chunk.children ?? [], base, toPoint);
    const top = pruneBeyond(chunk.children ?? [], limit);
    for (const child of top) {
      if (child.type === 'section') openSection(child, boundaryIndex);
      else appendNode(child);
    }
  };

  // Everything before the first headline: keywords, the `#+TITLE:` among them.
  consumeChunk(0, (boundaries[0] as Boundary).offset, -1);

  for (let i = 0; i < boundaries.length; i++) {
    const base = (boundaries[i] as Boundary).offset;
    const limit = i + 1 < boundaries.length ? (boundaries[i + 1] as Boundary).offset : text.length;
    consumeChunk(base, limit, i);
  }

  return {
    type: 'document',
    properties,
    children,
    position: { start: { line: 1, column: 1, offset: 0 }, end: toPoint(text.length) },
  };
}
