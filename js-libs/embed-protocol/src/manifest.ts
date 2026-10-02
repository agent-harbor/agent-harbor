/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The **tool-manifest canonicalization grammar**, transcribed independently from
 * the Rust implementation in
 * `platform/crates/ah-platform-api/src/third_party/manifest/` (TPWI M14
 * deliverable 2; spec lines 2309-2336).
 *
 * # Why a second implementation exists at all, given the spec says "one shared
 * parser"
 *
 * Spec line 2334 requires one parser *used identically* by the SDK, the consent
 * renderer, the relay and the server. Three of those four are Rust and share one
 * module. The fourth runs in the site's page, and a page cannot call a Rust
 * function.
 *
 * So the arrangement is deliberately **asymmetric**, and the asymmetry is the
 * point. If both sides were generated from one source, a differential test
 * between them would be comparing a function to itself — the tautology that let
 * an earlier milestone in this campaign ship a signature with no protected
 * header and a transparency log that verified only against itself. This file is
 * therefore a *transcription of the written grammar*, sharing no code and no
 * generated artifact with the Rust side, and the conformance vectors in
 * `./generated/manifest-vectors.ts` — produced by the Rust side — are what pin
 * the two together.
 *
 * # The grammar, in full, because this file has to be checkable against it
 *
 * 1. **Ceilings first.** The byte ceiling is applied to the input before the
 *    scanner reads a byte. Depth, node count, string length, object-member count
 *    and array-item count are applied *during* the scan, each before the thing
 *    it bounds is consumed.
 * 2. **Duplicate object keys are rejected**, never resolved. Not last-wins, not
 *    first-wins.
 * 3. **Integers only.** No fractional part, no exponent, no leading zero, and
 *    the value must lie in `[-(2^53-1), 2^53-1]`. JavaScript has no integer
 *    type and Rust has no `JSON.stringify`; a grammar containing doubles cannot
 *    have one canonical form in both.
 * 4. **A closed character repertoire** ({@link REPERTOIRE}) for every string.
 *    Everything outside is rejected. This is what makes "NFC-normalized" true by
 *    construction: the repertoire contains no combining mark and no
 *    singleton-decomposable code point, so NFC is the identity on it.
 * 5. **Single script per identifier**, plus a **skeleton** comparison that
 *    refuses two tool names a reader cannot tell apart.
 * 6. **No `$`-prefixed schema keyword** (which covers `$ref` and every relative
 *    of it), and no `__proto__` / `constructor` / `prototype` property name.
 * 7. **A closed schema keyword set** ({@link SCHEMA_KEYWORDS}) — a keyword the
 *    grammar admits but nothing enforces is a constraint consent displays and
 *    nothing applies.
 * 8. **Canonical form**: no whitespace; object members in ascending key order;
 *    integers as plain decimal; strings quoted with exactly two escapes, `\"`
 *    and `\\`.
 *
 * Clause 8's key order is ascending order of UTF-16 code units, which
 * `Array.prototype.sort` produces with no comparator — and which equals
 * ascending UTF-8 byte order because {@link REPERTOIRE} admits no code point
 * above `U+044F`. That equality is why the Rust side's `BTreeMap` order and this
 * side's `sort()` agree without either encoding a comparator the other would
 * have to reproduce.
 */

// ---------------------------------------------------------------------------
// Limits (transcribed from `manifest/limits.rs`)
// ---------------------------------------------------------------------------

/** Maximum serialized manifest size, in UTF-16 code units of the input text. */
export const MAX_MANIFEST_BYTES = 256 * 1024;

/** Maximum JSON nesting depth. */
export const MAX_JSON_DEPTH = 32;

/** Maximum JSON node count. */
export const MAX_JSON_NODES = 20_000;

/** Maximum length of any one string. */
export const MAX_JSON_STRING_BYTES = 8 * 1024;

/** Maximum members in any one object. */
export const MAX_OBJECT_MEMBERS = 256;

/** Maximum items in any one array. */
export const MAX_ARRAY_ITEMS = 1_024;

/** Maximum declared tools. */
export const MAX_TOOLS = 128;

/** Maximum tool-name length. */
export const MAX_TOOL_NAME_BYTES = 128;

/** Largest `max_result_bytes` a tool may declare. */
export const MAX_RESULT_BYTES = 1024 * 1024;

/** The schema-registry version this grammar implements. */
export const SCHEMA_REGISTRY_VERSION = 1;

/** `Number.MAX_SAFE_INTEGER`, spelled out so the bound is visible. */
export const MAX_SAFE_MANIFEST_INTEGER = 9_007_199_254_740_991;

/** `-Number.MAX_SAFE_INTEGER`. */
export const MIN_SAFE_MANIFEST_INTEGER = -MAX_SAFE_MANIFEST_INTEGER;

/** The ceilings, as a value, so a fixture can reach one without allocating it. */
export interface ManifestLimits {
  readonly maxBytes: number;
  readonly maxDepth: number;
  readonly maxNodes: number;
  readonly maxStringBytes: number;
  readonly maxObjectMembers: number;
  readonly maxArrayItems: number;
  readonly maxTools: number;
  readonly maxToolNameBytes: number;
}

/** The ceilings the platform ships. */
export const SHIPPED_LIMITS: ManifestLimits = Object.freeze({
  maxBytes: MAX_MANIFEST_BYTES,
  maxDepth: MAX_JSON_DEPTH,
  maxNodes: MAX_JSON_NODES,
  maxStringBytes: MAX_JSON_STRING_BYTES,
  maxObjectMembers: MAX_OBJECT_MEMBERS,
  maxArrayItems: MAX_ARRAY_ITEMS,
  maxTools: MAX_TOOLS,
  maxToolNameBytes: MAX_TOOL_NAME_BYTES,
});

// ---------------------------------------------------------------------------
// The repertoire (transcribed from `manifest/text.rs`)
// ---------------------------------------------------------------------------

/** A script, for the mixed-script rule. */
export type Script = 'common' | 'latin' | 'greek' | 'cyrillic';

/** One accepted run of code points and the script it belongs to. */
export interface RepertoireRange {
  /** First accepted code point, inclusive. */
  readonly first: number;
  /** Last accepted code point, inclusive. */
  readonly last: number;
  /** The script every code point in the run belongs to. */
  readonly script: Script;
}

