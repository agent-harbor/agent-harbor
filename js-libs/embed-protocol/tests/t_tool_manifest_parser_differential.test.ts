/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M14** verification: `t_tool_manifest_parser_differential` — the browser
 * half. **M27 unit 2** closes M14 residual 2's cross-language half here.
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
 * page, which cannot call it, so `../src/manifest.ts` implements the same
 * grammar independently.
 *
 * # Diffed against the ARTIFACT, never against the other implementation
 *
 * This is the structural rule M27 unit 2 was written to honour, and it is not a
 * detail of presentation. M14's two fold tables each carried 108 rows over the
 * same 108 code points with exactly one target different, and that was found by
 * eye — which means they had never been compared wholesale. The repair is not
 * "compare them to each other harder": making two implementations agree with
 * each other is how both end up wrong together, which is the tautology the
 * second implementation exists to break.
 *
 * So every comparison below has the **committed artifact** on one side:
 *
 * * `platform/api/third-party-manifest-fold-table.json` — read from disk, by
 *   path, and diffed as SETS in both directions against the table this side
 *   uses. The reader is calibrated first with a known-present positive and a
 *   known-absent negative, because a reader that finds nothing makes every
 *   silence meaningless.
 * * `src/generated/manifest-screen-tables.ts` — the derived character domains
 *   and script data, with every declared count re-derived here by an
 *   independent walk.
 * * `src/generated/manifest-vectors.ts` — inputs written by hand with outcomes
 *   **measured** by the Rust parser, so a canonical-byte equality here is a
 *   cross-language equality and not a restatement of intent.
 *
 * And the artifact is compared to **upstream** by
 * `python3 platform/scripts/derive-unicode-security-tables.py --check`, which
 * refetches `confusables.txt`, `IdentifierStatus.txt` and
 * `DerivedGeneralCategory.txt` and fails naming any file whose bytes differ.
 * That is the third link, and it is the one that makes the artifact an authority
 * rather than a shared opinion.
 *
 * # Why the artifact is not the whole test
 *
 * An artifact comparison proves this implementation carries the agreed data. It
 * cannot prove the **algorithm** over that data is the agreed one. So this file
 * also carries:
 *
 * * **hand-written canonical expectations** a human can read — the two escapes,
 *   the key order, the integer form;
 * * **whole-domain sweeps** over all 33 820 admitted identifier code points,
 *   reproducing totals the Rust side measured, which is where a lowercase
 *   applied to a whole string rather than per code point, a wrong pass count or
 *   a normalizer at a different Unicode revision becomes a failing test;
 * * the four ceilings the committed vectors deliberately omit
 *   (`too_large`, `too_many_nodes`, `too_many_object_members`,
 *   `too_many_array_items`), exercised at **reduced** ceilings. The Rust side
 *   records the omission in `vectors::CLASSES_NOT_IN_VECTORS` with the reason;
 *   this is the other half of closing it, so "not in the vectors" does not
 *   become "not tested on this side".
 */

