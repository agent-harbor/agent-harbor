/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M14** verification: `t_tool_manifest_parser_differential` — the browser
 * half.
 *
 * # What this test is for
 *
 * `tool_manifest_hash` is frozen into consent, into the signed
 * `authorization_request_v1`, into `page_attestation` and re-checked at the relay.
 * If the components do not compute the **same** hash over the **same** effective
 * manifest, a malicious client shows one manifest and enforces another — a
 * confused-deputy attack against the consent screen itself.
 *
 * Three of the components share one Rust module. The fourth is the site's own
 * page, which cannot call it, so `../src/manifest.ts` is an **independent
 * transcription** of the same written grammar — no shared code, no shared
 * generated artifact. This test is the differential between them:
 * `src/generated/manifest-vectors.ts` carries inputs written by hand and outcomes
 * *measured* by the Rust parser, and every one of them must reach the same
 * outcome here.
 *
 * # Why the vectors are not the whole test
 *
 * A differential proves the two implementations agree; it cannot prove either is
 * right. So this file also carries **hand-written canonical expectations** a
 * human can read — the two escapes, the key order, the integer form — because a
 * hash agreeing with a hash says nothing about whether the bytes are the ones the
 * grammar specifies.
 *
 * And it carries the four ceilings the committed vectors deliberately omit
 * (`too_large`, `too_many_nodes`, `too_many_object_members`,
 * `too_many_array_items`), exercised here at **reduced** ceilings. The Rust side
 * records the omission in `vectors::CLASSES_NOT_IN_VECTORS` with the reason; this
 * is the other half of closing it, so "not in the vectors" does not become "not
 * tested on this side".
 */

import { describe, expect, it } from 'vitest';

import {
  MANIFEST_ASCII_CASE_FOLD,
  MANIFEST_FOLDS_BY_SCRIPT,
  MANIFEST_FOLD_TABLE,
  MANIFEST_NON_IDENTITY_FOLD_COUNT,
} from '../src/generated/manifest-fold-table.js';
import { MANIFEST_VECTORS } from '../src/generated/manifest-vectors.js';
import {
  MAX_SAFE_MANIFEST_INTEGER,
  MAX_TOOL_NAME_BYTES,
  REPERTOIRE,
  SHIPPED_LIMITS,
  canonicalDocument,
  identifierScripts,
  isRefusal,
  parseJson,
  parsePayload,
  parseToolManifest,
  screenIdentifier,
  screenString,
  scriptOf,
  skeleton,
  skeletonChar,
  toCanonicalJson,
  utf8Length,
  type CanonicalValue,
  type ManifestLimits,
} from '../src/manifest.js';

/** The shipped ceilings with one member overridden. */
function limits(overrides: Partial<ManifestLimits>): ManifestLimits {
  return { ...SHIPPED_LIMITS, ...overrides };
}

/** A well-formed tool object, as text. */
function toolText(name: string): string {
  return `{"name":"${name}","schema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false},"read_write_class":"read","egress_class":"provider-only","max_result_bytes":65536,"idempotent":true}`;
}

/** A manifest document over the named tools, parsed. */
function manifestOf(names: readonly string[]): ReturnType<typeof parseToolManifest> {
  const tools = names.map(toolText).join(',');
  return parseToolManifest(`{"schema_registry_version":1,"tools":[${tools}]}`);
}

/** `U+XXXX` as written in the pinned artifact, back to its character. */
function fromPinned(codePoint: string): string {
  expect(codePoint, 'the artifact renders every code point as `U+XXXX`').toMatch(
    /^U\+[0-9A-F]{4,6}$/,
  );
  return String.fromCodePoint(Number.parseInt(codePoint.slice(2), 16));
}