/**
 * The closed set of code points any manifest string may contain.
 *
 * Sorted and disjoint, which `manifest agreement` asserts on this side too — a
 * range added to one side and not the other is exactly the divergence the
 * conformance vectors exist to catch, and a range that overlaps another would
 * give one code point two scripts.
 */
export const REPERTOIRE: readonly RepertoireRange[] = Object.freeze([
  { first: 0x0020, last: 0x002f, script: 'common' },
  { first: 0x0030, last: 0x0039, script: 'common' },
  { first: 0x003a, last: 0x0040, script: 'common' },
  { first: 0x0041, last: 0x005a, script: 'latin' },
  { first: 0x005b, last: 0x0060, script: 'common' },
  { first: 0x0061, last: 0x007a, script: 'latin' },
  { first: 0x007b, last: 0x007e, script: 'common' },
  { first: 0x00c0, last: 0x00d6, script: 'latin' },
  { first: 0x00d8, last: 0x00f6, script: 'latin' },
  { first: 0x00f8, last: 0x00ff, script: 'latin' },
  { first: 0x0391, last: 0x03a1, script: 'greek' },
  { first: 0x03a3, last: 0x03a9, script: 'greek' },
  { first: 0x03b1, last: 0x03c9, script: 'greek' },
  { first: 0x0410, last: 0x044f, script: 'cyrillic' },
] as const);

/** The script of one code point, or `undefined` when it is outside the repertoire. */
export function scriptOf(codePoint: number): Script | undefined {
  for (const range of REPERTOIRE) {
    if (codePoint >= range.first && codePoint <= range.last) {
      return range.script;
    }
  }
  return undefined;
}

/**
 * The Latin skeleton of one code point (UTS-39 §4, restricted to the three
 * scripts the repertoire admits).
 *
 * Written as a lookup table rather than as a chain of range tests, which is a
 * deliberately *different* shape from the Rust side's `match`: two transcriptions
 * that happen to share a control-flow shape share its mistakes.
 *
 * And a different shape has its own mistakes, which is what happened here. The
 * `spread(chars, to)` helper below reads pleasantly for `'Οο' -> 'o'`, and it
 * forces a capital and its lowercase to share ONE fold target. That is true of
 * every Greek and Cyrillic pair in this table **except one**: UTS-39 folds
 * `U+03A5` GREEK CAPITAL LETTER UPSILON to `Y` and `U+03C5` GREEK SMALL LETTER
 * UPSILON to `u`, not both to `y`. A `spread('Υυ', 'y')` therefore encoded a
 * divergence from the Rust side that no test compared, and the sentence above —
 * true as far as it goes — is the reason the shape was never questioned. Upsilon
 * is written as two explicit rows for exactly that reason; do not "tidy" it back
 * into a `spread`.
 *
 * The structural fix is `MANIFEST_FOLD_TABLE`: a generated artifact committed in
 * both repositories that pins all 108 explicit rows, asserted on this side by
 * `the fold table matches the pinned artifact` and on the Rust side by
 * `t_manifest_fold_table_matches_the_pinned_artifact`, so a third divergence
 * fails a test rather than waiting for a reader.
 *
 * # What this table omits, on both sides
 *
 * It is hand-maintained, and eight UTS-39 lookalikes inside the repertoire are
 * **not** here: `þ`→`p`, `γ`→`y`, `σ`→`o`, `З`→`3`, `Ь`→`b`, `б`→`6`, `г`→`r`,
 * `ш`→`w`. Both implementations omit all eight identically, so the two canonical
 * hashes cannot part over them — the failure is a missed refusal on both sides at
 * once, which fails **open**: `þaypal` beside `paypal` is accepted today. Two of
 * the eight fold to digits, which this table's codomain (a lowercase Latin letter)
 * cannot express. It is M14 residual 2, whose deliverable names the fold table and
 * not only the repertoire.
 */
const SKELETON: ReadonlyMap<string, string> = new Map<string, string>([
  // ASCII: the two font-ambiguous groups, then the case fold (applied below).
  ['I', 'l'],
  ['l', 'l'],
  ['O', 'o'],
  ['0', 'o'],
  ['1', 'l'],
  // Latin-1 letters.
  ...spread('ÀÁÂÃÄÅàáâãäå', 'a'),
  ...spread('Çç', 'c'),
  ...spread('ÈÉÊËèéêë', 'e'),
  ...spread('ÌÍÎÏìíîï', 'i'),
  ...spread('Ññ', 'n'),
  ...spread('ÒÓÔÕÖòóôõöØø', 'o'),
  ...spread('ÙÚÛÜùúûü', 'u'),
  ...spread('Ýýÿ', 'y'),
  // Greek.
  ...spread('Α', 'a'),
  ...spread('Β', 'b'),
  ...spread('Ε', 'e'),
  ...spread('Ζ', 'z'),
  ...spread('Η', 'h'),
  ...spread('Ι', 'l'),
  ...spread('Κκ', 'k'),
  ...spread('Μ', 'm'),
  ...spread('Ν', 'n'),
  ...spread('Οο', 'o'),
  ...spread('Ρρ', 'p'),
  ...spread('Ττ', 't'),
  // NOT a `spread`: the only Greek or Cyrillic pair in this table whose capital
  // and small fold to DIFFERENT Latin letters. UTS-39 `confusables.txt`
  // (Unicode 18.0.0) reads, with the columns separated by tabs:
  //     03A5 ; 0059 ; MA  # ( Υ → Y ) GREEK CAPITAL LETTER UPSILON
  //                       #   → LATIN CAPITAL LETTER Y
  //     03C5 ; 0075 ; MA  # ( υ → u ) GREEK SMALL LETTER UPSILON
  //                       #   → LATIN SMALL LETTER U
  ['Υ', 'y'],
  ['υ', 'u'],
  ...spread('Χχ', 'x'),
  ...spread('α', 'a'),
  ...spread('ε', 'e'),
  ...spread('ι', 'i'),
  ...spread('ν', 'v'),
  // Cyrillic.
  ...spread('Аа', 'a'),
  ...spread('Вв', 'b'),
  ...spread('Ее', 'e'),
  ...spread('Кк', 'k'),
  ...spread('Мм', 'm'),
  ...spread('Нн', 'h'),
  ...spread('Оо', 'o'),
  ...spread('Рр', 'p'),
  ...spread('Сс', 'c'),
  ...spread('Тт', 't'),
  ...spread('Уу', 'y'),
  ...spread('Хх', 'x'),
]);

