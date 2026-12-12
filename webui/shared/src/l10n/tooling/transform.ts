// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The build-time half of the source-text message form (specs/Localization.md
 * § Message API, L10N-AREQ2): finds `` t`…` ``, `` t({ ctx, comment, id, vars })`…` ``
 * and `tn("…", "…", { count })` in a TypeScript source and rewrites each into a
 * call that constructs a `Msg` with its namespace, catalog ID, English
 * MessageFormat 2 source and arguments.
 *
 * The build fails (a thrown `L10nSourceError`) on a tag whose strings are not
 * static, an interpolation that is not a bare identifier, a malformed option,
 * and, through a `KeyRegistry` shared by the build, two literals whose keys
 * collide. Every rewritten literal is returned, for extraction.
 */

import * as ts from 'typescript';

import { idKey, literalKey, pluralKey, spell } from './keys';

/** A message the source names by its text. */
export type Literal = {
  /** Catalog ID: `t-` and the key's spelling. */
  id: string;
  key: bigint;
  ctx?: string;
  comment?: string;
  explicitId?: string;
  /** The text a translator reads: `${name}` written as `{$name}`. */
  text: string;
  plural?: string;
  /** The English MessageFormat 2 source. */
  source: string;
  location: string;
};

/** A source-text call the build refuses. */
export class L10nSourceError extends Error {}

/**
 * Keys seen by one build. A key registered twice with a different identity
 * (context and text, or explicit id) fails the build with both sites named.
 * `keyMask` exists for tests that force a collision (l10n_ts_compile_errors).
 */
export class KeyRegistry {
  private readonly seen = new Map<bigint, { identity: string; location: string }>();
  constructor(private readonly keyMask: bigint = (1n << 64n) - 1n) {}

  register(literal: Literal): void {
    const key = literal.key & this.keyMask;
    const identity = JSON.stringify([
      literal.explicitId ?? null,
      literal.ctx ?? '',
      literal.text,
      literal.plural ?? null,
    ]);
    const previous = this.seen.get(key);
    if (previous !== undefined && previous.identity !== identity) {
      throw new L10nSourceError(
        `key collision: ${literal.location} and ${previous.location} hash to ${spell(key)} ` +
          `but their texts differ (${identity} vs ${previous.identity})`,
      );
    }
    if (previous === undefined) this.seen.set(key, { identity, location: literal.location });
  }
}

/** MessageFormat 2 escaping of literal text inside a pattern. */
function escapeMf2(text: string): string {
  return text.replace(/[\\{}|]/g, c => `\\${c}`);
}

type Options = { ctx?: string; comment?: string; id?: string; vars: string[] };

function stringOption(prop: ts.PropertyAssignment, sf: ts.SourceFile): string {
  if (
    ts.isStringLiteral(prop.initializer) ||
    ts.isNoSubstitutionTemplateLiteral(prop.initializer)
  ) {
    return prop.initializer.text;
  }
  throw new L10nSourceError(
    `${where(prop, sf)}: \`${prop.name.getText(sf)}\` takes a string literal`,
  );
}

function where(node: ts.Node, sf: ts.SourceFile): string {
  const { line, character } = sf.getLineAndCharacterOfPosition(node.getStart(sf));
  return `${sf.fileName}:${line + 1}:${character + 1}`;
}

function parseOptions(arg: ts.Expression | undefined, sf: ts.SourceFile): Options {
  const options: Options = { vars: [] };
  if (arg === undefined) return options;
  if (!ts.isObjectLiteralExpression(arg)) {
    throw new L10nSourceError(`${where(arg, sf)}: t(…) takes an object literal of options`);
  }
  for (const prop of arg.properties) {
    const name = prop.name?.getText(sf);
    if (
      name === 'vars' &&
      ts.isPropertyAssignment(prop) &&
      ts.isObjectLiteralExpression(prop.initializer)
    ) {
      for (const v of prop.initializer.properties) {
        if (ts.isShorthandPropertyAssignment(v) || ts.isPropertyAssignment(v))
          options.vars.push(v.name.getText(sf));
        else throw new L10nSourceError(`${where(v, sf)}: vars takes name: value pairs`);
      }
    } else if (
      (name === 'ctx' || name === 'comment' || name === 'id') &&
      ts.isPropertyAssignment(prop)
    ) {
      options[name] = stringOption(prop, sf);
    } else {
      throw new L10nSourceError(
        `${where(prop, sf)}: unknown t(…) option \`${name}\` (ctx, comment, id, vars)`,
      );
    }
  }
  return options;
}

/** The pieces of a template: its text and its bare-identifier interpolations. */
function templatePieces(
  template: ts.TemplateLiteral,
  sf: ts.SourceFile,
): { text: string; source: string; names: string[] } {
  if (ts.isNoSubstitutionTemplateLiteral(template)) {
    return { text: template.text, source: escapeMf2(template.text), names: [] };
  }
  let text = template.head.text;
  let source = escapeMf2(template.head.text);
  const names: string[] = [];
  for (const span of template.templateSpans) {
    if (!ts.isIdentifier(span.expression)) {
      throw new L10nSourceError(
        `${where(span.expression, sf)}: a t\`…\` interpolation must be a bare identifier, which translators see as {$name}; ` +
          `bind \`${span.expression.getText(sf)}\` to a local first`,
      );
    }
    const name = span.expression.text;
    if (!names.includes(name)) names.push(name);
    text += `{$${name}}${span.literal.text}`;
    source += `{$${name}}${escapeMf2(span.literal.text)}`;
  }
  return { text, source, names };
}

