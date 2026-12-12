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

import MagicString from 'magic-string';
import * as ts from 'typescript';

import { idKey, literalKey, pluralKey, spell } from './keys';

/** A message the source names by its text. */
export type Literal = {
  /** Catalog ID: `t-` and the key's spelling. */
  id: string;
  key: bigint;
  ctx?: string | undefined;
  comment?: string | undefined;
  explicitId?: string | undefined;
  /** The text a translator reads: `${name}` written as `{$name}`. */
  text: string;
  plural?: string | undefined;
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

/**
 * Refuses text a source-text message cannot carry as plain MessageFormat 2
 * text: braces and backslashes (syntax there, and the key hashes the text as
 * written), and a leading `.` (it starts a declaration). Such a message is a
 * typed ID in the namespace's catalog instead.
 */
function checkText(text: string, where: string): void {
  if (/[{}\\]/.test(text)) {
    throw new L10nSourceError(
      `${where}: t\`…\` text cannot contain {, } or \\ (MessageFormat 2 syntax); make it a typed ID`,
    );
  }
  if (text.startsWith('.')) {
    throw new L10nSourceError(
      `${where}: t\`…\` text cannot start with "." (it opens a MessageFormat 2 declaration); make it a typed ID`,
    );
  }
}

/** A declared argument the English text does not render: its name and value expression. */
type Var = { name: string; expr: string };

type Options = { ctx?: string; comment?: string; id?: string; vars: Var[] };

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
        if (ts.isShorthandPropertyAssignment(v))
          options.vars.push({ name: v.name.text, expr: v.name.text });
        else if (ts.isPropertyAssignment(v))
          options.vars.push({ name: v.name.getText(sf), expr: v.initializer.getText(sf) });
        else throw new L10nSourceError(`${where(v, sf)}: vars takes name: value pairs`);
      }
    } else if (
      (name === 'ctx' || name === 'comment' || name === 'id') &&
      ts.isPropertyAssignment(prop)
    ) {
      options[name] = stringOption(prop, sf);
      if (name === 'ctx' && options.ctx!.startsWith('id:')) {
        throw new L10nSourceError(
          `${where(prop, sf)}: a context cannot start with "id:", which marks a typed ID in the catalogs`,
        );
      }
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
  const at = where(template, sf);
  if (ts.isNoSubstitutionTemplateLiteral(template)) {
    checkText(template.text, at);
    return { text: template.text, source: template.text, names: [] };
  }
  checkText(template.head.text, at);
  let text = template.head.text;
  let source = template.head.text;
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
    if (/[{}\\]/.test(span.literal.text)) checkText(span.literal.text, at);
    text += `{$${name}}${span.literal.text}`;
    source += `{$${name}}${span.literal.text}`;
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
): { code: string; literals: Literal[]; magic: MagicString } {
  const kind = fileName.endsWith('.tsx') ? ts.ScriptKind.TSX : ts.ScriptKind.TS;
  const sf = ts.createSourceFile(fileName, code, ts.ScriptTarget.Latest, true, kind);
  // Edits go through magic-string, so the plugin can return a source map of
  // the rewritten file (fleet-review-2, M3).
  const magic = new MagicString(code);
  const literals: Literal[] = [];

  const emit = (node: ts.Node, literal: Literal, args: Var[]) => {
    registry.register(literal);
    literals.push(literal);
    const argObject = args.length
      ? `{ ${args.map(a => `${JSON.stringify(a.name)}: ${a.expr}`).join(', ')} }`
      : '{}';
    magic.overwrite(
      node.getStart(sf),
      node.getEnd(),
      `${msgFn}(${JSON.stringify(namespace)}, ${JSON.stringify(literal.id)}, ${JSON.stringify(literal.source)}, ${argObject})`,
    );
  };
  const bare = (names: string[]): Var[] => names.map(name => ({ name, expr: name }));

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
        const vars = [...options.vars].sort((a, b) =>
          a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
        );
        for (const v of vars) {
          if (names.includes(v.name)) {
            throw new L10nSourceError(
              `${where(node, sf)}: \`${v.name}\` is rendered by the text; it is not a vars entry`,
            );
          }
        }
        // With declarations a MessageFormat 2 message quotes its body; the key
        // hashes that complete form (spec § Message API, Keys).
        const declarations = vars.map(v => `.input {$${v.name} :string}`).join('\n');
        const source = vars.length ? `${declarations}\n{{${body}}}` : body;
        const hashed = vars.length ? `${declarations}\n{{${text}}}` : text;
        const key = options.id !== undefined ? idKey(options.id) : literalKey(options.ctx, hashed);
        emit(
          node,
          {
            // A literal with an explicit id is stored as that id (PO msgctxt
            // "id:<id>"), as a typed ID is (fleet-review-2, M1).
            id: options.id ?? spell(key),
            key,
            ctx: options.ctx,
            comment: options.comment,
            explicitId: options.id,
            text: hashed,
            source,
            location: where(node, sf),
          },
          [...bare(names), ...vars],
        );
        return;
      }
    }
    if (
      ts.isCallExpression(node) &&
      ts.isIdentifier(node.expression) &&
      node.expression.text === 't'
    ) {
      throw new L10nSourceError(
        `${where(node, sf)}: t is a template tag: write t\`Save draft\`, or t({ ctx })\`Open\`, not t("…")`,
      );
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
      // Unreachable: the check above requires at least one argument.
      if (count === undefined) throw new L10nSourceError(`${where(node, sf)}: tn(…) needs a count`);
      // tn's texts are written with MessageFormat 2 placeholders already
      // ({$count} file, as in Rust's tn!), so they are used as they are. The
      // plural is selected on a local :number copy of the count, and the
      // variants show the count as the plain string the runtime passes, so an
      // English "1234 files" stays ungrouped (spec § Message API).
      const source = `.local $__n = {$${count} :number}\n.match $__n\none {{${singular}}}\n* {{${plural}}}`;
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
        bare(names),
      );
      return;
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);

  return { code: magic.toString(), literals, magic };
}