function spread(chars: string, to: string): [string, string][] {
  return [...chars].map(char => [char, to] as [string, string]);
}

/**
 * The Latin skeleton of one character.
 *
 * Total: a character with no lookalike is its own skeleton. The ASCII case fold
 * happens here rather than as a separate pass, so a caller cannot forget it.
 */
export function skeletonChar(char: string): string {
  const mapped = SKELETON.get(char);
  if (mapped !== undefined) {
    return mapped;
  }
  if (char >= 'A' && char <= 'Z') {
    return char.toLowerCase();
  }
  return char;
}

/** The Latin skeleton of a string. */
export function skeleton(value: string): string {
  return [...value].map(skeletonChar).join('');
}

/** Why a string was refused by the text screen. */
export type TextRefusal =
  | { readonly kind: 'not_in_repertoire'; readonly codePoint: number; readonly offset: number }
  | { readonly kind: 'mixed_script'; readonly scripts: readonly Script[] }
  | { readonly kind: 'no_letters' }
  | { readonly kind: 'too_long'; readonly length: number; readonly limit: number };

/** Screen an arbitrary manifest string against the repertoire. */
export function screenString(value: string): TextRefusal | undefined {
  let offset = 0;
  for (const char of value) {
    const codePoint = char.codePointAt(0) ?? 0;
    if (scriptOf(codePoint) === undefined) {
      return { kind: 'not_in_repertoire', codePoint, offset };
    }
    offset += char.length;
  }
  return undefined;
}

/** The non-common scripts an identifier draws on, in canonical order. */
export function identifierScripts(value: string): readonly Script[] | TextRefusal {
  const seen = new Set<Script>();
  let offset = 0;
  for (const char of value) {
    const codePoint = char.codePointAt(0) ?? 0;
    const script = scriptOf(codePoint);
    if (script === undefined) {
      return { kind: 'not_in_repertoire', codePoint, offset };
    }
    if (script !== 'common') {
      seen.add(script);
    }
    offset += char.length;
  }
  // Canonical order == the order `REPERTOIRE` declares the scripts in, so the
  // two sides render a mixed-script refusal the same way.
  const order: readonly Script[] = ['common', 'latin', 'greek', 'cyrillic'];
  return order.filter(script => seen.has(script));
}

/**
 * Screen an identifier under the full rule: repertoire, then length, then
 * single-script, then has-at-least-one-letter — in that order, because the
 * repertoire check is what makes every later rule's input well-defined.
 */
export function screenIdentifier(
  value: string,
  maxLength = MAX_TOOL_NAME_BYTES,
): TextRefusal | undefined {
  const refusal = screenString(value);
  if (refusal !== undefined) {
    return refusal;
  }
  if (utf8Length(value) > maxLength) {
    return { kind: 'too_long', length: utf8Length(value), limit: maxLength };
  }
  const scripts = identifierScripts(value);
  if (!Array.isArray(scripts)) {
    return scripts as TextRefusal;
  }
  if (scripts.length > 1) {
    return { kind: 'mixed_script', scripts };
  }
  if (scripts.length === 0) {
    return { kind: 'no_letters' };
  }
  return undefined;
}

/**
 * The UTF-8 length of a string.
 *
 * The Rust side's length bounds are in **bytes**, and `String.length` is in
 * UTF-16 code units — which differ for every non-ASCII character the repertoire
 * admits. A transcription that used `.length` would accept a Greek name the Rust
 * side refuses, which is precisely a divergence in the effective manifest.
 */
export function utf8Length(value: string): number {
  let total = 0;
  for (const char of value) {
    const codePoint = char.codePointAt(0) ?? 0;
    if (codePoint < 0x80) {
      total += 1;
    } else if (codePoint < 0x800) {
      total += 2;
    } else if (codePoint < 0x10000) {
      total += 3;
    } else {
      total += 4;
    }
  }
  return total;
}

// ---------------------------------------------------------------------------
// The bounded reader (transcribed from `manifest/json.rs`)
// ---------------------------------------------------------------------------

/** A parsed value, in the manifest grammar's restricted shape. */
export type CanonicalValue =
  | { readonly type: 'null' }
  | { readonly type: 'boolean'; readonly value: boolean }
  | { readonly type: 'integer'; readonly value: number }
  | { readonly type: 'string'; readonly value: string }
  | { readonly type: 'array'; readonly items: readonly CanonicalValue[] }
  /**
   * Members as a `Map`, not an object.
   *
   * A plain object would let a key named `__proto__` mutate the prototype chain
   * during construction — before any validation could refuse it. A `Map` has no
   * prototype-bearing keys at all, so the defence is structural rather than a
   * check that runs after the damage.
   */
  | { readonly type: 'object'; readonly members: ReadonlyMap<string, CanonicalValue> };

/** Why a document was refused by the reader. */
export type JsonRefusal =
  | { readonly kind: 'too_large'; readonly length: number; readonly limit: number }
  | { readonly kind: 'too_deep'; readonly limit: number; readonly offset: number }
  | { readonly kind: 'too_many_nodes'; readonly limit: number }
  | { readonly kind: 'string_too_long'; readonly limit: number; readonly offset: number }
  | { readonly kind: 'too_many_object_members'; readonly limit: number; readonly offset: number }
  | { readonly kind: 'too_many_array_items'; readonly limit: number; readonly offset: number }
  | { readonly kind: 'duplicate_key'; readonly key: string; readonly offset: number }
  | { readonly kind: 'non_integer_number'; readonly literal: string; readonly offset: number }
  | { readonly kind: 'integer_out_of_range'; readonly literal: string; readonly offset: number }
  | { readonly kind: 'text'; readonly refusal: TextRefusal; readonly offset: number }
  | { readonly kind: 'malformed'; readonly detail: string; readonly offset: number }
  | { readonly kind: 'trailing_bytes'; readonly offset: number };

/** Which text rule the reader applies to the strings it decodes. */
export type TextPolicy = 'manifest_repertoire' | 'any_scalar_value';

class Refused extends Error {
  constructor(readonly refusal: JsonRefusal) {
    super('manifest refused');
  }
}

/**
 * Read one JSON document under the manifest grammar's ceilings.
 *
 * Returns the value, or a {@link JsonRefusal}. Never throws for input: the
 * internal `Refused` carrier never escapes.
 */