function staticString(node: ts.Expression | undefined, sf: ts.SourceFile, what: string): string {
  if (node && (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node)))
    return node.text;
  throw new L10nSourceError(
    `${node ? where(node, sf) : sf.fileName}: ${what} must be a string literal`,
  );
}

/** Rewrites one source file. `msgFn` names the imported runtime constructor. */
export function transformSource(
  code: string,
  fileName: string,
  namespace: string,
  registry: KeyRegistry,
  msgFn = '__ahL10nMsg',
): { code: string; literals: Literal[] } {
  const kind = fileName.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
  const sf = ts.createSourceFile(fileName, code, ts.ScriptTarget.Latest, true, kind);
  const edits: { start: number; end: number; text: string }[] = [];
  const literals: Literal[] = [];

  const emit = (node: ts.Node, literal: Literal, args: string[]) => {
    registry.register(literal);
    literals.push(literal);
    const argObject = args.length
      ? `{ ${args.map(a => `${JSON.stringify(a)}: ${a}`).join(', ')} }`
      : '{}';
    edits.push({
      start: node.getStart(sf),
      end: node.getEnd(),
      text: `${msgFn}(${JSON.stringify(namespace)}, ${JSON.stringify(literal.id)}, ${JSON.stringify(literal.source)}, ${argObject})`,
    });
  };

  const visit = (node: ts.Node): void => {
    if (ts.isTaggedTemplateExpression(node)) {
      const tag = node.tag;
      const plain = ts.isIdentifier(tag) && tag.text === 't';
      const withOptions =
        ts.isCallExpression(tag) && ts.isIdentifier(tag.expression) && tag.expression.text === 't';
      if (plain || withOptions) {
        const options = withOptions
          ? parseOptions((tag as ts.CallExpression).arguments[0], sf)
          : { vars: [] };
        const { text, source: body, names } = templatePieces(node.template, sf);
        const vars = [...options.vars].sort();
        for (const v of vars) {
          if (names.includes(v)) {
            throw new L10nSourceError(
              `${where(node, sf)}: \`${v}\` is rendered by the text; it is not a vars entry`,
            );
          }
        }
        // With declarations a MessageFormat 2 message quotes its body; the key
        // hashes that complete form (spec § Message API, Keys).
        const declarations = vars.map(v => `.input {$${v} :string}`).join('\n');
        const source = vars.length ? `${declarations}\n{{${body}}}` : body;
        const hashed = vars.length ? `${declarations}\n{{${text}}}` : text;
        const key = options.id !== undefined ? idKey(options.id) : literalKey(options.ctx, hashed);
        emit(
          node,
          {
            id: spell(key),
            key,
            ctx: options.ctx,
            comment: options.comment,
            explicitId: options.id,
            text: hashed,
            source,
            location: where(node, sf),
          },
          [...names, ...vars],
        );
        return;
      }
    }
    if (
      ts.isCallExpression(node) &&
      ts.isIdentifier(node.expression) &&
      node.expression.text === 'tn'
    ) {
      const [singularNode, pluralNode, argsNode, optionsNode] = node.arguments;
      const singular = staticString(singularNode, sf, 'the singular text of tn(…)');
      const plural = staticString(pluralNode, sf, 'the plural text of tn(…)');
      if (
        !argsNode ||
        !ts.isObjectLiteralExpression(argsNode) ||
        argsNode.properties.length === 0
      ) {
        throw new L10nSourceError(
          `${where(node, sf)}: tn(…) needs its arguments, the count first: { count }`,
        );
      }
      const names = argsNode.properties.map(p => {
        if (ts.isShorthandPropertyAssignment(p)) return p.name.text;
        throw new L10nSourceError(
          `${where(p, sf)}: tn(…) arguments are bare identifiers ({ count })`,
        );
      });
      const options = parseOptions(optionsNode, sf);
      const count = names[0];
      // tn's texts are written with MessageFormat 2 placeholders already
      // ({$count} file, as in Rust's tn!), so they are used as they are.
      const source = `.input {$${count} :number}\n.match $${count}\none {{${singular}}}\n* {{${plural}}}`;
      const key = pluralKey(options.ctx, count, singular, plural);
      emit(
        node,
        {
          id: spell(key),
          key,
          ctx: options.ctx,
          comment: options.comment,
          text: singular,
          plural,
          source,
          location: where(node, sf),
        },
        names,
      );
      return;
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);

  let out = code;
  for (const edit of edits.sort((a, b) => b.start - a.start)) {
    out = out.slice(0, edit.start) + edit.text + out.slice(edit.end);
  }
  return { code: out, literals };
}