describe('t_tool_manifest_parser_differential', () => {
  it('reaches the Rust parser’s outcome for every conformance vector', () => {
    expect(MANIFEST_VECTORS.length).toBeGreaterThan(20);
    let accepted = 0;
    let rejected = 0;
    for (const vector of MANIFEST_VECTORS) {
      const outcome = parseToolManifest(vector.input);
      if (vector.outcome === 'accepted') {
        accepted += 1;
        expect(isRefusal(outcome), `${vector.id}: ${JSON.stringify(outcome)}`).toBe(false);
        if (isRefusal(outcome)) {
          continue;
        }
        // The canonical BYTES must be identical. This is the half of the hash
        // contract this side can carry: the Rust side pins the hash to these
        // bytes, and the composition is hash agreement without either side
        // reimplementing the other's SHA-256.
        expect(outcome.canonicalJson, vector.id).toBe(vector.canonical);
      } else {
        rejected += 1;
        expect(isRefusal(outcome), `${vector.id}: expected a refusal`).toBe(true);
        if (!isRefusal(outcome)) {
          continue;
        }
        expect(outcome.refusalClass, `${vector.id}: ${outcome.detail}`).toBe(vector.class);
      }
    }
    // Both directions are exercised: a differential in which everything is
    // refused would agree perfectly and prove nothing.
    expect(accepted).toBeGreaterThanOrEqual(4);
    expect(rejected).toBeGreaterThanOrEqual(15);
  });

  it('agrees that tool order and whitespace do not change the canonical form', () => {
    const byId = new Map(MANIFEST_VECTORS.map(vector => [vector.id, vector]));
    const unsorted = byId.get('accepted_two_tools_unsorted');
    const sorted = byId.get('accepted_two_tools_sorted');
    const plain = byId.get('accepted_one_tool');
    const spaced = byId.get('accepted_whitespace_and_member_order');
    expect(unsorted?.outcome).toBe('accepted');
    expect(sorted?.outcome).toBe('accepted');
    expect(plain?.outcome).toBe('accepted');
    expect(spaced?.outcome).toBe('accepted');

    const canonicalOf = (input: string): string => {
      const parsed = parseToolManifest(input);
      if (isRefusal(parsed)) {
        throw new Error(`expected an accepted manifest: ${parsed.detail}`);
      }
      return parsed.canonicalJson;
    };
    expect(canonicalOf(unsorted?.input as string)).toBe(canonicalOf(sorted?.input as string));
    expect(canonicalOf(plain?.input as string)).toBe(canonicalOf(spaced?.input as string));
    // And the two DIFFERENT manifests do not collide, so the equalities above
    // are about invariance rather than about a constant.
    expect(canonicalOf(plain?.input as string)).not.toBe(canonicalOf(sorted?.input as string));
  });

  /**
   * The canonical form, against expectations a human can read.
   *
   * The differential above compares this implementation to the other one. These
   * compare it to the *written grammar*, which is what a differential cannot do.
   */
  it('produces the canonical form the grammar specifies', () => {
    const value = (text: string): CanonicalValue => {
      const parsed = parsePayload(text);
      if (isRefusal(parsed as never) || !('type' in (parsed as CanonicalValue))) {
        throw new Error(`fixture must parse: ${JSON.stringify(parsed)}`);
      }
      return parsed as CanonicalValue;
    };

    // No whitespace, ascending key order, integers as plain decimal.
    expect(toCanonicalJson(value('{ "b" : 2 , "a" : 1 }'))).toBe('{"a":1,"b":2}');
    expect(toCanonicalJson(value('[ 1 , 2 , 3 ]'))).toBe('[1,2,3]');
    expect(toCanonicalJson(value('{"z":{"y":[true,false,null]}}'))).toBe(
      '{"z":{"y":[true,false,null]}}',
    );
    // Exactly two escapes, and no others. `\n` cannot occur in an accepted
    // manifest string, so the canonical writer has no arm for it — which is a
    // property of the repertoire rather than of the writer.
    expect(toCanonicalJson(value('{"k":"a\\"b\\\\c"}'))).toBe('{"k":"a\\"b\\\\c"}');
    expect(toCanonicalJson(value('"/"'))).toBe('"/"');
    // Negative integers, and the safe bound exactly.
    expect(toCanonicalJson(value('-1'))).toBe('-1');
    expect(toCanonicalJson(value(String(MAX_SAFE_MANIFEST_INTEGER)))).toBe(
      String(MAX_SAFE_MANIFEST_INTEGER),
    );
  });

  it('needs only two escapes across the whole repertoire', () => {
    let escaped = 0;
    let total = 0;
    for (const range of REPERTOIRE) {
      for (let codePoint = range.first; codePoint <= range.last; codePoint += 1) {
        const char = String.fromCodePoint(codePoint);
        total += 1;
        const rendered = toCanonicalJson({ type: 'string', value: char });
        const expected = char === '"' ? '"\\""' : char === '\\' ? '"\\\\"' : `"${char}"`;
        expect(rendered, `U+${codePoint.toString(16)}`).toBe(expected);
        if (char === '"' || char === '\\') {
          escaped += 1;
        }
      }
    }
    expect(escaped).toBe(2);
    expect(total).toBeGreaterThan(200);
  });

  it('keeps the repertoire sorted, disjoint and NFC-closed', () => {
    for (let index = 1; index < REPERTOIRE.length; index += 1) {
      const left = REPERTOIRE[index - 1];
      const right = REPERTOIRE[index];
      expect(left).toBeDefined();
      expect(right).toBeDefined();
      if (left === undefined || right === undefined) {
        continue;
      }
      expect(left.first).toBeLessThanOrEqual(left.last);
      expect(left.last).toBeLessThan(right.first);
    }
    // No combining mark, no singleton canonical mapping, no invisible or
    // directional control — independently transcribed, not derived from the
    // table, which would make this compare the table to itself.
    const excluded = [
      0x0300, 0x0301, 0x0327, 0x036f, 0x0483, 0x0591, 0x064b, 0x0e31, 0x1ab0, 0x1dc0, 0x20d0,
      0x302a, 0x3099, 0xfe00, 0xfe0f, 0xfe20, 0x0340, 0x0341, 0x0343, 0x0374, 0x037e, 0x0387,
      0x2126, 0x212a, 0x212b, 0x2329, 0x232a, 0x0000, 0x001f, 0x007f, 0x0085, 0x00a0, 0x00ad,
      0x200b, 0x200d, 0x200e, 0x202e, 0x2066, 0xfeff, 0xfffd,
    ];
    for (const codePoint of excluded) {
      expect(scriptOf(codePoint), `U+${codePoint.toString(16)}`).toBeUndefined();
    }
    // A decomposed accented letter and a bidi override are both refused through
    // the public screen, not only by the table lookup.
    expect(screenString('réad')?.kind).toBe('not_in_repertoire');
    expect(screenString('read‮cod')?.kind).toBe('not_in_repertoire');
    expect(screenString('read_doc-1.2')).toBeUndefined();
  });

  it('screens identifiers for script mixing, confusability and length', () => {
    // Positive control first.
    expect(screenIdentifier('read_doc')).toBeUndefined();
    // Mixed script: one Cyrillic `a`.
    expect(screenIdentifier('reаd_doc')?.kind).toBe('mixed_script');
    expect(identifierScripts('reаd_doc')).toEqual(['latin', 'cyrillic']);
    // Letterless.
    expect(screenIdentifier('---')?.kind).toBe('no_letters');
    // Length, in UTF-8 bytes, exactly at and one past. A transcription using
    // `String.length` would accept a Greek name the Rust side refuses.
    const greek = 'α'; // two UTF-8 bytes, one UTF-16 code unit
    expect(utf8Length(greek)).toBe(2);
    const atBound = greek.repeat(MAX_TOOL_NAME_BYTES / 2);
    expect(utf8Length(atBound)).toBe(MAX_TOOL_NAME_BYTES);
    expect(screenIdentifier(atBound)).toBeUndefined();
    const pastBound = `${atBound}${greek}`;
    expect(screenIdentifier(pastBound)?.kind).toBe('too_long');

    // Skeleton folds, and the one that deliberately does not.
    expect(skeleton('ox')).toBe(skeleton('ох'));
    expect(skeletonChar('1')).toBe(skeletonChar('l'));
    expect(skeletonChar('I')).toBe(skeletonChar('l'));
    expect(skeletonChar('0')).toBe(skeletonChar('o'));
    expect(skeletonChar('i')).not.toBe(skeletonChar('l'));
    // Near misses that must NOT fold: an extension, a prefix, a one-letter
    // difference. A degraded comparison would collapse these.
    expect(skeleton('read')).not.toBe(skeleton('reads'));
    expect(skeleton('read')).not.toBe(skeleton('rea'));
    expect(skeleton('read')).not.toBe(skeleton('reab'));
  });

  /**
   * The fail-open M14 residual 2 discloses, pinned — **both** spellings.
   *
   * Four places print the same example of the missing `þ → p` fold: this
   * package's `SKELETON` doc comment, `manifest::text`'s module docs and two
   * ledger paragraphs. Round-5 verification found all four had written it with a
   * Cyrillic `а` (U+0430) rather than an ASCII `a`, which makes the printed
   * string **mixed-script** and therefore refused — the opposite of the sentence
   * containing it, and wrong in the dangerous direction: a reader who pastes the
   * printed string sees a refusal and concludes the fail-open is already guarded.
   *
   * So both spellings are pinned, with one variable between them. When residual 2
   * lands real UTS-39 fold data the first expectation flips to a refusal, which
   * is how this becomes the residual's closing test on this side too.
   */
  it('accepts the disclosed `þaypal` fail-open and refuses its Cyrillic mis-spelling', () => {
    const thornAscii = 'þaypal'; // þaypal — every letter Latin
    const thornCyrillic = 'þаypal'; // þаypal — the Cyrillic mis-spelling
    expect(thornAscii, 'the two spellings must differ').not.toBe(thornCyrillic);

    // `þ` does not fold to `p`. That IS the disclosure; if it ever does, the four
    // disclosure sites must be rewritten as closed rather than open.
    expect(skeletonChar('þ')).not.toBe('p');
    expect(identifierScripts(thornAscii), 'the example must be single-script').toEqual(['latin']);
    expect(screenIdentifier(thornAscii)).toBeUndefined();
    const accepted = manifestOf([thornAscii, 'paypal']);
    expect(
      isRefusal(accepted),
      '`þaypal` beside `paypal` is the fail-open residual 2 discloses and is accepted today',
    ).toBe(false);

    // One variable changed: the ASCII `a` becomes U+0430.
    expect(identifierScripts(thornCyrillic)).toEqual(['latin', 'cyrillic']);
    expect(screenIdentifier(thornCyrillic)?.kind).toBe('mixed_script');
    const refused = manifestOf([thornCyrillic, 'paypal']);
    expect(isRefusal(refused), 'the Cyrillic mis-spelling is refused').toBe(true);
    if (isRefusal(refused)) {
      expect(refused.refusalClass).toBe('semantics');
      expect(refused.detail).toContain('mixed_script');
    }
  });

  /**
   * **Every arm of the fold table**, swept — the TypeScript twin of the Rust
   * side's `t_manifest_confusable_and_mixed_script_names_refused`.
   *
   * # Why this exists, which is a defect it was written in response to
   *
   * The ad-hoc assertions above exercise exactly **five** arms of the fold table
   * out of 131 — `о` (U+043E), `х` (U+0445), `1`, `I` and `0`. Counted, not
   * estimated: those are every code point in `'ox'`/`'ох'` and the three
   * `skeletonChar` pairs, and the rest of the block is near-misses that must NOT
   * fold.
   * The Rust side learned that is not enough: its census found that a dropped
   * Cyrillic arm (`а` no longer folding to `a`) SURVIVED the whole suite, because
   * the only confusable fixture used `ox`/`ох`. The fix there was this sweep.
   *
   * It was not carried here, and the campaign standard's rule that *verdicts do
   * not transfer between independent transcriptions* was read as excusing this
   * side rather than obliging it. The cost was measured: `SKELETON` folded
   * `U+03C5` GREEK SMALL LETTER UPSILON to `y` where UTS-39 and the Rust side say
   * `u`, and no assertion on either side could see it.
   *
   * # Construction, and both details matter
   *
   * * The two names must each be **single-script**, or the refusal is
   *   `mixed_script` and the test proves the wrong thing. For a code point with a
   *   script that is `cc` versus `ff`; for a Common code point (the digits `0`
   *   and `1`) `cc` would be letterless, so it is `cf` versus `ff`, which is
   *   single-script Latin on both sides.
   * * The refusal is asserted to be **about the fold**: `refusalClass` is
   *   `semantics` for every naming defect, so the detail must name the fold and
   *   must not name `mixed_script` or `no_letters`.
   */
  it('folds every arm of the table and refuses every folded pair', () => {
    const byScript = new Map<string, number>();
    let folded = 0;
    for (const range of REPERTOIRE) {
      for (let codePoint = range.first; codePoint <= range.last; codePoint += 1) {
        const char = String.fromCodePoint(codePoint);
        const target = skeletonChar(char);
        if (target === char) {
          continue;
        }
        folded += 1;
        byScript.set(range.script, (byScript.get(range.script) ?? 0) + 1);
        const label = `U+${codePoint.toString(16).padStart(4, '0')}`;
        // The fold target must be its own skeleton, or this sweep compares two
        // folded forms and passes vacuously.
        expect(skeletonChar(target), `${label}: the target \`${target}\``).toBe(target);
        const confusable = range.script === 'common' ? `${char}${target}` : `${char}${char}`;
        const plain = `${target}${target}`;
        expect(confusable, `${label}: the pair must be two DIFFERENT names`).not.toBe(plain);
        expect(skeleton(confusable), label).toBe(skeleton(plain));
        // Single-script on both sides, asserted rather than assumed.
        expect(identifierScripts(confusable), `${label}: \`${confusable}\``).toHaveLength(1);
        expect(identifierScripts(plain), `${label}: \`${plain}\``).toHaveLength(1);
        const outcome = manifestOf([confusable, plain]);
        expect(isRefusal(outcome), `${label}: \`${confusable}\` beside \`${plain}\``).toBe(true);
        if (!isRefusal(outcome)) {
          continue;
        }
        expect(outcome.refusalClass, label).toBe('semantics');
        expect(outcome.detail, `${label}: must be refused AS a fold`).toContain(
          `fold to \`${plain}\``,
        );
        expect(outcome.detail, `${label}: must not be a mixed-script refusal`).not.toContain(
          'mixed_script',
        );
        expect(outcome.detail, `${label}: must not be a letterless refusal`).not.toContain(
          'no_letters',
        );
      }
    }

    // ---- The counts are an INDEPENDENT transcription, and they are EXACT ----
    //
    // This sweep is driven by `skeletonChar` itself, so it cannot see an arm
    // REMOVED from `SKELETON`: the code point stops folding, the guard above
    // skips it, and the loop simply gets shorter. That is the census standard's
    // axis-3 shape, and the Rust side's first draft of the same sweep had it —
    // `>= 130` against a true 131 let a deletion survive its own fix. So the
    // numbers are literals transcribed here, compared for EQUALITY, per script,
    // and NOT read from the generated artifact: a floor is not a transcription,
    // and a number imported from the other side's artifact is not an independent
    // one.
    expect([...byScript.entries()].sort()).toEqual([
      ['common', 2],
      ['cyrillic', 24],
      ['greek', 24],
      ['latin', 81],
    ]);
    expect(folded).toBe(131);
    // And the numbers the artifact declares must be the numbers just measured,
    // which is what makes the two implementations' sweeps comparable at all.
    expect([...MANIFEST_FOLDS_BY_SCRIPT].sort()).toEqual([
      ['common', 2],
      ['cyrillic', 24],
      ['greek', 24],
      ['latin', 81],
    ]);
    expect(MANIFEST_NON_IDENTITY_FOLD_COUNT).toBe(folded);
  });

  /**
   * `skeletonChar` agrees with the **pinned fold-table artifact**, row for row.
   *
   * The sweep above proves every arm of *this* table is enforced. It cannot see
   * that the other implementation's table says something else, which is exactly
   * what had happened: both carried 108 explicit entries over the same 108 code
   * points and one target disagreed. `src/generated/manifest-fold-table.ts` is a
   * third, independent transcription of the mapping; the Rust side asserts
   * against its own copy in `t_manifest_fold_table_matches_the_pinned_artifact`,
   * and `just check-cross-tree-generated-artifacts` compares the two committed
   * copies byte for byte.
   */
  it('the fold table matches the pinned artifact', () => {
    expect(MANIFEST_FOLD_TABLE).toHaveLength(108);
    const pinned = new Set<string>();
    let previous = -1;
    for (const row of MANIFEST_FOLD_TABLE) {
      const from = fromPinned(row.from);
      const to = fromPinned(row.to);
      const label = row.from;
      // Sorted and duplicate-free, so the artifact is a function and no row can
      // be shadowed by a later one a reader never reaches.
      const codePoint = from.codePointAt(0) as number;
      expect(codePoint, `${label}: the artifact must be sorted`).toBeGreaterThan(previous);
      previous = codePoint;
      pinned.add(from);
      expect(scriptOf(codePoint), `${label} is pinned but outside the repertoire`).toBeDefined();
      expect(skeletonChar(from), `${label} is pinned to fold to \`${to}\``).toBe(to);
      expect(skeletonChar(to), `${label}: the target \`${to}\` must be its own skeleton`).toBe(to);
    }
    expect(pinned.size).toBe(108);

    // The declared ASCII case-fold rule, over every capital the pinned rows do
    // NOT name. `I` and `O` are named, because they fold to `l` and `o` rather
    // than to their own lowercase.
    const first = fromPinned(MANIFEST_ASCII_CASE_FOLD.first).codePointAt(0) as number;
    const last = fromPinned(MANIFEST_ASCII_CASE_FOLD.last).codePointAt(0) as number;
    let byRule = 0;
    for (let codePoint = first; codePoint <= last; codePoint += 1) {
      const char = String.fromCodePoint(codePoint);
      if (pinned.has(char)) {
        continue;
      }
      byRule += 1;
      expect(skeletonChar(char)).toBe(char.toLowerCase());
    }
    expect(byRule).toBe(24);

    // Closure: every repertoire code point that folds is either a pinned row or
    // covered by the declared rule. Without this the artifact would pin 108 rows
    // while this implementation quietly folded a 109th nobody agreed to.
    let folded = 0;
    for (const range of REPERTOIRE) {
      for (let codePoint = range.first; codePoint <= range.last; codePoint += 1) {
        const char = String.fromCodePoint(codePoint);
        if (skeletonChar(char) === char) {
          continue;
        }
        folded += 1;
        const covered = pinned.has(char) || (codePoint >= first && codePoint <= last);
        expect(
          covered,
          `U+${codePoint.toString(16)} folds but the artifact does not cover it`,
        ).toBe(true);
      }
    }
    expect(folded).toBe(MANIFEST_NON_IDENTITY_FOLD_COUNT);

    // The row this artifact exists for, asserted by name so a future reader
    // cannot lose the case to a refactor.
    expect(skeletonChar('υ')).toBe('u');
    expect(skeletonChar('Υ')).toBe('y');
    expect(skeletonChar('υ')).not.toBe(skeletonChar('Υ'));
  });

  it('rejects duplicate object keys rather than resolving them', () => {
    const duplicated = '{"a":1,"a":2}';
    const outcome = parseJson(duplicated);
    expect(isRefusal(outcome as never) || 'kind' in (outcome as object)).toBe(true);
    expect((outcome as { kind: string }).kind).toBe('duplicate_key');
    // Both resolutions parse, to different canonical forms — so the duplicate
    // was genuinely ambiguous and refusing it is not decoration.
    expect(toCanonicalJson(parseJson('{"a":1}') as CanonicalValue)).toBe('{"a":1}');
    expect(toCanonicalJson(parseJson('{"a":2}') as CanonicalValue)).toBe('{"a":2}');
  });

  it('admits integers only, in the range JavaScript represents exactly', () => {
    for (const literal of ['1.5', '1e3', '1E3', '-2.0']) {
      expect((parseJson(literal) as { kind: string }).kind, literal).toBe('non_integer_number');
    }
    for (const literal of ['007', '-01']) {
      expect((parseJson(literal) as { kind: string }).kind, literal).toBe('malformed');
    }
    expect(parseJson(String(MAX_SAFE_MANIFEST_INTEGER))).toEqual({
      type: 'integer',
      value: MAX_SAFE_MANIFEST_INTEGER,
    });
    expect((parseJson(String(MAX_SAFE_MANIFEST_INTEGER + 1)) as { kind: string }).kind).toBe(
      'integer_out_of_range',
    );
    expect((parseJson(`-${MAX_SAFE_MANIFEST_INTEGER + 1}`) as { kind: string }).kind).toBe(
      'integer_out_of_range',
    );
  });

  /**
   * The structural ceilings the committed vectors deliberately omit, exercised
   * here at reduced ceilings — so "not in the vectors" does not become "not
   * tested on this side".
   *
   * Each has a fixture **exactly at** the bound and **exactly one past** it,
   * both derived from the limit value rather than from a literal.
   */
  it('the structural ceilings are exact', () => {
    // max_bytes, with the ordering that matters: over-size text that is ALSO
    // malformed must be `too_large`, and the same text at the bound must be
    // `malformed` — proving the scan runs when the ceiling permits it.
    const byteLimits = limits({ maxBytes: 64 });
    expect((parseJson('!'.repeat(64), byteLimits) as { kind: string }).kind).toBe('malformed');
    expect((parseJson('!'.repeat(65), byteLimits) as { kind: string }).kind).toBe('too_large');

    // max_depth, with the same ordering: the over-deep document is terminated
    // with garbage a descending reader would reach first.
    const depthLimits = limits({ maxDepth: 4 });
    expect(parseJson(`${'['.repeat(4)}1${']'.repeat(4)}`, depthLimits)).toHaveProperty('type');
    expect((parseJson(`${'['.repeat(5)}!`, depthLimits) as { kind: string }).kind).toBe('too_deep');
    expect((parseJson(`${'['.repeat(4)}!`, depthLimits) as { kind: string }).kind).toBe(
      'malformed',
    );

    // max_nodes: `[1,2,3]` is four nodes.
    const nodeLimits = limits({ maxNodes: 4 });
    expect(parseJson('[1,2,3]', nodeLimits)).toHaveProperty('type');
    expect((parseJson('[1,2,3,4]', nodeLimits) as { kind: string }).kind).toBe('too_many_nodes');

    // max_object_members.
    const memberLimits = limits({ maxObjectMembers: 3 });
    const object = (count: number): string =>
      `{${Array.from({ length: count }, (_, index) => `"k${index}":${index}`).join(',')}}`;
    expect(parseJson(object(3), memberLimits)).toHaveProperty('type');
    expect((parseJson(object(4), memberLimits) as { kind: string }).kind).toBe(
      'too_many_object_members',
    );

    // max_array_items.
    const itemLimits = limits({ maxArrayItems: 3 });
    const array = (count: number): string =>
      `[${Array.from({ length: count }, (_, index) => String(index)).join(',')}]`;
    expect(parseJson(array(3), itemLimits)).toHaveProperty('type');
    expect((parseJson(array(4), itemLimits) as { kind: string }).kind).toBe('too_many_array_items');

    // max_string_bytes, including the UNTERMINATED case: the scan must stop at
    // the ceiling rather than run to the end of the input looking for a quote.
    const stringLimits = limits({ maxStringBytes: 8 });
    expect(parseJson(`"${'a'.repeat(8)}"`, stringLimits)).toEqual({
      type: 'string',
      value: 'a'.repeat(8),
    });
    expect((parseJson(`"${'a'.repeat(9)}"`, stringLimits) as { kind: string }).kind).toBe(
      'string_too_long',
    );
    expect((parseJson(`"${'a'.repeat(800)}`, stringLimits) as { kind: string }).kind).toBe(
      'string_too_long',
    );
    expect((parseJson(`"${'a'.repeat(7)}`, stringLimits) as { kind: string }).kind).toBe(
      'malformed',
    );

    // max_tools.
    const toolLimits = limits({ maxTools: 1 });
    const tool = (name: string): string =>
      `{"name":"${name}","schema":{},"read_write_class":"read","egress_class":"none","max_result_bytes":16,"idempotent":true}`;
    expect(
      isRefusal(
        parseToolManifest(`{"schema_registry_version":1,"tools":[${tool('a')}]}`, toolLimits),
      ),
    ).toBe(false);
    const over = parseToolManifest(
      `{"schema_registry_version":1,"tools":[${tool('a')},${tool('b')}]}`,
      toolLimits,
    );
    expect(isRefusal(over)).toBe(true);
    if (isRefusal(over)) {
      expect(over.refusalClass).toBe('too_many_tools');
    }
  });

  /**
   * A deeply nested payload terminates rather than exhausting the stack.
   *
   * The reader carries its own stack, so this is a refusal and not a
   * `RangeError: Maximum call stack size exceeded` — which is what a recursive
   * transcription would produce, and which a site's page would surface as an
   * unhandled exception on attacker-chosen input.
   */
  it('bounds a 100 000-deep payload without exhausting the stack', () => {
    const deep = `${'['.repeat(100_000)}${']'.repeat(100_000)}`;
    const outcome = parsePayload(deep);
    expect((outcome as { kind: string }).kind).toBe('too_deep');
    // The control at a safe depth reaches a LATER decision, proving the walk
    // really runs rather than the input being refused for another reason.
    expect(parsePayload('[[[1]]]')).toHaveProperty('type');
  });

  /**
   * String reading is **linear**, not quadratic.
   *
   * A regression guard for a real defect in this reader: an earlier draft called
   * `utf8Length(out)` at the top of every character's iteration, which walks the
   * whole accumulated string each time and makes reading an n-byte string O(n²).
   * That is a resource-exhaustion path a bound on the *result* does nothing about
   * — the input is well inside every ceiling and the parse still costs quadratic
   * time — and it is reachable from a site's page with attacker-chosen content.
   *
   * The guard is a size gap of about four orders of magnitude rather than a
   * timing threshold: at 200 000 characters the quadratic form is ~2·10¹⁰
   * character visits and cannot finish inside any test timeout, while the linear
   * form is a few milliseconds. `vitest`'s default timeout is therefore the
   * assertion, and the margin is large enough that machine speed does not enter
   * into it.
   *
   * The document is split into many strings each inside `maxStringBytes`, because
   * a single 200 KB string would be refused by the string ceiling before the cost
   * was paid.
   */
  it('reads strings in linear time', () => {
    const chunk = 'a'.repeat(4_000);
    const items = Array.from({ length: 50 }, () => `"${chunk}"`).join(',');
    const document = `{"p":[${items}]}`;
    expect(document.length).toBeGreaterThan(200_000);
    expect(document.length).toBeLessThan(SHIPPED_LIMITS.maxBytes);
    expect(parsePayload(document)).toHaveProperty('type');
  });

  /**
   * The payload policy carries every ceiling and **not** the repertoire.
   *
   * A site's own content is in whatever script its users write; applying the
   * identifier repertoire to it would refuse every non-Latin site and buy
   * nothing, because a payload is neither hashed nor rendered as an identifier.
   */
  it('applies the ceilings but not the repertoire to payloads', () => {
    expect(parsePayload('{"note":"こんにちは"}')).toHaveProperty('type');
    const refusal = parseJson('{"note":"こ"}');
    expect((refusal as { kind: string }).kind).toBe('text');
    // Ceilings still apply.
    expect((parsePayload('{"a":1,"a":2}') as { kind: string }).kind).toBe('duplicate_key');
  });

  /** The canonical document is built through the one encoder on this side too. */
  it('builds the canonical document through the shared encoder', () => {
    const parsed = parseToolManifest(
      MANIFEST_VECTORS.find(vector => vector.id === 'accepted_one_tool')?.input as string,
    );
    expect(isRefusal(parsed)).toBe(false);
    if (isRefusal(parsed)) {
      return;
    }
    expect(canonicalDocument(parsed.tools)).toBe(parsed.canonicalJson);
    // And re-parsing the canonical form reproduces it, which is the stability
    // the freeze depends on.
    const round = parseToolManifest(parsed.canonicalJson);
    expect(isRefusal(round)).toBe(false);
    if (!isRefusal(round)) {
      expect(round.canonicalJson).toBe(parsed.canonicalJson);
    }
  });
});