export function parseJson(
  text: string,
  limits: ManifestLimits = SHIPPED_LIMITS,
  policy: TextPolicy = 'manifest_repertoire',
): CanonicalValue | JsonRefusal {
  // FIRST, before the scanner reads anything: the size ceiling. Measured in
  // UTF-8 bytes, like the Rust side, because that is the unit the contract is
  // written in.
  const length = utf8Length(text);
  if (length > limits.maxBytes) {
    return { kind: 'too_large', length, limit: limits.maxBytes };
  }
  try {
    return new Reader(text, limits, policy).readDocument();
  } catch (error) {
    if (error instanceof Refused) {
      return error.refusal;
    }
    throw error;
  }
}

/**
 * Read a JSON **payload** — tool arguments, a tool result — under the same
 * ceilings but without the manifest repertoire.
 *
 * See the Rust side's `parse_payload` for why the repertoire does not apply to
 * content: it exists to make a *hashed identifier document* canonicalize
 * identically in two languages, and a site's own content is neither hashed nor
 * rendered as an identifier.
 */
export function parsePayload(
  text: string,
  limits: ManifestLimits = SHIPPED_LIMITS,
): CanonicalValue | JsonRefusal {
  return parseJson(text, limits, 'any_scalar_value');
}

/** The reader. Carries its own stack; never recurses. */
class Reader {
  private at = 0;
  private nodes = 0;

  constructor(
    private readonly src: string,
    private readonly limits: ManifestLimits,
    private readonly policy: TextPolicy,
  ) {}

  readDocument(): CanonicalValue {
    const value = this.readValue();
    this.skipWhitespace();
    if (this.at !== this.src.length) {
      throw new Refused({ kind: 'trailing_bytes', offset: this.at });
    }
    return value;
  }

  /**
   * Read one value, iteratively.
   *
   * Two half-built container shapes live on `stack`; the loop alternates
   * between reading a value head and reducing a finished value into the frame
   * below it.
   */
  private readValue(): CanonicalValue {
    type Frame =
      | { kind: 'array'; items: CanonicalValue[] }
      | { kind: 'object'; members: Map<string, CanonicalValue>; pendingKey: string | undefined };
    const stack: Frame[] = [];

    for (;;) {
      this.skipWhitespace();
      const start = this.at;
      let value: CanonicalValue;
      const head = this.peek('a value');
      if (head === '{') {
        this.at += 1;
        this.countNode();
        this.checkDepth(stack.length, start);
        stack.push({ kind: 'object', members: new Map(), pendingKey: undefined });
        this.skipWhitespace();
        if (this.peek('`"` or `}`') === '}') {
          this.at += 1;
          value = closeFrame(stack);
        } else {
          this.readMemberKey(stack);
          continue;
        }
      } else if (head === '[') {
        this.at += 1;
        this.countNode();
        this.checkDepth(stack.length, start);
        stack.push({ kind: 'array', items: [] });
        this.skipWhitespace();
        if (this.peek('a value or `]`') === ']') {
          this.at += 1;
          value = closeFrame(stack);
        } else {
          continue;
        }
      } else {
        this.countNode();
        value = this.readScalar();
      }

      // Reduce.
      for (;;) {
        const frame = stack[stack.length - 1];
        if (frame === undefined) {
          return value;
        }
        let step: 'next' | 'close';
        if (frame.kind === 'array') {
          if (frame.items.length >= this.limits.maxArrayItems) {
            throw new Refused({
              kind: 'too_many_array_items',
              limit: this.limits.maxArrayItems,
              offset: start,
            });
          }
          frame.items.push(value);
          this.skipWhitespace();
          const next = this.peek('`,` or `]`');
          if (next === ',') {
            step = 'next';
          } else if (next === ']') {
            step = 'close';
          } else {
            throw new Refused({ kind: 'malformed', detail: '`,` or `]`', offset: this.at });
          }
        } else {
          const key = frame.pendingKey;
          if (key === undefined) {
            throw new Refused({
              kind: 'malformed',
              detail: 'an object member key',
              offset: start,
            });
          }
          frame.pendingKey = undefined;
          if (frame.members.size >= this.limits.maxObjectMembers) {
            throw new Refused({
              kind: 'too_many_object_members',
              limit: this.limits.maxObjectMembers,
              offset: start,
            });
          }
          if (frame.members.has(key)) {
            throw new Refused({ kind: 'duplicate_key', key, offset: start });
          }
          frame.members.set(key, value);
          this.skipWhitespace();
          const next = this.peek('`,` or `}`');
          if (next === ',') {
            step = 'next';
          } else if (next === '}') {
            step = 'close';
          } else {
            throw new Refused({ kind: 'malformed', detail: '`,` or `}`', offset: this.at });
          }
        }
        this.at += 1;
        if (step === 'next') {
          if (frame.kind === 'object') {
            this.readMemberKey(stack);
          }
          break;
        }
        value = closeFrame(stack);
      }
    }
  }

  private checkDepth(depth: number, offset: number): void {
    if (depth >= this.limits.maxDepth) {
      throw new Refused({ kind: 'too_deep', limit: this.limits.maxDepth, offset });
    }
  }

  private countNode(): void {
    this.nodes += 1;
    if (this.nodes > this.limits.maxNodes) {
      throw new Refused({ kind: 'too_many_nodes', limit: this.limits.maxNodes });
    }
  }

  private skipWhitespace(): void {
    // The four JSON whitespace characters and no others. A reader that also
    // skipped U+00A0 or a BOM would accept a document the other side rejects.
    while (this.at < this.src.length) {
      const char = this.src[this.at];
      if (char === ' ' || char === '\t' || char === '\n' || char === '\r') {
        this.at += 1;
      } else {
        break;
      }
    }
  }

  private peek(detail: string): string {
    if (this.at >= this.src.length) {
      throw new Refused({ kind: 'malformed', detail, offset: this.at });
    }
    return this.src[this.at] as string;
  }

  private readMemberKey(stack: { kind: string; pendingKey?: string | undefined }[]): void {
    this.skipWhitespace();
    if (this.peek('`"`') !== '"') {
      throw new Refused({
        kind: 'malformed',
        detail: '`"` starting an object member key',
        offset: this.at,
      });
    }
    const key = this.readString();
    this.skipWhitespace();
    if (this.peek('`:`') !== ':') {
      throw new Refused({
        kind: 'malformed',
        detail: '`:` after an object member key',
        offset: this.at,
      });
    }
    this.at += 1;
    const frame = stack[stack.length - 1];
    if (frame === undefined || frame.kind !== 'object') {
      throw new Refused({
        kind: 'malformed',
        detail: 'an object member key outside an object',
        offset: this.at,
      });
    }
    frame.pendingKey = key;
  }