import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import {
  MANIFEST_CONFUSABLES_SHA256,
  MANIFEST_FOLD_TABLE,
  MANIFEST_LOWERCASE_FOLD,
  MANIFEST_MAX_SKELETON_EXPANSION,
  MANIFEST_RESTRICTION_LEVEL,
  MANIFEST_SKELETON_PASSES,
  MANIFEST_UTS39_VERSION,
} from '../src/generated/manifest-fold-table.js';
import {
  MANIFEST_HIGHLY_RESTRICTIVE_SETS,
  MANIFEST_IDENTIFIER_ALLOWED,
  MANIFEST_IDENTIFIER_ALLOWED_COUNT,
  MANIFEST_MAX_OBJECT_KEY_CODE_POINT,
  MANIFEST_NFC_UNSTABLE_CODE_POINTS,
  MANIFEST_NFD_SWEEP,
  MANIFEST_NORMALIZATION_DATA_VERSION,
  MANIFEST_SCREEN_RESTRICTION_LEVEL,
  MANIFEST_SCREEN_UCD_VERSION,
  MANIFEST_SCRIPT_DATA_VERSION,
  MANIFEST_SKELETON_SWEEP,
  MANIFEST_STRING_ALLOWED,
  MANIFEST_STRING_ALLOWED_COUNT,
} from '../src/generated/manifest-screen-tables.js';
import { MANIFEST_VECTORS } from '../src/generated/manifest-vectors.js';
import {
  CONFUSABLE_FOLD_COUNT,
  IMPLEMENTED_SCHEMA_REGISTRY_VERSIONS,
  MAX_RESULT_BYTES,
  MAX_SAFE_MANIFEST_INTEGER,
  MAX_TOOL_NAME_BYTES,
  MAX_TOOL_TIMEOUT_MS,
  MIN_TOOL_TIMEOUT_MS,
  SHIPPED_LIMITS,
  canonicalDocument,
  compareByCodePoint,
  confusableFold,
  identifierCharAdmitted,
  identifierScripts,
  isHighlyRestrictive,
  isRefusal,
  maxResultBytesCountsAttachmentBytes,
  parseJson,
  parsePayload,
  parseToolManifest,
  rangeTableIsSorted,
  screenIdentifier,
  screenObjectKey,
  screenString,
  scriptDataOf,
  skeleton,
  skeletonOfCodePoint,
  skeletonPass,
  stringCharAdmitted,
  toCanonicalJson,
  toolMembersForVersion,
  utf8Length,
  type CanonicalValue,
  type ManifestLimits,
  type TextRefusal,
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

/** `U+XXXX`, or a space-separated run of them, as written in the artifact. */
function fromPinned(spelling: string): string {
  let out = '';
  for (const token of spelling.split(' ')) {
    expect(token, 'the artifact renders every code point as `U+XXXX`').toMatch(
      /^U\+[0-9A-F]{4,6}$/,
    );
    out += String.fromCodePoint(Number.parseInt(token.slice(2), 16));
  }
  return out;
}

/** Every code point a flat `[first, last, …]` range table admits, in order. */
function* codePointsOf(ranges: readonly number[]): Generator<number> {
  for (let index = 0; index + 1 < ranges.length; index += 2) {
    const last = ranges[index + 1] as number;
    for (let codePoint = ranges[index] as number; codePoint <= last; codePoint += 1) {
      yield codePoint;
    }
  }
}

/** `U+XXXX`, for a message. */
function label(codePoint: number): string {
  return `U+${codePoint.toString(16).toUpperCase().padStart(4, '0')}`;
}

/**
 * The committed JSON artifact, read from the platform repository by path.
 *
 * Read rather than imported: the `.json` lives in the *other* repository and the
 * `.ts` twin beside this file is rendered from the same generator run. Comparing
 * this side's table to the `.ts` alone would compare one render to another; the
 * `.json` is the copy the Rust tests assert against, so reading it is what makes
 * the comparison cross-repository.
 */
function pinnedFoldTableArtifact(): {
  readonly schema: string;
  readonly uts39_version: string;
  readonly confusables_sha256: string;
  readonly restriction_level: string;
  readonly lowercase_fold: string;
  readonly skeleton_passes: number;
  readonly max_skeleton_expansion: number;
  readonly identifier_allowed_code_points: number;
  readonly string_allowed_code_points: number;
  readonly entry_count: number;
  readonly entries: readonly { readonly from: string; readonly to: string }[];
} {
  const here = dirname(fileURLToPath(import.meta.url));
  const path = join(
    here,
    '..',
    '..',
    '..',
    'platform',
    'api',
    'third-party-manifest-fold-table.json',
  );
  return JSON.parse(readFileSync(path, 'utf8'));
}

/**
 * The committed conformance-vector artifact, read from the platform repository
 * by path.
 *
 * **(M22 residual 2)** Read rather than imported, for the reason the fold table
 * is: the `.json` lives in the *other* repository and the `.ts` twin beside this
 * file is rendered from the same generator run, so comparing this side's
 * hand-written table to the `.json` is a comparison against the artifact, while
 * comparing it to the `.ts` would at best compare two renderings of one run.
 * `just check-cross-tree-generated-artifacts` is what keeps the two copies
 * byte-identical.
 *
 * Only the `registry_versions` section is read here; the vectors themselves come
 * through the generated module, which is what the vector loop above consumes.
 */
function pinnedVectorsArtifact(): {
  readonly schema: string;
  readonly registry_versions: readonly {
    readonly version: number;
    readonly tool_members: readonly string[];
    readonly hashes_timeout_ms: boolean;
    readonly min_tool_timeout_ms: number | null;
    readonly max_tool_timeout_ms: number | null;
    readonly max_result_bytes: number;
    readonly max_result_bytes_counts_attachment_bytes: boolean;
  }[];
} {
  const here = dirname(fileURLToPath(import.meta.url));
  const path = join(here, '..', '..', '..', 'platform', 'api', 'third-party-manifest-vectors.json');
  return JSON.parse(readFileSync(path, 'utf8'));
}

/**
 * The eleven per-script conformance fixtures — the Rust side's own eleven, fed
 * to this implementation.
 *
 * The **inputs** are shared deliberately; that is what a differential is. What
 * is independent is the algorithm each side runs over them, and the agreement
 * that must hold is on canonical BYTES rather than on a verdict.
 *
 * `nfdDiffers` is **not** a prediction: it is asserted per row below, and the
 * COUNT of differing rows is asserted too, so the NFD half cannot become vacuous
 * by every fixture happening to be NFD-stable.
 */
const PER_SCRIPT: readonly {
  readonly label: string;
  readonly name: string;
  readonly refusedByM14: boolean;
  readonly nfdDiffers: boolean;
}[] = [
  // Already admitted by M14, re-asserted so the table has an unchanged half.
  { label: 'latin', name: 'read_doc', refusedByM14: false, nfdDiffers: false },
  {
    label: 'greek',
    name: '\u{03b4}\u{03b9}\u{03b1}\u{03b2}\u{03ac}\u{03b6}\u{03c9}',
    refusedByM14: false,
    nfdDiffers: true,
  },
  {
    label: 'cyrillic',
    name: '\u{0447}\u{0442}\u{0435}\u{043d}\u{0438}\u{0435}',
    refusedByM14: false,
    nfdDiffers: false,
  },
  // The eight M14 refused outright, each a real word rather than a letter run.
  { label: 'han', name: '\u{8aad}\u{66f8}', refusedByM14: true, nfdDiffers: false },
  {
    label: 'japanese (latin+han+hiragana)',
    name: 'tool_\u{8aad}\u{3080}',
    refusedByM14: true,
    nfdDiffers: false,
  },
  {
    label: 'katakana',
    name: '\u{30d5}\u{30a1}\u{30a4}\u{30eb}',
    refusedByM14: true,
    nfdDiffers: false,
  },
  { label: 'hangul', name: '\u{c77d}\u{ae30}', refusedByM14: true, nfdDiffers: true },
  {
    label: 'arabic',
    name: '\u{0642}\u{0631}\u{0627}\u{0621}\u{0629}',
    refusedByM14: true,
    nfdDiffers: false,
  },
  {
    label: 'hebrew',
    name: '\u{05e7}\u{05e8}\u{05d9}\u{05d0}\u{05d4}',
    refusedByM14: true,
    nfdDiffers: false,
  },
  {
    label: 'devanagari',
    name: '\u{092a}\u{0922}\u{0928}\u{093e}',
    refusedByM14: true,
    nfdDiffers: false,
  },
  {
    label: 'thai',
    name: '\u{0e2d}\u{0e48}\u{0e32}\u{0e19}',
    refusedByM14: true,
    nfdDiffers: false,
  },
];

/**
 * A whole-script confusable pair per script, with the one non-lookalike control.
 *
 * Hiragana, Katakana, Hangul, Devanagari and Thaana have **no** within-script
 * confusable pair in UTS-39's data at all — 0 collisions over 88, 92, 11 172, 95
 * and 50 admitted code points — so no such fixture exists for them and their
 * absence here is the data's rather than an omission.
 */
const WITHIN_SCRIPT: readonly {
  readonly label: string;
  readonly first: string;
  readonly second: string;
  readonly control: string;
}[] = [
  { label: 'latin', first: 'AA', second: 'aa', control: 'az' },
  {
    label: 'greek',
    first: '\u{0386}\u{0386}',
    second: '\u{03ac}\u{03ac}',
    control: '\u{03ac}\u{03b6}',
  },
  {
    label: 'cyrillic',
    first: '\u{0401}\u{0401}',
    second: '\u{0451}\u{0451}',
    control: '\u{0451}\u{0436}',
  },
  {
    label: 'han',
    first: '\u{3ba3}\u{3ba3}',
    second: '\u{69e9}\u{69e9}',
    control: '\u{69e9}\u{66f8}',
  },
  {
    label: 'arabic',
    first: '\u{0626}\u{0626}',
    second: '\u{06d3}\u{06d3}',
    control: '\u{06d3}\u{0631}',
  },
  {
    label: 'hebrew',
    first: '\u{05d5}\u{05d5}',
    second: '\u{05df}\u{05df}',
    control: '\u{05df}\u{05e8}',
  },
  {
    label: 'thai',
    first: '\u{0e02}\u{0e02}',
    second: '\u{0e03}\u{0e03}',
    control: '\u{0e03}\u{0e19}',
  },
];

/**
 * The eight lookalikes M14 disclosed as omitted, each now a refused
 * single-script pair with its accepted one-non-lookalike-letter control.
 *
 * Two of the eight fold to **digits** (`З`→`3`, `б`→`6`), which M14's codomain
 * of "a lowercase Latin letter" could not express — so the pair shapes are not
 * decorative: `33` would be letterless and `Зb` would be mixed-script, so the
 * digit rows are built as pure-Cyrillic against a Latin-resolving name.
 */
const DISCLOSED_OMISSIONS: readonly {
  readonly from: string;
  readonly to: string;
  readonly confusable: string;
  readonly plain: string;
  readonly control: string;
}[] = [
  { from: '\u{00fe}', to: 'p', confusable: '\u{00fe}aypal', plain: 'paypal', control: 'qaypal' },
  { from: '\u{03b3}', to: 'y', confusable: '\u{03b3}\u{03b3}', plain: 'yy', control: 'yz' },
  { from: '\u{03c3}', to: 'o', confusable: '\u{03c3}\u{03c3}', plain: 'oo', control: 'oz' },
  { from: '\u{0417}', to: '3', confusable: '\u{0417}\u{042c}', plain: '3b', control: '3z' },
  { from: '\u{042c}', to: 'b', confusable: '\u{042c}\u{042c}', plain: 'bb', control: 'bz' },
  { from: '\u{0431}', to: '6', confusable: '\u{0431}\u{042c}', plain: '6b', control: '6z' },
  { from: '\u{0433}', to: 'r', confusable: '\u{0433}\u{0433}', plain: 'rr', control: 'rz' },
  { from: '\u{0448}', to: 'w', confusable: '\u{0448}\u{0448}', plain: 'ww', control: 'wz' },
];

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
    // property of the character screen rather than of the writer.
    expect(toCanonicalJson(value('{"k":"a\\"b\\\\c"}'))).toBe('{"k":"a\\"b\\\\c"}');
    expect(toCanonicalJson(value('"/"'))).toBe('"/"');
    // Negative integers, and the safe bound exactly.
    expect(toCanonicalJson(value('-1'))).toBe('-1');
    expect(toCanonicalJson(value(String(MAX_SAFE_MANIFEST_INTEGER)))).toBe(
      String(MAX_SAFE_MANIFEST_INTEGER),
    );
  });

  /**
   * Object members canonicalize in **code-point** order, and the two orders
   * genuinely disagree — computed here as arithmetic rather than described.
   *
   * This is the divergence M27's widening would have introduced. M14's clause 8
   * said the default UTF-16 comparison "equals ascending UTF-8 byte order
   * because the repertoire admits no code point above `U+044F`", and that
   * premise is exactly what the derived screen removed.
   *
   * Both halves of the fix are asserted, because they close different doors: the
   * key bound makes an astral key unrepresentable, and the comparator makes the
   * order right whether or not the bound is in place.
   */
  it('sorts object members by code point, and the two orders really disagree', () => {
    // The witness, as arithmetic: `U+10400` sorts ABOVE `U+FF21` by code point
    // and BELOW it by UTF-16 code unit. If these ever stop disagreeing the bound
    // has stopped being necessary and this test says so.
    const astral = String.fromCodePoint(0x10400);
    const bmp = String.fromCodePoint(0xff21);
    expect(
      compareByCodePoint(astral, bmp),
      'U+10400 is above U+FF21 by code point',
    ).toBeGreaterThan(0);
    expect([astral, bmp].sort()).toEqual([astral, bmp]);
    expect(
      astral < bmp,
      'U+10400 is below U+FF21 by UTF-16 code unit — which is why `sort()` is wrong here',
    ).toBe(true);

    // The comparator, over inputs the grammar admits: ASCII, Latin-1, Greek,
    // Cyrillic and an astral code point, as a STRING value (unbounded) rather
    // than as a key.
    expect(compareByCodePoint('a', 'b')).toBeLessThan(0);
    expect(compareByCodePoint('b', 'a')).toBeGreaterThan(0);
    expect(compareByCodePoint('a', 'a')).toBe(0);
    // A prefix sorts before its extension — the shape a length-blind comparator
    // gets wrong.
    expect(compareByCodePoint('read', 'reads')).toBeLessThan(0);
    expect(compareByCodePoint('reads', 'read')).toBeGreaterThan(0);
    expect(compareByCodePoint('', 'a')).toBeLessThan(0);

    // And the canonical writer uses it: an object whose keys span the blocks
    // where the two orders differ is not expressible as a MANIFEST (astral keys
    // are refused), so the ordering is pinned through the payload policy, where
    // the same writer runs with no key bound.
    const document = `{${JSON.stringify(bmp)}:1,${JSON.stringify(astral)}:2}`;
    const parsed = parsePayload(document);
    expect(parsed, 'the payload policy carries no key bound').toHaveProperty('type');
    expect(toCanonicalJson(parsed as CanonicalValue)).toBe(
      `{${JSON.stringify(bmp)}:1,${JSON.stringify(astral)}:2}`,
    );
  });

  /**
   * Object KEYS are bounded to the Basic Multilingual Plane; string VALUES are
   * not.
   *
   * The bound's two adjacent controls are **searched for from the constant** —
   * the largest admitted code point at or below it and the smallest admitted one
   * above it — so they are the largest honest and smallest hostile inputs the
   * whole screen permits rather than two literals someone computed once. (The
   * Rust side learned this the hard way: `U+FFFF` is a noncharacter, so the
   * obvious "largest honest input" was itself refused.)
   *
   * They are asserted **before** the independently transcribed literals, because
   * a literal pin asserted first shadows the controls and a census then measures
   * the pin rather than what it guards.
   */
  it('bounds object keys to the BMP and leaves string values alone', () => {
    // ---- The two controls, derived from the constant ----------------------
    let largestHonest: number | undefined;
    for (let codePoint = MANIFEST_MAX_OBJECT_KEY_CODE_POINT; codePoint >= 0; codePoint -= 1) {
      if (stringCharAdmitted(codePoint)) {
        largestHonest = codePoint;
        break;
      }
    }
    let smallestHostile: number | undefined;
    for (
      let codePoint = MANIFEST_MAX_OBJECT_KEY_CODE_POINT + 1;
      codePoint <= 0x10ffff;
      codePoint += 1
    ) {
      if (stringCharAdmitted(codePoint)) {
        smallestHostile = codePoint;
        break;
      }
    }
    expect(largestHonest, 'the screen must admit something at or below the bound').toBeDefined();
    expect(smallestHostile, 'the screen must admit something above the bound').toBeDefined();
    const honestKey = String.fromCodePoint(largestHonest as number);
    const hostileKey = String.fromCodePoint(smallestHostile as number);

    expect(
      screenObjectKey(honestKey),
      `${label(largestHonest as number)} is at the bound`,
    ).toBeUndefined();
    const hostile = screenObjectKey(hostileKey);
    expect(hostile?.kind, `${label(smallestHostile as number)} is one past the bound`).toBe(
      'key_outside_bmp',
    );
    expect((hostile as { codePoint: number }).codePoint).toBe(smallestHostile);

    // ---- The independently transcribed pins, AFTER the controls ------------
    expect(MANIFEST_MAX_OBJECT_KEY_CODE_POINT).toBe(0xffff);
    expect(largestHonest, 'U+FFFD is refused by name and U+FFFE/U+FFFF are noncharacters').toBe(
      0xfffc,
    );
    expect(smallestHostile).toBe(0x10000);

    // ---- Through the PUBLIC entry point, and in both spellings -------------
    //
    // The escape is ASSEMBLED from bytes rather than written, because a `\uD801`
    // typed into this file can be transformed into the character it names by an
    // editor or a patch tool — which happened on the Rust side and turned the
    // "escaped spelling" assertion into a second copy of the literal one, leaving
    // the raw-span bypass unfed. The two assertions below are the guard, not a
    // comment about it.
    const backslash = String.fromCodePoint(0x5c);
    const escaped = `${backslash}uD801${backslash}uDC00`;
    expect(escaped, 'the escape must be pure ASCII').toMatch(/^[\x20-\x7e]+$/);
    expect(escaped, 'the escape must not be the character it names').not.toBe(
      String.fromCodePoint(0x10400),
    );
    for (const [spelling, key] of [
      ['literal', JSON.stringify(String.fromCodePoint(0x10400))],
      ['escaped', `"${escaped}"`],
    ] as const) {
      const outcome = parseJson(`{${key}:1}`);
      expect((outcome as { kind: string }).kind, `${spelling}: an astral KEY`).toBe('text');
      expect(
        ((outcome as { refusal: TextRefusal }).refusal as { kind: string }).kind,
        `${spelling}: must be key_outside_bmp, not some other refusal`,
      ).toBe('key_outside_bmp');
    }

    // ---- The PRECEDENCE inside `screenObjectKey`, which is the only thing --
    // ---- its internal ordering can change ---------------------------------
    //
    // `screenObjectKey` is `screenString` THEN the bound. Nothing between them
    // has a side effect, so moving the bound ahead of the character screen
    // changes nothing except WHICH refusal wins — a precedence claim rather than
    // an ordering one, and the only fixture that can pin it is a key failing
    // BOTH rules plus a control failing only the other.
    //
    // `U+10FFFF` is `Cn` (unassigned, a noncharacter) AND astral, so it fails
    // both. It must report the CHARACTER refusal, because "this code point may
    // not appear in a manifest string at all" is the more general fact and the
    // bound is an ordering concession on top of it. Census row `O03b` is the
    // reorder, and without this fixture it SURVIVES: every other astral key in
    // this file is an ADMITTED code point, so the character screen passes and
    // only the bound can fire.
    const bothRules = String.fromCodePoint(0x10ffff);
    expect(stringCharAdmitted(0x10ffff), 'U+10FFFF is NOT an admitted character').toBe(false);
    expect(0x10ffff, 'and it is astral, so it fails the bound too').toBeGreaterThan(
      MANIFEST_MAX_OBJECT_KEY_CODE_POINT,
    );
    expect(screenObjectKey(bothRules)?.kind, 'the character screen wins').toBe(
      'disallowed_character',
    );
    // The two single-rule controls, so the attribution is sound.
    expect(screenObjectKey(hostileKey)?.kind, 'only the bound: an ADMITTED astral key').toBe(
      'key_outside_bmp',
    );
    expect(
      screenObjectKey(String.fromCodePoint(0x202e))?.kind,
      'only the character screen: a BMP bidi override',
    ).toBe('disallowed_character');

    // ---- And the same code point is fine as a VALUE ------------------------
    expect(parseJson(`{"k":${JSON.stringify(String.fromCodePoint(0x10400))}}`)).toHaveProperty(
      'type',
    );
    expect(screenString(String.fromCodePoint(0x10400))).toBeUndefined();
  });

  /**
   * The derived range tables are sorted, disjoint, and sum to their declared
   * counts — and the identifier domain is a strict subset of the string domain.
   *
   * `inRanges` is a binary search, and a binary search over an unsorted table
   * silently answers "no": every refusal would look like a correct one. So the
   * premise the search rests on is asserted rather than assumed, and the counts
   * are two independent walks of the same tables.
   */
  it('keeps the derived range tables sorted, disjoint and summing to their counts', () => {
    const strings = rangeTableIsSorted(MANIFEST_STRING_ALLOWED);
    expect(strings.sorted, 'MANIFEST_STRING_ALLOWED must be sorted and disjoint').toBe(true);
    expect(strings.codePoints).toBe(MANIFEST_STRING_ALLOWED_COUNT);
    expect(strings.ranges).toBe(741);

    const identifiers = rangeTableIsSorted(MANIFEST_IDENTIFIER_ALLOWED);
    expect(identifiers.sorted, 'MANIFEST_IDENTIFIER_ALLOWED must be sorted and disjoint').toBe(
      true,
    );
    expect(identifiers.codePoints).toBe(MANIFEST_IDENTIFIER_ALLOWED_COUNT);
    expect(identifiers.ranges).toBe(1608);

    // Independently transcribed, for equality rather than as a floor: a floor on
    // a count is satisfied by the count AFTER a deletion, so it cannot detect
    // one. These two figures are the derived screen's whole reach.
    expect(MANIFEST_STRING_ALLOWED_COUNT).toBe(172619);
    expect(MANIFEST_IDENTIFIER_ALLOWED_COUNT).toBe(33820);
    expect(MANIFEST_IDENTIFIER_ALLOWED_COUNT).toBeLessThan(MANIFEST_STRING_ALLOWED_COUNT);

    // A STRICT SUBSET, over the whole identifier table rather than by argument.
    let identifierOnly = 0;
    for (const codePoint of codePointsOf(MANIFEST_IDENTIFIER_ALLOWED)) {
      if (!stringCharAdmitted(codePoint)) {
        identifierOnly += 1;
      }
    }
    expect(
      identifierOnly,
      'every identifier character must also be an admitted string character',
    ).toBe(0);

    // And the binary search agrees with the table it searches, in both
    // directions, at every range endpoint and in every gap between ranges —
    // which is the shape a `>`/`>=` slip in the comparison changes.
    for (let index = 0; index + 1 < MANIFEST_IDENTIFIER_ALLOWED.length; index += 2) {
      const first = MANIFEST_IDENTIFIER_ALLOWED[index] as number;
      const last = MANIFEST_IDENTIFIER_ALLOWED[index + 1] as number;
      expect(identifierCharAdmitted(first), label(first)).toBe(true);
      expect(identifierCharAdmitted(last), label(last)).toBe(true);
      if (first > 0) {
        expect(identifierCharAdmitted(first - 1), `${label(first - 1)} precedes a range`).toBe(
          false,
        );
      }
      if (last < 0x10ffff) {
        expect(identifierCharAdmitted(last + 1), `${label(last + 1)} follows a range`).toBe(false);
      }
    }
  }, 180_000);

  it('needs only two escapes across the whole string domain', () => {
    let escaped = 0;
    let total = 0;
    for (const codePoint of codePointsOf(MANIFEST_STRING_ALLOWED)) {
      const char = String.fromCodePoint(codePoint);
      total += 1;
      const rendered = toCanonicalJson({ type: 'string', value: char });
      const expected = char === '"' ? '"\\""' : char === '\\' ? '"\\\\"' : `"${char}"`;
      expect(rendered, label(codePoint)).toBe(expected);
      if (char === '"' || char === '\\') {
        escaped += 1;
      }
    }
    expect(escaped).toBe(2);
    expect(total).toBe(MANIFEST_STRING_ALLOWED_COUNT);
  }, 180_000);

  /**
   * **The fold table, diffed as SETS against the committed JSON artifact** — in
   * both directions, and with the reader calibrated first.
   *
   * M14's two tables each carried 108 rows over the same 108 code points with
   * exactly one target different, found by eye. Eye-diffing finds the first
   * divergence, not the last. This compares the whole set, and it compares it to
   * the `.json` in the **other repository** rather than to the `.ts` beside this
   * file: the `.ts` is rendered by the same generator run, so comparing to it
   * alone would compare one render to another, while the `.json` is the copy the
   * Rust tests assert against.
   */
  it('diffs the fold table as SETS against the committed JSON artifact', () => {
    const artifact = pinnedFoldTableArtifact();

    // ---- Calibrate the reader BEFORE believing any silence from it ---------
    //
    // A reader that found nothing would make every set difference empty and this
    // whole test vacuous. So: a known-present positive and a known-absent
    // negative, both by hand.
    const rows = new Map(artifact.entries.map(entry => [entry.from, entry.to]));
    expect(rows.get('U+006D'), 'the known-present positive: m folds to rn').toBe('U+0072 U+006E');
    expect(rows.has('U+0061'), 'the known-absent negative: `a` has no fold').toBe(false);
    expect(artifact.entries.length).toBeGreaterThan(700);

    // ---- The schema, named, because a v1 document read as v2 computes a
    // ---- different skeleton and agrees with nobody.
    expect(artifact.schema).toBe('tpwi.manifest.fold-table.v2');
    expect(artifact.entry_count).toBe(artifact.entries.length);

    // ---- Every declared field, against this side's generated constants -----
    expect(artifact.uts39_version).toBe(MANIFEST_UTS39_VERSION);
    expect(artifact.confusables_sha256).toBe(MANIFEST_CONFUSABLES_SHA256);
    expect(artifact.restriction_level).toBe(MANIFEST_RESTRICTION_LEVEL);
    expect(artifact.restriction_level).toBe(MANIFEST_SCREEN_RESTRICTION_LEVEL);
    expect(artifact.lowercase_fold).toBe(MANIFEST_LOWERCASE_FOLD);
    expect(artifact.skeleton_passes).toBe(MANIFEST_SKELETON_PASSES);
    expect(artifact.max_skeleton_expansion).toBe(MANIFEST_MAX_SKELETON_EXPANSION);
    expect(artifact.identifier_allowed_code_points).toBe(MANIFEST_IDENTIFIER_ALLOWED_COUNT);
    expect(artifact.string_allowed_code_points).toBe(MANIFEST_STRING_ALLOWED_COUNT);

    // ---- SET EQUALITY, both directions ------------------------------------
    //
    // `from|to`, so a row with the right source and the wrong target is a
    // difference rather than a match. Both directions, because a subset relation
    // in either one hides a row.
    const fromArtifact = new Set(artifact.entries.map(entry => `${entry.from}|${entry.to}`));
    const fromModule = new Set(MANIFEST_FOLD_TABLE.map(row => `${row.from}|${row.to}`));
    expect(fromArtifact.size, 'the artifact must carry no duplicate row').toBe(
      artifact.entries.length,
    );
    expect(fromModule.size, 'the generated module must carry no duplicate row').toBe(
      MANIFEST_FOLD_TABLE.length,
    );
    const missingHere = [...fromArtifact].filter(row => !fromModule.has(row));
    const extraHere = [...fromModule].filter(row => !fromArtifact.has(row));
    expect(missingHere, 'rows the artifact declares and this side does not carry').toEqual([]);
    expect(extraHere, 'rows this side carries and the artifact does not declare').toEqual([]);

    // ---- And the ENFORCED table, which is a third thing again -------------
    //
    // The two sets above are both *declarations*. `confusableFold` is what the
    // skeleton actually consults, so it is compared to the artifact too: a row
    // present in the generated module and dropped on the way into the lookup
    // would pass every assertion above.
    expect(CONFUSABLE_FOLD_COUNT).toBe(artifact.entry_count);
    let sorted = true;
    let previous = -1;
    let multiCodePoint = 0;
    let digitTargets = 0;
    for (const entry of artifact.entries) {
      const from = fromPinned(entry.from);
      const to = fromPinned(entry.to);
      expect([...from], `${entry.from} must be a single code point`).toHaveLength(1);
      const codePoint = from.codePointAt(0) as number;
      if (codePoint <= previous) {
        sorted = false;
      }
      previous = codePoint;
      expect(confusableFold(codePoint), `${entry.from} must fold to ${entry.to}`).toBe(to);
      const target = [...to];
      if (target.length > 1) {
        multiCodePoint += 1;
      }
      if (target.every(char => char >= '0' && char <= '9')) {
        digitTargets += 1;
      }
    }
    expect(sorted, 'the artifact must be sorted by source code point').toBe(true);

    // The two figures that forced the codomain, re-derived here by walking the
    // artifact and compared to independently transcribed literals.
    expect(multiCodePoint, 'rows folding to a code-point SEQUENCE').toBe(242);
    expect(digitTargets, 'rows folding to ASCII digits only').toBe(13);

    // The named rows this artifact exists for, each asserted by name so a
    // refactor cannot lose the case.
    expect(confusableFold(0x006d), 'm -> rn, the canonical Latin homograph').toBe('rn');
    expect(confusableFold(0x00c6), 'AE ligature -> AE').toBe('AE');
    expect(confusableFold(0x0417), 'Cyrillic З -> the DIGIT 3').toBe('3');
    expect(confusableFold(0x0431), 'Cyrillic б -> the DIGIT 6').toBe('6');
    expect(confusableFold(0x0061), '`a` must have no fold').toBeUndefined();
  }, 180_000);

  /**
   * **The whole-domain sweeps**, reproducing totals the Rust side measured over
   * all 33 820 admitted identifier code points.
   *
   * This is the strongest thing this file does and it is where three separate
   * divergence classes become failing tests rather than disclosures:
   *
   * * a **fold** applied to one code point differently;
   * * a **lowercase** applied to the whole string rather than per code point,
   *   which brings in `Final_Sigma` and makes `Σ` position-dependent;
   * * a **normalizer at a different Unicode revision** — and this one is real,
   *   because `String.prototype.normalize` is the engine's own implementation at
   *   the engine's own revision while the Rust side's tables are pinned by its
   *   `unicode-normalization` version. That is the one piece of data the two
   *   sides do NOT share, and these totals are what measure it.
   *
   * Each sweep is three quantities rather than one, because a count alone is
   * satisfied by any change that preserves it.
   */
  it('reproduces the whole-domain NFD and skeleton sweeps the Rust side measured', () => {
    let nfdChanged = 0;
    let nfdEmitted = 0;
    let nfdScalarTotal = 0;
    let skeletonChanged = 0;
    let skeletonEmitted = 0;
    let skeletonScalarTotal = 0;
    let widest = 0;
    let domain = 0;
    let notAFixedPoint = 0;

    for (const codePoint of codePointsOf(MANIFEST_IDENTIFIER_ALLOWED)) {
      domain += 1;
      const char = String.fromCodePoint(codePoint);

      const decomposed = char.normalize('NFD');
      const nfdPoints = [...decomposed];
      nfdEmitted += nfdPoints.length;
      for (const point of nfdPoints) {
        nfdScalarTotal += point.codePointAt(0) as number;
      }
      if (decomposed !== char) {
        nfdChanged += 1;
      }

      const folded = skeletonOfCodePoint(codePoint);
      const foldedPoints = [...folded];
      skeletonEmitted += foldedPoints.length;
      for (const point of foldedPoints) {
        skeletonScalarTotal += point.codePointAt(0) as number;
      }
      if (folded !== char) {
        skeletonChanged += 1;
      }
      if (foldedPoints.length > widest) {
        widest = foldedPoints.length;
      }
      // A THIRD pass is a no-op. `MANIFEST_SKELETON_PASSES` is a measured count,
      // and this is the measurement: if any admitted code point needed a third
      // pass, the declared count would be wrong and two implementations running
      // two different counts would disagree on a skeleton.
      if (skeletonPass(folded) !== folded) {
        notAFixedPoint += 1;
      }
    }

    expect(domain, 'the sweep must cover the whole declared domain').toBe(
      MANIFEST_IDENTIFIER_ALLOWED_COUNT,
    );
    expect({ changed: nfdChanged, emitted: nfdEmitted, scalarTotal: nfdScalarTotal }).toEqual({
      changed: MANIFEST_NFD_SWEEP.changed,
      emitted: MANIFEST_NFD_SWEEP.emitted,
      scalarTotal: MANIFEST_NFD_SWEEP.scalarTotal,
    });
    expect({
      changed: skeletonChanged,
      emitted: skeletonEmitted,
      scalarTotal: skeletonScalarTotal,
    }).toEqual({
      changed: MANIFEST_SKELETON_SWEEP.changed,
      emitted: MANIFEST_SKELETON_SWEEP.emitted,
      scalarTotal: MANIFEST_SKELETON_SWEEP.scalarTotal,
    });
    // The three totals must not be degenerate: a sweep that folded nothing would
    // reproduce `changed: 0` and agree with a Rust side that also folded nothing.
    expect(nfdChanged).toBeGreaterThan(1_000);
    expect(skeletonChanged).toBeGreaterThan(nfdChanged);

    expect(widest, 'the declared expansion bound is the measured maximum').toBe(
      MANIFEST_MAX_SKELETON_EXPANSION,
    );
    expect(MANIFEST_MAX_SKELETON_EXPANSION).toBe(5);
    expect(
      notAFixedPoint,
      `a third (fold, lowercase, NFD) pass must be a no-op over all ${MANIFEST_IDENTIFIER_ALLOWED_COUNT} admitted code points`,
    ).toBe(0);
    expect(MANIFEST_SKELETON_PASSES).toBe(2);

    // And the two passes are not one: at least one admitted code point needs the
    // second, or the measured count would be 1 and this sweep could not tell.
    expect(skeletonPass(String.fromCodePoint(0x00de).normalize('NFD'))).toBe('\u{00fe}');
    expect(skeletonOfCodePoint(0x00de), 'Þ needs both passes: Þ -> þ -> p').toBe('p');
  }, 600_000);

  /**
   * The NFC rule is observable on a **single character**, over the whole derived
   * list of NFC-unstable code points.
   *
   * M14 made "NFC-normalized" true by construction. These 1 118 code points are
   * what the derived screen admits as characters and refuses as spellings, and
   * the list comes from the generator rather than from a reader's intuition — the
   * "twelve singleton-decomposables" a hand-written fixture set would reach are a
   * 1% sample of it.
   */
  it('refuses every NFC-unstable code point it otherwise admits', () => {
    expect(MANIFEST_NFC_UNSTABLE_CODE_POINTS.length, 'the derived list').toBe(1118);
    // A known-absent negative, so a list that had silently become everything
    // would be visible.
    expect(MANIFEST_NFC_UNSTABLE_CODE_POINTS).not.toContain(0x0061);
    let refused = 0;
    for (const codePoint of MANIFEST_NFC_UNSTABLE_CODE_POINTS) {
      const char = String.fromCodePoint(codePoint);
      expect(stringCharAdmitted(codePoint), `${label(codePoint)} is an admitted CHARACTER`).toBe(
        true,
      );
      const refusal = screenString(char);
      expect(refusal?.kind, `${label(codePoint)} must be refused as a SPELLING`).toBe('not_nfc');
      refused += 1;
    }
    expect(refused).toBe(MANIFEST_NFC_UNSTABLE_CODE_POINTS.length);
    // The engine's own normalizer is what produced the agreement above; the two
    // revisions are recorded rather than assumed equal.
    expect(MANIFEST_SCREEN_UCD_VERSION).toBe('18.0.0');
    expect(MANIFEST_SCRIPT_DATA_VERSION).toBe('17.0.0');
    expect(MANIFEST_NORMALIZATION_DATA_VERSION).toBe('17.0.0');
  }, 120_000);

  /**
   * **Every script the screen admits**, accepted, canonicalized to identical
   * bytes, and with its NFD spelling refused or identical.
   *
   * The byte-identity claim is cross-language and it is carried by the committed
   * vector `accepted_every_screened_script`, whose canonical bytes were measured
   * by the Rust parser: the vector loop at the top of this file asserts
   * `canonicalJson === vector.canonical` over it, so every one of these eleven
   * names canonicalizes to the same bytes in both implementations or that loop
   * goes red. What this test adds is the per-script detail a single vector cannot
   * carry — which name belongs to which script, whether its NFD spelling differs
   * and how it is refused when it does.
   */
  it('admits every script it screens, and canonicalizes each identically', () => {
    expect(PER_SCRIPT.length, 'the milestone asks for at least six scripts').toBeGreaterThanOrEqual(
      6,
    );
    // The restriction level, as an INDEPENDENT transcription of UTS-39 §5.2's
    // text rather than a read of the shipped constant.
    expect(MANIFEST_HIGHLY_RESTRICTIVE_SETS.map(set => [...set])).toEqual([
      ['Latn', 'Hani', 'Hira', 'Kana'],
      ['Latn', 'Hani', 'Bopo'],
      ['Latn', 'Hani', 'Hang'],
    ]);
    expect(MANIFEST_SCREEN_RESTRICTION_LEVEL).toBe('highly-restrictive');

    let nfdDiffers = 0;
    let widened = 0;
    for (const fixture of PER_SCRIPT) {
      const { label: name_label, name } = fixture;
      // 1. ACCEPTED, through the public screen and at the restriction level.
      expect(screenIdentifier(name), `${name_label}: \`${name}\` must be accepted`).toBeUndefined();
      expect(
        isHighlyRestrictive(name),
        `${name_label}: \`${name}\` must satisfy the enforced restriction level`,
      ).toBe(true);
      if (fixture.refusedByM14) {
        widened += 1;
      }

      // 2. CANONICALIZES BYTE-FOR-BYTE: the canonical form carries the name
      // verbatim, and a round trip reproduces the same bytes. A canonicalizer
      // that normalized, re-encoded or escaped a non-ASCII name would hash bytes
      // the caller never sent.
      const manifest = manifestOf([name]);
      expect(isRefusal(manifest), `${name_label}: \`${name}\` must parse`).toBe(false);
      if (isRefusal(manifest)) {
        continue;
      }
      expect(
        manifest.canonicalJson,
        `${name_label}: the canonical form must carry \`${name}\` byte-for-byte`,
      ).toContain(name);
      const round = parseToolManifest(manifest.canonicalJson);
      expect(isRefusal(round), `${name_label}: the canonical form must re-parse`).toBe(false);
      if (!isRefusal(round)) {
        expect(round.canonicalJson, `${name_label}: the canonical form must round-trip`).toBe(
          manifest.canonicalJson,
        );
      }

      // 3. The NFD spelling. Where it differs it must be refused as `not_nfc`
      // SPECIFICALLY — a `disallowed_character` would mean combining marks are
      // still banned and nothing widened. Where it does not differ, the identity
      // is itself the claim and is asserted, so a script with nothing to check
      // cannot pass this half by having nothing to check.
      const decomposed = name.normalize('NFD');
      expect(
        decomposed !== name,
        `${name_label}: the fixture's own claim about whether NFD differs must be true`,
      ).toBe(fixture.nfdDiffers);
      if (fixture.nfdDiffers) {
        nfdDiffers += 1;
        expect(
          screenIdentifier(decomposed)?.kind,
          `${name_label}: the NFD spelling must be refused as not_nfc`,
        ).toBe('not_nfc');
      } else {
        expect(decomposed).toBe(name);
      }
    }
    expect(
      nfdDiffers,
      'exactly two of the eleven fixtures have a differing NFD spelling (greek, hangul); if this reaches 0 the NFD half is vacuous',
    ).toBe(2);
    expect(widened, 'eight of the eleven were refused outright by M14').toBe(8);

    // The vector that carries the cross-language byte equality must exist, be
    // ACCEPTED, and name every one of the eleven — otherwise this test's
    // byte-identity claim rests on a vector that is not there.
    const everyScript = MANIFEST_VECTORS.find(
      vector => vector.id === 'accepted_every_screened_script',
    );
    expect(everyScript, 'the cross-language byte-equality vector must be committed').toBeDefined();
    expect(everyScript?.outcome).toBe('accepted');
    if (everyScript === undefined || everyScript.outcome !== 'accepted') {
      return;
    }
    for (const fixture of PER_SCRIPT) {
      expect(
        everyScript.canonical,
        `${fixture.label}: the committed canonical bytes must carry \`${fixture.name}\``,
      ).toContain(fixture.name);
    }
    // ...and the Rust-measured bytes are the bytes this side produces, asserted
    // here too rather than only inside the vector loop, so the per-script claim
    // is self-contained.
    const reparsed = parseToolManifest(everyScript.input);
    expect(isRefusal(reparsed)).toBe(false);
    if (!isRefusal(reparsed)) {
      expect(reparsed.canonicalJson).toBe(everyScript.canonical);
      expect(reparsed.tools).toHaveLength(PER_SCRIPT.length);
      // The tool ORDER is part of those bytes, and it is code-point order.
      const names = reparsed.tools.map(tool => tool.name);
      expect(names).toEqual([...names].sort(compareByCodePoint));
    }
  });

  /**
   * **A whole-script confusable pair, per script, still refused** — the half
   * admitting a script could break.
   *
   * Two names, each single-script in the same script, both NFC, folding to one
   * skeleton. Admitting Han, Arabic, Hebrew and Thai is only safe if the
   * skeleton still refuses two names *inside* those scripts that a reader cannot
   * tell apart, and the paired control — one non-lookalike character changed —
   * is what keeps the refusal from being satisfied by a screen that refuses
   * every same-script pair.
   */
  it('still refuses a whole-script confusable pair in each script', () => {
    expect(
      WITHIN_SCRIPT.length,
      'at least six scripts must carry a whole-script confusable pair',
    ).toBeGreaterThanOrEqual(6);
    for (const row of WITHIN_SCRIPT) {
      const { label: name_label, first, second, control } = row;
      expect(
        first,
        `${name_label}: the pair must be two DIFFERENT names, or the refusal is a duplicate-name one`,
      ).not.toBe(second);
      // Single-script on both sides, asserted BEFORE the refusal, or the refusal
      // is about mixing and this row proves nothing.
      expect(identifierScripts(first), `${name_label}: \`${first}\``).toHaveLength(1);
      expect(identifierScripts(second), `${name_label}: \`${second}\``).toHaveLength(1);
      expect(skeleton(first), `${name_label}: the pair must share a skeleton`).toBe(
        skeleton(second),
      );

      const refused = manifestOf([first, second]);
      expect(isRefusal(refused), `${name_label}: the whole-script pair must be refused`).toBe(true);
      if (isRefusal(refused)) {
        expect(refused.refusalClass, name_label).toBe('semantics');
        expect(refused.detail, `${name_label}: must name the shared skeleton`).toContain(
          `fold to \`${skeleton(first)}\``,
        );
      }

      // The control, ONE non-lookalike character changed: accepted.
      const accepted = manifestOf([second, control]);
      expect(
        isRefusal(accepted),
        `${name_label}: \`${second}\` beside \`${control}\` must be ACCEPTED`,
      ).toBe(false);
    }
  });

  /**
   * The tool-name order needs no BMP bound, and that is a **measured** fact
   * about a derived table rather than an argument.
   *
   * An object key is bounded to the BMP so no comparator has to be trusted. A
   * tool NAME is not bounded — and the canonical document sorts tools by name,
   * so the same UTF-16-versus-code-point divergence would apply. It does not,
   * because the identifier domain admits **nothing** in `U+E000..=U+FFFF`, and
   * the two orders can only disagree when an astral code point meets one in that
   * block.
   *
   * That premise lives in a generated table, so a Unicode revision that admits
   * an identifier character there would break the agreement silently. Asserting
   * it is what turns "provably unreachable" into "fails a test when it stops
   * being".
   */
  it('asserts the premise that makes the tool-name order agree without a bound', () => {
    let astral = 0;
    let inTheDangerousBlock = 0;
    for (const codePoint of codePointsOf(MANIFEST_IDENTIFIER_ALLOWED)) {
      if (codePoint >= 0x10000) {
        astral += 1;
      }
      if (codePoint >= 0xe000 && codePoint <= 0xffff) {
        inTheDangerousBlock += 1;
      }
    }
    // The positive half: there ARE astral identifier characters, so the question
    // is live rather than vacuous.
    expect(astral, 'the identifier domain admits astral code points').toBe(94);
    // The half that makes the orders coincide.
    expect(
      inTheDangerousBlock,
      'UTF-16 and code-point order can disagree only when an astral code point meets one in U+E000..=U+FFFF; the identifier domain admits none of the latter, which is why the tool-name order agrees without a refusal. If this is ever non-zero, the canonical tool order has become comparator-dependent and the Rust side sorts by UTF-8 bytes.',
    ).toBe(0);
    // And an astral tool name really is accepted, so the 94 are reachable.
    const astralName = String.fromCodePoint(0x11301);
    expect(identifierCharAdmitted(0x11301)).toBe(true);
    expect(screenIdentifier(`a${astralName}`)?.kind, 'astral + Latin is script mixing').toBe(
      'mixed_script',
    );
    // On its own it is single-script, which is what makes it a usable name.
    expect(screenIdentifier(astralName)).toBeUndefined();
  }, 120_000);

  /**
   * Four fixtures this unit's own census PREDICTIONS found missing, written
   * before the census ran.
   *
   * Running axis 3 over one's own instruments is cheap and it paid four times
   * here. Each of these is an input whose absence would have let a mutation of
   * the shipped code survive, and in three of the four cases the M14 test had
   * the fixture and this unit's rewrite dropped it — which is the "a fix round
   * removes a probe along with the bug" shape, caught by having to name a T and
   * an X for every predicted CAUGHT.
   */
  it('carries the four fixtures the census predictions found missing', () => {
    // ---- 1. The tool-name LENGTH bound, both controls, from the constant ----
    //
    // M14's `screens identifiers for script mixing, confusability and length`
    // carried this pair and this unit's rewrite dropped it. The bound is in
    // UTF-8 BYTES while `String.length` is in UTF-16 units, so a Greek letter
    // is the input that distinguishes the two units — a transcription using
    // `.length` would accept a Greek name the Rust side refuses.
    const greek = '\u{03b1}';
    expect(utf8Length(greek), 'two UTF-8 bytes, one UTF-16 code unit').toBe(2);
    const atBound = greek.repeat(MAX_TOOL_NAME_BYTES / 2);
    // Assembled from the constant and asserting its own shape, so the fixture
    // cannot drift away from the bound it is about.
    expect(utf8Length(atBound)).toBe(MAX_TOOL_NAME_BYTES);
    expect(atBound.length, 'and HALF that many UTF-16 units').toBe(MAX_TOOL_NAME_BYTES / 2);
    expect(screenIdentifier(atBound), 'the largest honest name is accepted').toBeUndefined();
    const pastBound = `${atBound}${greek}`;
    const tooLong = screenIdentifier(pastBound);
    expect(tooLong?.kind, 'the smallest hostile name is refused').toBe('too_long');
    expect(tooLong as { bytes: number; limit: number }).toMatchObject({
      bytes: MAX_TOOL_NAME_BYTES + 2,
      limit: MAX_TOOL_NAME_BYTES,
    });

    // ---- 2. A LETTERLESS name, which only `no_letters` refuses --------------
    //
    // A name made only of Common-script characters has no script, so the
    // restriction level cannot say anything about it and the skeleton is the
    // only defence left. M14 refused it; nothing in this unit's rewritten sweep
    // feeds one, because every sweep pair is built from a fold row's source and
    // target.
    expect(identifierScripts('---'), 'no non-Common script').toEqual([]);
    expect(isHighlyRestrictive('---'), 'Common intersects everything, so clause 1 holds').toBe(
      true,
    );
    expect(screenIdentifier('---')?.kind, 'so only `no_letters` can refuse it').toBe('no_letters');
    // The one-variable control: one letter added and it is accepted.
    expect(screenIdentifier('-a-')).toBeUndefined();

    // ---- 3. `Final_Sigma` is UNREACHABLE inside the skeleton, and the ------
    // ----    premise that makes it so is asserted rather than assumed ------
    //
    // The contract both sides declare (`MANIFEST_LOWERCASE_FOLD`) is that the
    // lowercase step is applied PER CODE POINT, because
    // `String.prototype.toLowerCase` over a whole string applies the
    // context-sensitive `Final_Sigma` rule and a position-dependent rule is one
    // two independent implementations can disagree about.
    //
    // Writing the probe for that contract is how this unit found that it is
    // currently **unobservable through `skeleton`**, and the proof is worth more
    // than the fixture would have been:
    //
    //   (a) `Final_Sigma` is the only UNCONDITIONAL context-sensitive lowercase
    //       mapping Unicode defines — the Lithuanian and Turkish rules are
    //       locale-conditional and `toLowerCase()` with no locale does not apply
    //       them;
    //   (b) it applies to exactly ONE code point, `U+03A3` GREEK CAPITAL LETTER
    //       SIGMA;
    //   (c) `U+03A3` HAS a confusable fold, to `U+01A9` LATIN CAPITAL LETTER
    //       ESH, and the fold runs BEFORE the lowercase in every pass — so no
    //       `Σ` survives into the lowercase step;
    //   (d) and no fold TARGET contains `U+03A3`, so the fold cannot reintroduce
    //       one on a later pass.
    //
    // Therefore the two implementations agree on every input, and the contract is
    // belt-and-braces over a property of the DATA. The honest thing is to assert
    // the premise, so that a UTS-39 revision dropping `Σ`'s fold makes this test
    // fail rather than making a hash move.
    const twoGreekCapitals = '\u{0391}\u{03a3}';
    // (a)+(b): the distinction is real in JavaScript, on this exact input.
    expect(twoGreekCapitals.toLowerCase(), 'the whole-string lowercase produces FINAL sigma').toBe(
      '\u{03b1}\u{03c2}',
    );
    expect(
      [...twoGreekCapitals].map(char => char.toLowerCase()).join(''),
      'the per-code-point lowercase produces MEDIAL sigma',
    ).toBe('\u{03b1}\u{03c3}');
    expect(twoGreekCapitals.toLowerCase()).not.toBe(
      [...twoGreekCapitals].map(char => char.toLowerCase()).join(''),
    );
    // (c): the premise. If this ever becomes `undefined`, `Final_Sigma` reaches
    // the lowercase step and the per-code-point contract becomes load-bearing.
    expect(
      confusableFold(0x03a3),
      'U+03A3 must have a fold, or Final_Sigma reaches the lowercase step and the per-code-point contract stops being belt-and-braces',
    ).toBe('\u{01a9}');
    // (d): and no target can put one back.
    const reintroducing = MANIFEST_FOLD_TABLE.filter(row =>
      [...fromPinned(row.to)].some(char => char.codePointAt(0) === 0x03a3),
    ).map(row => row.from);
    expect(reintroducing, 'no fold target may contain U+03A3').toEqual([]);
    // The proof in one value: whatever the skeleton of `ΑΣ` is, it contains no
    // sigma at all — final OR medial — because the fold replaced both before the
    // lowercase ran.
    const foldedPair = skeleton(twoGreekCapitals);
    expect(foldedPair, 'no FINAL sigma: Final_Sigma never reached the lowercase').not.toContain(
      '\u{03c2}',
    );
    expect(foldedPair, 'and no MEDIAL sigma either: the fold replaced it').not.toContain(
      '\u{03c3}',
    );

    // And the capital and the lowercase spelling of the same word DO NOT share a
    // skeleton, which is the price of taking UTS-39's order — the fold runs
    // before the case fold, and UTS-39 folds `U+03A3` Σ to `U+01A9` Ʃ while
    // folding `U+03C3` σ to `o`. Pinned rather than discovered, because the
    // alternative order (lowercase first) loses `I`~`l`, and `Iogin` beside
    // `login` is a more important attack than `ΑΣ` beside `ασ`.
    expect(confusableFold(0x03c3), 'σ folds to `o` — one of M14’s eight omissions').toBe('o');
    expect(skeleton('\u{03b1}\u{03c3}')).toBe('ao');
    expect(
      foldedPair,
      'the capital and lowercase spellings part, and that is the documented price of the fold-before-case order',
    ).not.toBe(skeleton('\u{03b1}\u{03c3}'));

    // ---- 4. An INHERITED combining mark must not count as a script ---------
    //
    // `identifierScripts` excludes `Common` AND `Inherited`, because a combining
    // mark takes its base character's script. Dropping the `Inherited` half
    // makes any name carrying a `Zinh` mark read as script-mixing — and no
    // fixture above carries one, because the Devanagari and Thai marks have
    // their own scripts rather than `Inherited`.
    //
    // The input has to be NFC-stable to get past the NFC rule, which rules out
    // every base that has a precomposed form. `z` + U+0304 MACRON has none.
    const inherited = `z${String.fromCodePoint(0x0304)}`;
    expect(inherited.normalize('NFC'), 'the fixture must be NFC, or the NFC rule refuses it').toBe(
      inherited,
    );
    expect(identifierCharAdmitted(0x0304), 'U+0304 is an admitted identifier character').toBe(true);
    expect(scriptDataOf(0x0304)?.script, 'and its script is Inherited').toBe('Zinh');
    expect(
      identifierScripts(inherited),
      'the mark contributes NO script, so this is single-script Latin',
    ).toEqual(['Latn']);
    expect(screenIdentifier(inherited), 'and the name is accepted').toBeUndefined();
  }, 60_000);

  /**
   * The three negative controls M14 shipped, all still refusing — each by its
   * **own** variant, each with its positive control one variable away.
   *
   * "Widening the repertoire must not be achievable by weakening the screen", as
   * a test rather than an intention. The three now arrive from three different
   * rules (UTS-39 §5.2, `General_Category`, UAX-15), so a single "something
   * refused" would not notice two of them collapsing into one.
   */
  it('keeps the three negative controls refusing, each by its own variant', () => {
    const mixed = 're\u{0430}d_doc';
    const mixedRefusal = screenIdentifier(mixed);
    expect(mixedRefusal?.kind, 'mixed Latin/Cyrillic: UTS-39 §5.2').toBe('mixed_script');
    expect((mixedRefusal as { scripts: readonly string[] }).scripts).toEqual(['Cyrl', 'Latn']);
    expect(isHighlyRestrictive(mixed), 'no §5.2 set contains Cyrillic').toBe(false);

    const override = 'read\u{202e}cod';
    const overrideRefusal = screenString(override);
    expect(overrideRefusal?.kind, 'a bidi override: General_Category').toBe('disallowed_character');
    expect(overrideRefusal as { codePoint: number; offset: number }).toMatchObject({
      codePoint: 0x202e,
      offset: 4,
    });

    const decomposed = 're\u{0301}ad';
    const decomposedRefusal = screenIdentifier(decomposed);
    expect(decomposedRefusal?.kind, 'decomposed Latin: UAX-15').toBe('not_nfc');
    // The BASE letter at byte 1, not the mark at byte 2: NFC composes `e` +
    // U+0301 into `é`, so the two sequences already disagree at the `e`.
    expect(decomposedRefusal as { codePoint: number; offset: number }).toMatchObject({
      codePoint: 0x0065,
      offset: 1,
    });

    // The three refusal kinds must be three DIFFERENT kinds, asserted rather
    // than read off the lines above.
    expect(
      new Set([mixedRefusal?.kind, overrideRefusal?.kind, decomposedRefusal?.kind]).size,
      'three controls, three rules, three variants',
    ).toBe(3);

    // And the three paired positive controls, ONE variable changed each. Without
    // these, three refusals are equally consistent with a screen that refuses
    // anything unfamiliar.
    for (const [why, accepted] of [
      ['single-script', 'read_doc'],
      ['no override', 'readcod'],
      ['composed', 'r\u{00e9}ad'],
    ] as const) {
      expect(screenIdentifier(accepted), `${why}: \`${accepted}\``).toBeUndefined();
    }
    // The composed control is the sharpest of the three: `réad` is accepted,
    // which is the WIDENING, while its decomposed spelling is refused. A screen
    // that still banned combining marks would refuse both and pass the negative.
    expect(screenString('r\u{00e9}ad')).toBeUndefined();
  });

  /**
   * The precedence between the rules, pinned with inputs that fail **both**.
   *
   * Nothing between the text screen's rules has a side effect, so moving a check
   * changes nothing except WHICH refusal wins. That is a precedence claim rather
   * than an ordering one, and the only fixture that can pin it is an input
   * failing two rules plus a control failing only the other.
   */
  it('pins which refusal wins when two rules fire', () => {
    // NFC over the character screen. U+0340 is a combining mark the character
    // screen admits, with a singleton decomposition that composes with the
    // preceding `a`; U+202E is refused by the character screen. The string fails
    // both and must report `not_nfc`.
    expect(screenString('a\u{0340}\u{202e}')?.kind).toBe('not_nfc');
    // The two single-rule controls, so the attribution is sound.
    expect(screenString('a\u{0340}')?.kind, 'only the NFC rule').toBe('not_nfc');
    expect(screenString('a\u{202e}')?.kind, 'only the character rule').toBe('disallowed_character');

    // The character domain over the restriction level. U+1F600 is `Restricted`
    // in UTS-39 and also script-mixing; the name fails both and must report
    // `not_an_identifier_character`.
    expect(screenIdentifier('re\u{0430}d\u{1f600}')?.kind).toBe('not_an_identifier_character');
    expect(screenIdentifier('read\u{1f600}')?.kind, 'only the identifier domain').toBe(
      'not_an_identifier_character',
    );
    expect(screenIdentifier('re\u{0430}d')?.kind, 'only the restriction level').toBe(
      'mixed_script',
    );
    // An emoji is admitted in a DESCRIPTION and refused in a NAME: the two
    // surfaces have different jobs, and a name is the thing a consent screen asks
    // a user to tell apart.
    expect(screenString('\u{1f600}')).toBeUndefined();

    // Length over both. A name that is over-long AND script-mixing must report
    // `too_long`, because the length check runs before the script computation.
    const long = `re\u{0430}d_${'a'.repeat(MAX_TOOL_NAME_BYTES)}`;
    expect(utf8Length(long)).toBeGreaterThan(MAX_TOOL_NAME_BYTES);
    expect(screenIdentifier(long)?.kind).toBe('too_long');
  });

  /**
   * **The eight lookalikes M14 disclosed as omitted**, each now a refused
   * single-script pair with its accepted one-non-lookalike-letter control.
   *
   * M14's fixture on this side read *"accepts the disclosed `þaypal` fail-open"*
   * and its comment said the first expectation would flip to a refusal when
   * residual 2 landed real UTS-39 fold data. It has, and this is that test.
   *
   * Both digit rows are covered, which the milestone requires because that is
   * what forced the codomain: a fold target of `3` or `6` is not a lowercase
   * Latin letter. The pair shapes are not decorative either — `33` would be
   * letterless and `Зb` would be mixed-script, so the digit rows are built as
   * pure-Cyrillic against a Latin-resolving name, and each name's
   * single-script-ness is asserted BEFORE the pair's refusal so a
   * `mixed_script` cannot pass for a fold refusal.
   */
  it('refuses all eight disclosed omissions as single-script pairs', () => {
    expect(DISCLOSED_OMISSIONS).toHaveLength(8);
    let digitTargets = 0;
    for (const row of DISCLOSED_OMISSIONS) {
      const codePoint = row.from.codePointAt(0) as number;
      const name = `${label(codePoint)} ${row.from} -> ${row.to}`;
      // The fold itself, from the derived table.
      expect(confusableFold(codePoint), `${name}: the fold must be in the derived table`).toBe(
        row.to,
      );
      expect(
        identifierCharAdmitted(codePoint),
        `${name}: must be an admitted identifier character`,
      ).toBe(true);
      if (row.to >= '0' && row.to <= '9') {
        digitTargets += 1;
      }
      // Both names single-script, asserted rather than assumed, or the refusal
      // below is about mixing and this row proves nothing.
      expect(identifierScripts(row.confusable), `${name}: \`${row.confusable}\``).toHaveLength(1);
      expect(identifierScripts(row.plain), `${name}: \`${row.plain}\``).toHaveLength(1);
      expect(row.confusable, `${name}: the pair must be two DIFFERENT names`).not.toBe(row.plain);
      expect(skeleton(row.confusable), `${name}: must share a skeleton`).toBe(skeleton(row.plain));

      const refused = manifestOf([row.confusable, row.plain]);
      expect(isRefusal(refused), `${name}: the pair must be refused`).toBe(true);
      if (isRefusal(refused)) {
        expect(refused.refusalClass, name).toBe('semantics');
        expect(refused.detail, `${name}: must be refused AS a fold`).toContain('fold to');
        expect(refused.detail, `${name}: must not be a mixed-script refusal`).not.toContain(
          'mixed_script',
        );
        expect(refused.detail, `${name}: must not be a letterless refusal`).not.toContain(
          'no_letters',
        );
      }

      // The control: ONE non-lookalike letter changed, accepted. A screen that
      // refused every same-script pair would pass the refusal above and fail
      // here.
      const accepted = manifestOf([row.confusable, row.control]);
      expect(
        isRefusal(accepted),
        `${name}: \`${row.confusable}\` beside \`${row.control}\` must be ACCEPTED`,
      ).toBe(false);
    }
    expect(digitTargets, 'both digit rows are covered').toBe(2);
  });

  /**
   * `m → rn`: the canonical Latin homograph M14's hand table **missed**, with no
   * Cyrillic and no Greek anywhere in it.
   *
   * M14's third disclosure named eight missing folds, all Latin-1, Greek or
   * Cyrillic. Deriving the table found 60 code points inside M14's own
   * 270-code-point repertoire that gain a fold, and the most consequential is
   * entirely ASCII: `rnanifest-tool` beside `manifest-tool` was accepted by the
   * shipped grammar. It is the best-known Latin homograph there is.
   */
  it('refuses `rnanifest-tool` beside `manifest-tool`', () => {
    expect(confusableFold(0x006d), 'U+006D m folds to the SEQUENCE rn').toBe('rn');
    expect(skeleton('manifest-tool')).toBe(skeleton('rnanifest-tool'));
    expect(identifierScripts('manifest-tool'), 'pure Latin, no Cyrillic').toEqual(['Latn']);
    expect(identifierScripts('rnanifest-tool'), 'pure Latin, no Cyrillic').toEqual(['Latn']);
    const refused = manifestOf(['manifest-tool', 'rnanifest-tool']);
    expect(isRefusal(refused), '`rnanifest-tool` beside `manifest-tool` must be refused').toBe(
      true,
    );
    if (isRefusal(refused)) {
      expect(refused.refusalClass).toBe('semantics');
      expect(refused.detail).toContain('fold to');
    }
    // The one-variable control: `z` is not an `rn` lookalike, so the pair is
    // accepted. Without it the refusal above is consistent with a screen that
    // refuses any two names of different length.
    const accepted = manifestOf(['manifest-tool', 'znanifest-tool']);
    expect(isRefusal(accepted), '`znanifest-tool` beside `manifest-tool` must be ACCEPTED').toBe(
      false,
    );
    // And the other members of the same class, each ASCII or Latin-1 and each
    // inside M14's own repertoire.
    expect(confusableFold(0x007c), 'U+007C | folds to l').toBe('l');
    expect(confusableFold(0x00c6), 'U+00C6 Æ folds to the SEQUENCE AE').toBe('AE');
    expect(skeleton('\u{00c6}on')).toBe(skeleton('aeon'));
  });

  /**
   * **Every row of the derived table**, swept: the pair folds and the near-miss
   * does not.
   *
   * The ad-hoc assertions above exercise a handful of rows out of 750. The Rust
   * side learned that is not enough — its census found a dropped Cyrillic arm
   * surviving the whole suite because the only confusable fixture was
   * `ox`/`ох` — and the campaign standard's rule that *verdicts do not transfer
   * between independent implementations* obliges this side to carry its own sweep
   * rather than excusing it from the other's.
   *
   * The sweep is driven by the **artifact's** row list rather than by this
   * implementation's lookup, which is the axis-3 shape that matters: a sweep
   * driven by `confusableFold` cannot see a row that stopped folding, because the
   * loop simply gets shorter.
   */
  it('folds every row of the derived table and refuses the pair it names', () => {
    const artifact = pinnedFoldTableArtifact();
    let swept = 0;
    let refusedPairs = 0;
    for (const entry of artifact.entries) {
      const from = fromPinned(entry.from);
      const to = fromPinned(entry.to);
      const codePoint = from.codePointAt(0) as number;
      swept += 1;
      // The fold is enforced, per row, by the thing the skeleton consults.
      expect(confusableFold(codePoint), `${entry.from} -> ${entry.to}`).toBe(to);
      // And the skeleton of the SOURCE reaches the skeleton of the TARGET —
      // which is the property a pair refusal rests on, and is not the same claim
      // as the lookup being right, because the lowercase and NFD steps run after
      // the fold.
      expect(
        skeletonOfCodePoint(codePoint),
        `${entry.from}: the skeleton must reach its target's skeleton`,
      ).toBe(skeleton(to));

      // A refusable PAIR, for every row whose source and target are both usable
      // in a single-script identifier. Not every row can make one — a target
      // outside the identifier domain, or a source and target in different
      // scripts, gives a name the screen refuses for another reason — so the
      // count of pairs actually driven is asserted below rather than assumed to
      // be 750.
      const first = `${from}${from}`;
      const second = `${to}${to}`;
      if (
        first === second ||
        screenIdentifier(first) !== undefined ||
        screenIdentifier(second) !== undefined
      ) {
        continue;
      }
      refusedPairs += 1;
      const outcome = manifestOf([first, second]);
      expect(isRefusal(outcome), `${entry.from}: \`${first}\` beside \`${second}\``).toBe(true);
      if (isRefusal(outcome)) {
        expect(outcome.refusalClass, entry.from).toBe('semantics');
        expect(outcome.detail, `${entry.from}: must be refused AS a fold`).toContain('fold to');
      }
    }
    expect(swept, 'every row of the artifact was swept').toBe(artifact.entry_count);
    // A floor would be satisfied by the count after a deletion, so this is an
    // equality — and it is large enough that the sweep is not a handful of rows.
    expect(refusedPairs).toBe(435);

    // Near misses that must NOT fold: an extension, a prefix, a one-letter
    // difference, a case variant that MUST fold, and an empty string. A degraded
    // comparison collapses the first three.
    expect(skeleton('read')).not.toBe(skeleton('reads'));
    expect(skeleton('read')).not.toBe(skeleton('rea'));
    expect(skeleton('read')).not.toBe(skeleton('reab'));
    expect(skeleton('read')).not.toBe(skeleton(''));
    expect(skeleton('READ'), 'the case fold is part of the skeleton').toBe(skeleton('read'));
  }, 600_000);

  /**
   * The identifier domain's script data is the data the **shipped Rust screen**
   * consults, not a second derivation — and the lookup agrees with the table.
   */
  it('reads the script property from the generated run table', () => {
    // Calibrated with answers known independently.
    expect(scriptDataOf(0x0061)?.script, 'a is Latin').toBe('Latn');
    expect(scriptDataOf(0x0430)?.script, 'Cyrillic а').toBe('Cyrl');
    expect(scriptDataOf(0x03b1)?.script, 'Greek α').toBe('Grek');
    expect(scriptDataOf(0x0030)?.script, 'a digit is Common').toBe('Zyyy');
    expect(scriptDataOf(0x8aad)?.script, 'Han 読').toBe('Hani');
    expect(scriptDataOf(0x3080)?.script, 'Hiragana む').toBe('Hira');
    // A known-absent negative: a code point outside the identifier domain has no
    // row, and the screen refuses it before the restriction level is asked.
    expect(identifierCharAdmitted(0x1f600)).toBe(false);
    expect(scriptDataOf(0x1f600), 'an emoji is outside the identifier domain').toBeUndefined();

    // The run table covers the identifier domain exactly: every admitted code
    // point has a row.
    let covered = 0;
    const unknown: number[] = [];
    for (const codePoint of codePointsOf(MANIFEST_IDENTIFIER_ALLOWED)) {
      const data = scriptDataOf(codePoint);
      expect(data, `${label(codePoint)} must have script data`).toBeDefined();
      if (data?.script === 'Zzzz') {
        unknown.push(codePoint);
      }
      covered += 1;
    }
    expect(covered).toBe(MANIFEST_IDENTIFIER_ALLOWED_COUNT);

    // ---- The version skew, ENUMERATED rather than asserted away -----------
    //
    // The admitted-character table is UTS-39 18.0.0 and the script property is
    // `unicode-script` 17.0.0, so a code point the newer file admits can have no
    // script in the older table. Exactly ONE does. Asserting the enumeration
    // rather than asserting the set is empty is what makes the fail-closed arm
    // live code: if a `unicode-script` bump empties this, the arm becomes dead
    // and this assertion says so.
    expect(unknown.map(label), 'the version-skew set, enumerated').toEqual(['U+11B0A']);
    // And it is REFUSED rather than treated as script-neutral — which is the
    // whole point of the arm, and is only observable because the refusal's
    // IDENTITY is asserted: without the arm the name is still refused, one rule
    // later, as `mixed_script` naming Zzzz. Same verdict, wrong reason.
    expect(identifierCharAdmitted(0x11b0a), 'U+11B0A IS an admitted character').toBe(true);
    const skewed = screenIdentifier(String.fromCodePoint(0x11b0a));
    expect(skewed?.kind, 'the unclassifiable code point is refused, naming the right rule').toBe(
      'not_an_identifier_character',
    );
    expect((skewed as { codePoint: number }).codePoint).toBe(0x11b0a);
  }, 180_000);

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

    // max_tool_name_bytes, THROUGH THE PUBLIC ENTRY POINT — which the census
    // found was missing.
    //
    // Census row `P01` made the semantic layer's call vacuous
    // (`screenIdentifier(tool.name, Number.MAX_SAFE_INTEGER)`) and **SURVIVED**
    // the whole suite, because every fixture that drove the tool-name bound
    // drove `screenIdentifier` DIRECTLY. That is axis 5's shape exactly: a check
    // written correctly and called so it can never fire is invisible to every
    // probe that mutates the check itself. The pair below is the general
    // detector the standard prescribes — at one fixed input, refuse bad AND
    // accept good — and it runs through `parseToolManifest`, so the ARGUMENT the
    // caller passes is what it measures.
    const nameLimits = limits({ maxToolNameBytes: 16 });
    const atNameBound = 'a'.repeat(16);
    expect(utf8Length(atNameBound), 'assembled from the limit, not from a literal').toBe(
      nameLimits.maxToolNameBytes,
    );
    const nameAccepted = parseToolManifest(
      `{"schema_registry_version":1,"tools":[${toolText(atNameBound)}]}`,
      nameLimits,
    );
    expect(isRefusal(nameAccepted), 'the largest honest tool NAME is accepted').toBe(false);
    const nameRefused = parseToolManifest(
      `{"schema_registry_version":1,"tools":[${toolText(`${atNameBound}a`)}]}`,
      nameLimits,
    );
    expect(isRefusal(nameRefused), 'one byte past the bound is refused').toBe(true);
    if (isRefusal(nameRefused)) {
      expect(nameRefused.refusalClass).toBe('semantics');
      // ASSERT WHICH refusal: `too_long` and not some other naming defect, or a
      // vacuous bound could be satisfied by a manifest refused for any reason.
      expect(nameRefused.detail, 'and refused AS too_long').toContain('too_long');
    }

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
   * The payload policy carries every ceiling and **not** the text screen.
   *
   * A site's own content is in whatever script its users write; a payload is
   * neither hashed nor rendered as an identifier, so the screen that exists to
   * make two canonicalizations agree has no business there.
   *
   * **M14's version of this test used Japanese as the refused case, and the
   * widening retired that.** `こんにちは` is now admitted on BOTH policies — a
   * Japanese site can put its own words in a description — so the distinguishing
   * input had to move to something the derived screen still refuses. A bidi
   * override is the right one: it is refused in a manifest string by
   * `General_Category` and admitted in a payload, which keeps this test about
   * the POLICY rather than about the repertoire's size.
   */
  it('applies the ceilings but not the text screen to payloads', () => {
    // The widening, from both sides: Japanese is admitted under both policies
    // now, where M14 refused it under the manifest one.
    expect(parsePayload('{"note":"こんにちは"}')).toHaveProperty('type');
    expect(
      parseJson('{"note":"こんにちは"}'),
      'the widening: admitted in a MANIFEST too',
    ).toHaveProperty('type');
    // The policy difference, on an input the derived screen still refuses.
    const refusal = parseJson('{"note":"read\u{202e}cod"}');
    expect((refusal as { kind: string }).kind, 'a bidi override in a MANIFEST string').toBe('text');
    expect(
      ((refusal as { refusal: TextRefusal }).refusal as { kind: string }).kind,
      'and specifically from the character screen',
    ).toBe('disallowed_character');
    expect(
      parsePayload('{"note":"read\u{202e}cod"}'),
      'the same bytes in a PAYLOAD are admitted',
    ).toHaveProperty('type');
    // Ceilings still apply.
    expect((parsePayload('{"a":1,"a":2}') as { kind: string }).kind).toBe('duplicate_key');
  });

  /** The canonical document is built through the one encoder on this side too. */
  it('builds the canonical document through the shared encoder', () => {
    // Both versions, because the encoder is now version-parameterised and a
    // single-version fixture cannot tell a correct filter from no filter.
    for (const id of ['accepted_one_tool', 'accepted_v2_one_tool']) {
      const parsed = parseToolManifest(
        MANIFEST_VECTORS.find(vector => vector.id === id)?.input as string,
      );
      expect(isRefusal(parsed), id).toBe(false);
      if (isRefusal(parsed)) {
        continue;
      }
      expect(canonicalDocument(parsed.tools, parsed.schemaRegistryVersion), id).toBe(
        parsed.canonicalJson,
      );
      // And re-parsing the canonical form reproduces it, which is the stability
      // the freeze depends on.
      const round = parseToolManifest(parsed.canonicalJson);
      expect(isRefusal(round), id).toBe(false);
      if (!isRefusal(round)) {
        expect(round.canonicalJson, id).toBe(parsed.canonicalJson);
        expect(round.schemaRegistryVersion, id).toBe(parsed.schemaRegistryVersion);
      }
    }
  });

  /**
   * **(M22 residual 2)** The per-version grammar, diffed as SETS against the
   * generated artifact — in both directions, and never against the Rust source
   * or against the other implementation.
   *
   * # Why a conformance vector cannot carry this
   *
   * A vector is an input and an outcome, so the vector loop above establishes
   * that the two parsers agree **on the inputs someone thought of**. The member
   * set is the thing nobody thinks of. Two concrete failures the vectors would
   * miss or mis-diagnose:
   *
   * * a transcription that left `timeout_ms` out of version 2's member list
   *   refuses every version-2 document as `missing_member` — which disagrees
   *   with the artifact on five accepted vectors, so the vectors DO catch it,
   *   but they report it as five unrelated failures rather than as the one
   *   missing member;
   * * a transcription that put `timeout_ms` in version **1**'s list accepts
   *   `rejected_v1_timeout_declared` and refuses every *other* version-1
   *   vector as `missing_member` — 33 failures for one wrong row.
   *
   * Either way the set difference names the member, which is the difference
   * between a failing suite and a diagnosis.
   */
  it('diffs the per-version tool member sets as SETS against the committed artifact', () => {
    const artifact = pinnedVectorsArtifact();

    // ---- Calibrate the reader BEFORE believing any silence from it ---------
    //
    // A reader that found no versions would make every set difference empty and
    // this whole test vacuous, which is the exact shape this campaign keeps
    // finding. So: a known-present positive and a known-absent negative, both
    // by hand, both over the ARTIFACT rather than over this side's constants.
    const byVersion = new Map(artifact.registry_versions.map(row => [row.version, row]));
    expect(
      byVersion.get(2)?.tool_members,
      'the known-present positive: version 2 carries `timeout_ms`',
    ).toContain('timeout_ms');
    expect(
      byVersion.get(1)?.tool_members,
      'the known-absent negative: version 1 does not',
    ).not.toContain('timeout_ms');
    // And the schema, named: a v1 document read as v2 carries no
    // `registry_versions` at all, so `artifact.registry_versions` would be
    // `undefined` and every assertion below would throw rather than pass.
    expect(artifact.schema).toBe('tpwi.manifest.vectors.v2');

    // ---- The version LIST itself, as a set, both directions ---------------
    const artifactVersions = new Set(artifact.registry_versions.map(row => row.version));
    const transcribedVersions = new Set(IMPLEMENTED_SCHEMA_REGISTRY_VERSIONS);
    expect(
      [...artifactVersions].filter(v => !transcribedVersions.has(v)),
      'versions the artifact declares and this side does not implement',
    ).toEqual([]);
    expect(
      [...transcribedVersions].filter(v => !artifactVersions.has(v)),
      'versions this side implements and the artifact does not declare',
    ).toEqual([]);

    // ---- The MEMBER SET per version, both directions ----------------------
    for (const row of artifact.registry_versions) {
      const fromArtifact = new Set(row.tool_members);
      const fromHere = new Set(toolMembersForVersion(row.version));
      expect(fromArtifact.size, `v${row.version}: the artifact must carry no duplicate`).toBe(
        row.tool_members.length,
      );
      expect(
        [...fromArtifact].filter(m => !fromHere.has(m)),
        `v${row.version}: members the artifact declares and this side does not require`,
      ).toEqual([]);
      expect(
        [...fromHere].filter(m => !fromArtifact.has(m)),
        `v${row.version}: members this side requires and the artifact does not declare`,
      ).toEqual([]);
      // ORDER too, not only membership: the canonical form sorts members, so a
      // set equality with a different order would pass here and move hashes.
      expect(row.tool_members, `v${row.version}: canonical member ORDER`).toEqual(
        [...row.tool_members].sort(compareByCodePoint),
      );

      // ---- The per-version BOUNDS -----------------------------------------
      expect(row.hashes_timeout_ms, `v${row.version}: hashes_timeout_ms`).toBe(
        fromHere.has('timeout_ms'),
      );
      // DERIVED controls first, so the bare literals below cannot shadow them.
      if (row.hashes_timeout_ms) {
        expect(row.min_tool_timeout_ms, `v${row.version}: timeout floor`).toBe(MIN_TOOL_TIMEOUT_MS);
        expect(row.max_tool_timeout_ms, `v${row.version}: timeout ceiling`).toBe(
          MAX_TOOL_TIMEOUT_MS,
        );
      } else {
        // `null`, not the bound: a bound reported for a version that cannot
        // declare the thing it bounds is a bound a reader will apply.
        expect(row.min_tool_timeout_ms, `v${row.version}: no floor without the member`).toBeNull();
        expect(row.max_tool_timeout_ms, `v${row.version}: no ceiling`).toBeNull();
      }
      expect(row.max_result_bytes, `v${row.version}: the result ceiling`).toBe(MAX_RESULT_BYTES);
      expect(
        row.max_result_bytes_counts_attachment_bytes,
        `v${row.version}: version 2's changed MEANING for max_result_bytes`,
      ).toBe(maxResultBytesCountsAttachmentBytes(row.version));
    }

    // ---- The independently transcribed BARE LITERALS, placed AFTER the
    // ---- derived controls so they cannot shadow them -----------------------
    //
    // Transcribed from `manifest/limits.rs` by hand, so a change to the shipped
    // constant that reached the artifact and this file together — one edit, two
    // copies, both derived — still fails here.
    expect(byVersion.get(2)?.min_tool_timeout_ms, 'the bare literal floor').toBe(1);
    expect(byVersion.get(2)?.max_tool_timeout_ms, 'the bare literal ceiling').toBe(120000);
    expect(byVersion.get(1)?.max_result_bytes, 'the bare literal result ceiling').toBe(1048576);
    expect(byVersion.get(2)?.max_result_bytes, 'the same ceiling under v2').toBe(1048576);
    expect(byVersion.get(1)?.tool_members, 'the bare literal v1 member set').toEqual([
      'egress_class',
      'idempotent',
      'max_result_bytes',
      'name',
      'read_write_class',
      'schema',
    ]);
    expect(byVersion.get(2)?.tool_members, 'the bare literal v2 member set').toEqual([
      'egress_class',
      'idempotent',
      'max_result_bytes',
      'name',
      'read_write_class',
      'schema',
      'timeout_ms',
    ]);
    // Two versions, so neither assertion above is satisfied by the other.
    expect(artifact.registry_versions).toHaveLength(2);
  });

  /**
   * **(M22 residual 2)** The version-2 half of the differential is NOT vacuous,
   * and a registry bump is a re-consent on this side too.
   *
   * The vector loop asserts agreement over whatever the artifact carries, which
   * is satisfied perfectly by an artifact carrying no version-2 vector at all —
   * the state M22 residual 2 names. So the distribution is asserted, in both
   * outcome directions, and the re-consent property is measured rather than
   * described: the version-1 and version-2 canonical forms of the otherwise
   * identical tool must DIFFER.
   */
  it('covers schema-registry version 2 in both outcome directions', () => {
    const versionOf = (input: string): number | undefined => {
      const match = /"schema_registry_version"\s*:\s*(-?\d+)/.exec(input);
      return match === null ? undefined : Number.parseInt(match[1] as string, 10);
    };
    // CALIBRATION of the little reader above, before any count is believed.
    expect(versionOf('{"schema_registry_version":2,"tools":[]}'), 'known-present').toBe(2);
    expect(versionOf('{"tools":[]}'), 'known-absent').toBeUndefined();

    const v2 = MANIFEST_VECTORS.filter(vector => versionOf(vector.input) === 2);
    const v2accepted = v2.filter(vector => vector.outcome === 'accepted');
    const v2rejected = v2.filter(vector => vector.outcome === 'rejected');
    expect(v2accepted.length, 'version-2 ACCEPTED vectors').toBeGreaterThanOrEqual(4);
    expect(v2rejected.length, 'version-2 REFUSED vectors').toBeGreaterThanOrEqual(5);
    // And version 1 is still covered, so adding version 2 did not displace it.
    expect(
      MANIFEST_VECTORS.filter(vector => versionOf(vector.input) === 1).length,
      'version-1 vectors',
    ).toBeGreaterThanOrEqual(30);

    // ---- The re-consent property, measured --------------------------------
    //
    // One variable changed: the declared version, and the `timeout_ms` version 2
    // requires and version 1 forbids. If the canonical forms agreed, a grant
    // frozen under one version would be enforceable under the other, which is
    // exactly what `RegistryCompatibility` exists to refuse.
    const v1 = parseToolManifest(
      MANIFEST_VECTORS.find(vector => vector.id === 'accepted_one_tool')?.input as string,
    );
    const two = parseToolManifest(
      MANIFEST_VECTORS.find(vector => vector.id === 'accepted_v2_one_tool')?.input as string,
    );
    expect(isRefusal(v1)).toBe(false);
    expect(isRefusal(two)).toBe(false);
    if (isRefusal(v1) || isRefusal(two)) {
      return;
    }
    expect(v1.schemaRegistryVersion).toBe(1);
    expect(two.schemaRegistryVersion).toBe(2);
    expect(two.canonicalJson, 'a registry bump must move the canonical bytes').not.toBe(
      v1.canonicalJson,
    );
    // ...and the version-1 bytes are UNCHANGED by version 2 existing, which is
    // what makes "implemented but not default" true rather than asserted: this
    // is the artifact's own frozen value for the vector, so a version filter
    // that leaked `timeout_ms` into version 1 fails here.
    const frozenV1 = MANIFEST_VECTORS.find(vector => vector.id === 'accepted_one_tool');
    expect(frozenV1?.outcome, 'the v1 control must be an ACCEPTED vector').toBe('accepted');
    if (frozenV1?.outcome === 'accepted') {
      expect(v1.canonicalJson).toBe(frozenV1.canonical);
    }
    // The version-2 document's `timeout_ms` is inside the bytes the hash is over
    // — the member sorts LAST, after `schema`.
    expect(two.canonicalJson).toContain('"timeout_ms":45000}');
    expect(two.tools[0]?.timeoutMs).toBe(45000);
    // And the v1 tool carries NO timeout at all, rather than a defaulted one.
    expect(v1.tools[0]?.timeoutMs).toBeUndefined();
    expect(v1.canonicalJson).not.toContain('timeout_ms');
  });
});