  private readScalar(): CanonicalValue {
    const head = this.peek('a value');
    if (head === '"') {
      return { type: 'string', value: this.readString() };
    }
    if (head === 't') {
      this.expectWord('true');
      return { type: 'boolean', value: true };
    }
    if (head === 'f') {
      this.expectWord('false');
      return { type: 'boolean', value: false };
    }
    if (head === 'n') {
      this.expectWord('null');
      return { type: 'null' };
    }
    if (head === '-' || (head >= '0' && head <= '9')) {
      return this.readInteger();
    }
    throw new Refused({ kind: 'malformed', detail: 'a value', offset: this.at });
  }

  private expectWord(word: string): void {
    if (this.src.startsWith(word, this.at)) {
      this.at += word.length;
      return;
    }
    throw new Refused({
      kind: 'malformed',
      detail: 'a literal `true`, `false` or `null`',
      offset: this.at,
    });
  }

  private readInteger(): CanonicalValue {
    const start = this.at;
    if (this.peek('a number') === '-') {
      this.at += 1;
    }
    const digitsStart = this.at;
    while (this.at < this.src.length) {
      const char = this.src[this.at] as string;
      if (char >= '0' && char <= '9') {
        this.at += 1;
      } else {
        break;
      }
    }
    if (this.at === digitsStart) {
      throw new Refused({ kind: 'malformed', detail: 'a digit after `-`', offset: this.at });
    }
    const next = this.src[this.at];
    if (next === '.' || next === 'e' || next === 'E') {
      let end = this.at;
      while (end < this.src.length && /[0-9.eE+-]/.test(this.src[end] as string)) {
        end += 1;
      }
      throw new Refused({
        kind: 'non_integer_number',
        literal: this.src.slice(start, end),
        offset: start,
      });
    }
    const literal = this.src.slice(start, this.at);
    const magnitude = literal.startsWith('-') ? literal.slice(1) : literal;
    if (magnitude.length > 1 && magnitude.startsWith('0')) {
      throw new Refused({
        kind: 'malformed',
        detail: 'a number without a leading zero',
        offset: start,
      });
    }
    const value = Number(literal);
    if (!Number.isSafeInteger(value)) {
      throw new Refused({ kind: 'integer_out_of_range', literal, offset: start });
    }
    return { type: 'integer', value };
  }

  private readString(): string {
    const open = this.at;
    this.at += 1;
    let out = '';
    // The accumulated UTF-8 length, maintained INCREMENTALLY.
    //
    // An earlier draft called `utf8Length(out)` at the top of every iteration,
    // which walks the whole accumulated string each time and makes reading an
    // n-byte string O(n²) — a quadratic blowup on attacker-controlled input,
    // which is the resource-exhaustion shape a bound on the *result* does
    // nothing about. It was caught by the conformance sweep timing out on an
    // 8 KiB fixture; a fixture only a little smaller would have hidden it.
    let outBytes = 0;
    const append = (text: string): void => {
      out += text;
      for (const char of text) {
        const codePoint = char.codePointAt(0) ?? 0;
        outBytes += codePoint < 0x80 ? 1 : codePoint < 0x800 ? 2 : codePoint < 0x10000 ? 3 : 4;
      }
    };
    for (;;) {
      // Checked at the top of every iteration, so an unterminated 4 MiB string
      // costs `maxStringBytes` of scanning rather than a scan to the end.
      if (outBytes > this.limits.maxStringBytes) {
        throw new Refused({
          kind: 'string_too_long',
          limit: this.limits.maxStringBytes,
          offset: open,
        });
      }
      const char = this.peek('the end of a string');
      if (char === '"') {
        this.at += 1;
        break;
      }
      if (char === '\\') {
        this.at += 1;
        const escape = this.peek('an escape character');
        this.at += 1;
        switch (escape) {
          case '"':
            append('"');
            break;
          case '\\':
            append('\\');
            break;
          case '/':
            append('/');
            break;
          case 'b':
            append('\b');
            break;
          case 'f':
            append('\f');
            break;
          case 'n':
            append('\n');
            break;
          case 'r':
            append('\r');
            break;
          case 't':
            append('\t');
            break;
          case 'u':
            append(this.readUnicodeEscape());
            break;
          default:
            throw new Refused({
              kind: 'malformed',
              detail: 'a JSON escape character',
              offset: this.at - 1,
            });
        }
        continue;
      }
      // Take the whole code point, not the code unit, so a surrogate pair is
      // one character and its length accounting is right.
      const codePoint = this.src.codePointAt(this.at) ?? 0;
      const whole = String.fromCodePoint(codePoint);
      this.at += whole.length;
      append(whole);
    }
    if (outBytes > this.limits.maxStringBytes) {
      throw new Refused({
        kind: 'string_too_long',
        limit: this.limits.maxStringBytes,
        offset: open,
      });
    }
    if (this.policy === 'manifest_repertoire') {
      // On the DECODED string: a code point written as `́` must be screened
      // exactly as the literal character would be. Screening the raw span is the
      // classic bypass.
      const refusal = screenString(out);
      if (refusal !== undefined) {
        throw new Refused({ kind: 'text', refusal, offset: open });
      }
    }
    return out;
  }

  private readUnicodeEscape(): string {
    const first = this.readHex4();
    if (first >= 0xd800 && first < 0xdc00) {
      if (!this.src.startsWith('\\u', this.at)) {
        throw new Refused({
          kind: 'malformed',
          detail: 'a low surrogate after a high surrogate',
          offset: this.at,
        });
      }
      this.at += 2;
      const second = this.readHex4();
      if (second < 0xdc00 || second >= 0xe000) {
        throw new Refused({
          kind: 'malformed',
          detail: 'a low surrogate after a high surrogate',
          offset: this.at,
        });
      }
      return String.fromCodePoint(0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00));
    }
    if (first >= 0xdc00 && first < 0xe000) {
      // A lone low surrogate has no scalar value. Refused, never replaced with
      // U+FFFD: substitution is how two parsers produce two strings for one
      // input.
      throw new Refused({
        kind: 'malformed',
        detail: 'a scalar value, not a lone surrogate',
        offset: this.at,
      });
    }
    return String.fromCodePoint(first);
  }

  private readHex4(): number {
    const start = this.at;
    let value = 0;
    for (let index = 0; index < 4; index += 1) {
      const char = this.peek('four hex digits');
      const digit = parseInt(char, 16);
      if (Number.isNaN(digit) || !/[0-9a-fA-F]/.test(char)) {
        throw new Refused({ kind: 'malformed', detail: 'four hex digits', offset: start });
      }
      value = value * 16 + digit;
      this.at += 1;
    }
    return value;
  }
}

function closeFrame(
  stack: (
    | { kind: 'array'; items: CanonicalValue[] }
    | { kind: 'object'; members: Map<string, CanonicalValue>; pendingKey: string | undefined }
  )[],
): CanonicalValue {
  const frame = stack.pop();
  if (frame === undefined) {
    // Only reachable as a reader bug, never from input: the caller consumed the
    // frame's closing character immediately before. `null` is the inert value to
    // return rather than throwing on a path attacker bytes reach.
    return { type: 'null' };
  }
  if (frame.kind === 'array') {
    return { type: 'array', items: frame.items };
  }
  return { type: 'object', members: frame.members };
}

// ---------------------------------------------------------------------------
// The canonical form
// ---------------------------------------------------------------------------

/**
 * The deterministic canonical serialization.
 *
 * Iterative, like the parse: serializing is a walk over attacker-shaped data
 * too, and a recursive writer would put back the stack exhaustion the reader
 * took away.
 */
export function toCanonicalJson(value: CanonicalValue): string {
  type Step = { emit: 'value'; value: CanonicalValue } | { emit: 'text'; text: string };
  const stack: Step[] = [{ emit: 'value', value }];
  let out = '';
  for (;;) {
    const step = stack.pop();
    if (step === undefined) {
      return out;
    }
    if (step.emit === 'text') {
      out += step.text;
      continue;
    }
    const current = step.value;
    switch (current.type) {
      case 'null':
        out += 'null';
        break;
      case 'boolean':
        out += current.value ? 'true' : 'false';
        break;
      case 'integer':
        // Safe integers only, so `String` never produces exponent notation and
        // never produces `-0`.
        out += String(current.value);
        break;
      case 'string':
        out += canonicalString(current.value);
        break;
      case 'array': {
        out += '[';
        stack.push({ emit: 'text', text: ']' });
        for (let index = current.items.length - 1; index >= 0; index -= 1) {
          stack.push({ emit: 'value', value: current.items[index] as CanonicalValue });
          if (index > 0) {
            stack.push({ emit: 'text', text: ',' });
          }
        }
        break;
      }
      case 'object': {
        out += '{';
        stack.push({ emit: 'text', text: '}' });
        // Ascending UTF-16 code-unit order, which equals ascending UTF-8 byte
        // order over the repertoire — see the module header.
        const keys = [...current.members.keys()].sort();
        for (let index = keys.length - 1; index >= 0; index -= 1) {
          const key = keys[index] as string;
          stack.push({ emit: 'value', value: current.members.get(key) as CanonicalValue });
          stack.push({ emit: 'text', text: ':' });
          stack.push({ emit: 'text', text: canonicalString(key) });
          if (index > 0) {
            stack.push({ emit: 'text', text: ',' });
          }
        }
        break;
      }
    }
  }
}

/**
 * A string in canonical form: exactly two escapes.
 *
 * No other escape can occur for an accepted manifest string, because the
 * repertoire refuses every control character. Payload strings are not serialized
 * canonically, so this function is only ever handed repertoire text.
 */
function canonicalString(value: string): string {
  let out = '"';
  for (const char of value) {
    if (char === '"') {
      out += '\\"';
    } else if (char === '\\') {
      out += '\\\\';
    } else {
      out += char;
    }
  }
  return out + '"';
}

// ---------------------------------------------------------------------------
// The document grammar (transcribed from `manifest/grammar.rs`)
// ---------------------------------------------------------------------------

/** The document's top-level members. Required and accepted, both directions. */
export const DOCUMENT_MEMBERS: readonly string[] = Object.freeze([
  'schema_registry_version',
  'tools',
]);

/** The members every tool object must carry. */
export const TOOL_MEMBERS: readonly string[] = Object.freeze([
  'egress_class',
  'idempotent',
  'max_result_bytes',
  'name',
  'read_write_class',
  'schema',
]);

/** The read/write classes a tool may declare. */
export const READ_WRITE_CLASSES: readonly string[] = Object.freeze(['read', 'write', 'read_write']);

/** The egress classes a tool may declare, in the spec's own spelling. */
export const EGRESS_CLASSES: readonly string[] = Object.freeze([
  'provider-only',
  'site-writeback',
  'cross-connector',
  'none',
]);

/** The closed schema keyword set. */
export const SCHEMA_KEYWORDS: readonly string[] = Object.freeze([
  'additionalProperties',
  'description',
  'enum',
  'items',
  'properties',
  'required',
  'title',
  'type',
]);

/** The JSON types a schema's `type` keyword may name. */
export const SCHEMA_TYPES: readonly string[] = Object.freeze([
  'array',
  'boolean',
  'integer',
  'null',
  'object',
  'string',
]);

/** Property names a schema may not carry, whatever their position. */
const RESERVED_PROPERTY_NAMES: readonly string[] = Object.freeze([
  '__proto__',
  'constructor',
  'prototype',
]);

/**
 * The refusal **class** a manifest falls into.
 *
 * Coarser than either side's own refusal type, and deliberately so: the two
 * implementations report different detail (byte offsets, defect payloads) and a
 * differential that compared the detail would be comparing prose. What must
 * agree is *which rule refused*, and these are those rules.
 */
export type ManifestRefusalClass =
  | 'too_large'
  | 'too_deep'
  | 'too_many_nodes'
  | 'string_too_long'
  | 'too_many_object_members'
  | 'too_many_array_items'
  | 'duplicate_key'
  | 'non_integer_number'
  | 'integer_out_of_range'
  | 'text'
  | 'malformed'
  | 'trailing_bytes'
  | 'wrong_type'
  | 'missing_member'
  | 'unknown_member'
  | 'unsupported_schema_registry_version'
  | 'unknown_enum_member'
  | 'out_of_range'
  | 'too_many_tools'
  | 'semantics';

/** One tool, as the document declared it. */
export interface ParsedTool {
  readonly name: string;
  /** The tool's schema, in canonical form. */
  readonly schemaJson: string;
  readonly readWriteClass: string;
  readonly egressClass: string;
  readonly maxResultBytes: number;
  readonly idempotent: boolean;
}

/** A manifest that parsed, validated and froze. */
export interface ParsedManifest {
  readonly tools: readonly ParsedTool[];
  /** The deterministic canonical serialization `tool_manifest_hash` is over. */
  readonly canonicalJson: string;
}

/** Why a manifest document was refused. */
export interface ManifestRefusal {
  readonly refusalClass: ManifestRefusalClass;
  /** Human-readable detail. Not part of the contract; not compared. */
  readonly detail: string;
}

/** Whether a value is a refusal. */
export function isRefusal(value: ParsedManifest | ManifestRefusal): value is ManifestRefusal {
  return (value as ManifestRefusal).refusalClass !== undefined;
}

function refuse(refusalClass: ManifestRefusalClass, detail: string): ManifestRefusal {
  return { refusalClass, detail };
}

/**
 * Parse, validate and freeze a tool manifest from its serialized text.
 *
 * The **public entry point**: nothing below it is reachable without going
 * through {@link parseJson}'s ceilings.
 */
export function parseToolManifest(
  text: string,
  limits: ManifestLimits = SHIPPED_LIMITS,
): ParsedManifest | ManifestRefusal {
  const document = parseJson(text, limits, 'manifest_repertoire');
  if (!isCanonicalValue(document)) {
    return refuse(document.kind as ManifestRefusalClass, JSON.stringify(document));
  }
  if (document.type !== 'object') {
    return refuse('wrong_type', `manifest must be an object, got ${document.type}`);
  }
  const memberRefusal = checkMemberSet(document.members, 'manifest', DOCUMENT_MEMBERS);
  if (memberRefusal !== undefined) {
    return memberRefusal;
  }

  const version = document.members.get('schema_registry_version');
  if (version === undefined || version.type !== 'integer') {
    return refuse('wrong_type', 'manifest.schema_registry_version must be an integer');
  }
  if (version.value !== SCHEMA_REGISTRY_VERSION) {
    return refuse(
      'unsupported_schema_registry_version',
      `declared ${version.value}, supported ${SCHEMA_REGISTRY_VERSION}`,
    );
  }

  const toolsValue = document.members.get('tools');
  if (toolsValue === undefined || toolsValue.type !== 'array') {
    return refuse('wrong_type', 'manifest.tools must be an array');
  }
  if (toolsValue.items.length > limits.maxTools) {
    return refuse(
      'too_many_tools',
      `${toolsValue.items.length} tools, over the ${limits.maxTools} ceiling`,
    );
  }

  const tools: ParsedTool[] = [];
  for (let index = 0; index < toolsValue.items.length; index += 1) {
    const parsed = parseTool(toolsValue.items[index] as CanonicalValue, index);
    if (isRefusal(parsed as ParsedManifest | ManifestRefusal)) {
      return parsed as ManifestRefusal;
    }
    tools.push(parsed as ParsedTool);
  }

  // The semantic layer, in the same order the Rust side applies it: every defect
  // is collected rather than the first returned, because a site fixing a
  // manifest one round-trip per problem ships the manifest it started with.
  const defects: string[] = [];
  if (tools.length === 0) {
    defects.push('the manifest is empty');
  }
  const seen = new Set<string>();
  const skeletons = new Map<string, string>();
  for (const tool of tools) {
    const nameRefusal = screenIdentifier(tool.name, limits.maxToolNameBytes);
    if (nameRefusal !== undefined) {
      defects.push(`tool name \`${tool.name}\`: ${nameRefusal.kind}`);
    }
    if (seen.has(tool.name)) {
      defects.push(`tool \`${tool.name}\` is declared more than once`);
    } else {
      seen.add(tool.name);
      const folded = skeleton(tool.name);
      const previous = skeletons.get(folded);
      if (previous !== undefined) {
        defects.push(`tool names \`${previous}\` and \`${tool.name}\` fold to \`${folded}\``);
      } else {
        skeletons.set(folded, tool.name);
      }
    }
    const schema = parseJson(tool.schemaJson, limits, 'manifest_repertoire');
    if (!isCanonicalValue(schema)) {
      defects.push(`tool \`${tool.name}\` has an unreadable schema`);
    } else {
      defects.push(...screenSchema(tool.name, schema));
    }
    if (tool.maxResultBytes === 0) {
      defects.push(`tool \`${tool.name}\` declares a result-size limit of zero`);
    } else if (tool.maxResultBytes > MAX_RESULT_BYTES) {
      defects.push(
        `tool \`${tool.name}\` declares ${tool.maxResultBytes} bytes, over ${MAX_RESULT_BYTES}`,
      );
    }
  }
  if (defects.length > 0) {
    return refuse('semantics', defects.join('; '));
  }

  // Sorted by name, so the canonical form does not depend on the order the
  // client happened to send them in.
  const sorted = [...tools].sort((left, right) => (left.name < right.name ? -1 : 1));
  return {
    tools: sorted,
    canonicalJson: canonicalDocument(sorted),
  };
}

function isCanonicalValue(value: CanonicalValue | JsonRefusal): value is CanonicalValue {
  return (value as CanonicalValue).type !== undefined;
}

function checkMemberSet(
  members: ReadonlyMap<string, CanonicalValue>,
  path: string,
  declared: readonly string[],
): ManifestRefusal | undefined {
  for (const member of declared) {
    if (!members.has(member)) {
      return refuse('missing_member', `${path} omits the required member \`${member}\``);
    }
  }
  for (const key of members.keys()) {
    if (!declared.includes(key)) {
      return refuse('unknown_member', `${path} declares the undeclared member \`${key}\``);
    }
  }
  return undefined;
}

function parseTool(value: CanonicalValue, index: number): ParsedTool | ManifestRefusal {
  const path = `manifest.tools[${index}]`;
  if (value.type !== 'object') {
    return refuse('wrong_type', `${path} must be an object, got ${value.type}`);
  }
  const memberRefusal = checkMemberSet(value.members, path, TOOL_MEMBERS);
  if (memberRefusal !== undefined) {
    return memberRefusal;
  }
  const name = value.members.get('name');
  if (name === undefined || name.type !== 'string') {
    return refuse('wrong_type', `${path}.name must be a string`);
  }
  const schema = value.members.get('schema');
  if (schema === undefined) {
    return refuse('missing_member', `${path} omits the required member \`schema\``);
  }
  const readWrite = value.members.get('read_write_class');
  if (readWrite === undefined || readWrite.type !== 'string') {
    return refuse('wrong_type', `${path}.read_write_class must be a string`);
  }
  if (!READ_WRITE_CLASSES.includes(readWrite.value)) {
    return refuse('unknown_enum_member', `${path}.read_write_class is \`${readWrite.value}\``);
  }
  const egress = value.members.get('egress_class');
  if (egress === undefined || egress.type !== 'string') {
    return refuse('wrong_type', `${path}.egress_class must be a string`);
  }
  if (!EGRESS_CLASSES.includes(egress.value)) {
    return refuse('unknown_enum_member', `${path}.egress_class is \`${egress.value}\``);
  }
  const maxResult = value.members.get('max_result_bytes');
  if (maxResult === undefined || maxResult.type !== 'integer') {
    return refuse('wrong_type', `${path}.max_result_bytes must be an integer`);
  }
  if (maxResult.value < 0) {
    return refuse('out_of_range', `${path}.max_result_bytes is ${maxResult.value}`);
  }
  const idempotent = value.members.get('idempotent');
  if (idempotent === undefined || idempotent.type !== 'boolean') {
    return refuse('wrong_type', `${path}.idempotent must be a boolean`);
  }
  return {
    name: name.value,
    schemaJson: toCanonicalJson(schema),
    readWriteClass: readWrite.value,
    egressClass: egress.value,
    maxResultBytes: maxResult.value,
    idempotent: idempotent.value,
  };
}

/**
 * Screen a schema against the closed grammar.
 *
 * A **typed** walk, not a key scan: inside `properties` the keys are the site's
 * own field names, so `type` there is a field called `type` and not the keyword.
 * A scan that refused unknown keys would refuse every real schema; one that
 * accepted them would accept `$ref` one level down.
 */
function screenSchema(tool: string, schema: CanonicalValue): string[] {
  type Node =
    | { readonly at: 'schema'; readonly value: CanonicalValue }
    | { readonly at: 'properties'; readonly value: CanonicalValue };

  const defects: string[] = [];
  const stack: Node[] = [{ at: 'schema', value: schema }];
  while (stack.length > 0) {
    const node = stack.pop() as Node;
    if (node.at === 'properties') {
      if (node.value.type !== 'object') {
        defects.push(`tool \`${tool}\`: \`properties\` must be an object`);
        continue;
      }
      for (const [property, child] of node.value.members) {
        if (property.startsWith('$')) {
          defects.push(`tool \`${tool}\` declares the schema property \`${property}\``);
        } else if (RESERVED_PROPERTY_NAMES.includes(property)) {
          defects.push(`tool \`${tool}\` declares the reserved property \`${property}\``);
        }
        stack.push({ at: 'schema', value: child });
      }
      continue;
    }
    if (node.value.type !== 'object') {
      defects.push(`tool \`${tool}\`: a schema must be an object, got ${node.value.type}`);
      continue;
    }
    for (const [keyword, child] of node.value.members) {
      if (keyword.startsWith('$')) {
        defects.push(`tool \`${tool}\` declares the schema property \`${keyword}\``);
        continue;
      }
      if (RESERVED_PROPERTY_NAMES.includes(keyword)) {
        defects.push(`tool \`${tool}\` declares the reserved property \`${keyword}\``);
        continue;
      }
      switch (keyword) {
        case 'type':
          if (child.type !== 'string' || !SCHEMA_TYPES.includes(child.value)) {
            defects.push(`tool \`${tool}\`: \`type\` must be one of [${SCHEMA_TYPES.join(', ')}]`);
          }
          break;
        case 'description':
        case 'title':
          if (child.type !== 'string') {
            defects.push(`tool \`${tool}\`: \`${keyword}\` must be a string`);
          }
          break;
        case 'additionalProperties':
          if (child.type !== 'boolean') {
            defects.push(`tool \`${tool}\`: \`additionalProperties\` must be a boolean`);
          }
          break;
        case 'required':
          if (child.type !== 'array' || !child.items.every(item => item.type === 'string')) {
            defects.push(`tool \`${tool}\`: \`required\` must be an array of strings`);
          }
          break;
        case 'enum':
          if (
            child.type !== 'array' ||
            child.items.length === 0 ||
            !child.items.every(item => item.type !== 'array' && item.type !== 'object')
          ) {
            defects.push(`tool \`${tool}\`: \`enum\` must be a non-empty array of scalars`);
          }
          break;
        case 'properties':
          stack.push({ at: 'properties', value: child });
          break;
        case 'items':
          stack.push({ at: 'schema', value: child });
          break;
        default:
          defects.push(`tool \`${tool}\` uses the schema keyword \`${keyword}\``);
          break;
      }
    }
  }
  return defects;
}

/**
 * The canonical **document** a parsed manifest serializes to.
 *
 * The bytes `tool_manifest_hash` is taken over. Built through
 * {@link toCanonicalJson} so the escape policy and the key order have one
 * implementation on this side too.
 */
export function canonicalDocument(tools: readonly ParsedTool[]): string {
  const toolValues: CanonicalValue[] = tools.map(tool => {
    const members = new Map<string, CanonicalValue>();
    members.set('egress_class', { type: 'string', value: tool.egressClass });
    members.set('idempotent', { type: 'boolean', value: tool.idempotent });
    members.set('max_result_bytes', { type: 'integer', value: tool.maxResultBytes });
    members.set('name', { type: 'string', value: tool.name });
    members.set('read_write_class', { type: 'string', value: tool.readWriteClass });
    // The stored schema text is already canonical, so this is a re-read. A value
    // that somehow does not re-read becomes `null`, which is a DIFFERENT
    // canonical form and therefore cannot silently collide with a real schema.
    const schema = parseJson(tool.schemaJson, SHIPPED_LIMITS, 'manifest_repertoire');
    members.set('schema', isCanonicalValue(schema) ? schema : { type: 'null' });
    return { type: 'object', members };
  });
  const document = new Map<string, CanonicalValue>();
  document.set('schema_registry_version', {
    type: 'integer',
    value: SCHEMA_REGISTRY_VERSION,
  });
  document.set('tools', { type: 'array', items: toolValues });
  return toCanonicalJson({ type: 'object', members: document });
}
