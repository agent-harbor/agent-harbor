/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The **tool-manifest canonicalization grammar**, the browser half of the
 * contract the Rust implementation in
 * `platform/crates/ah-platform-api/src/third_party/manifest/` carries (TPWI M14
 * deliverable 2; spec lines 2309-2336; TPWI M27 closing M14 residual 2).
 *
 * # Why a second implementation exists at all, given the spec says "one shared
 * parser"
 *
 * Spec line 2334 requires one parser *used identically* by the SDK, the consent
 * renderer, the relay and the server. Three of those four are Rust and share one
 * module. The fourth runs in the site's page, and a page cannot call a Rust
 * function.
 *
 * # Derive the DATA once; implement the ALGORITHM twice
 *
 * M14 made both sides independent transcriptions of everything — the grammar,
 * the 14-range character repertoire and a 108-row confusable table. Fourteen
 * ranges is a thing a person can transcribe twice correctly. The derived screen
 * M27 shipped is **1 608 ranges over 33 820 code points** for an identifier and
 * **741 ranges over 172 619** for any string, and the 108-row table became 750
 * rows whose targets are code-point *sequences*. Transcribing either by hand is
 * not a thing a person can do correctly, and M14's three transcriptions of the
 * small table had already parted once over `U+03C5` while all three omitted the
 * same eight lookalikes — so a fourth transcription buys a divergence and no
 * coverage.
 *
 * So the split is deliberate, and it is not a weakening of the differential:
 *
 * * **The data** — which code points are admitted, which script each one is,
 *   which prototype each one folds to — comes from `./generated/`, rendered by
 *   the Rust side from tables
 *   `platform/scripts/derive-unicode-security-tables.py` derives from Unicode's
 *   own digest-pinned files. Two sides cannot disagree about a table neither one
 *   typed, and `just check-cross-tree-generated-artifacts` fails if either
 *   committed copy drifts from one generator run.
 * * **The algorithm** — the order the rules run in, the skeleton's pass
 *   structure, the UTS-39 §5.2 clauses, the canonical key order — is written
 *   here independently. That is where a differential has something to find, and
 *   it is what `t_tool_manifest_parser_differential` measures.
 *
 * Each side is therefore compared **to the artifact**, never to the other:
 * making two implementations agree with each other is how both end up wrong
 * together, which is the tautology the second implementation exists to break.
 * The artifact in turn is compared to upstream by `derive --check`.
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
 * 4. **UAX-15 NFC, checked rather than structural**, then a derived character
 *    domain ({@link stringCharAdmitted}) for every string. M14 made
 *    "NFC-normalized" true by *construction* — its repertoire contained no
 *    combining mark, so NFC was the identity on it. The derived domain admits
 *    combining marks, so the property is now **asserted about the input** and a
 *    non-NFC string is **refused** ({@link TextRefusal} `not_nfc`) rather than
 *    normalized: a canonicalizing parser would hash something the caller never
 *    sent, and both spellings would be accepted — exactly the pair this screen
 *    exists to stop two implementations resolving differently.
 * 5. **UTS-39 §5.2 Highly Restrictive** per identifier
 *    ({@link isHighlyRestrictive}), plus a **skeleton** comparison that refuses
 *    two tool names a reader cannot tell apart.
 * 6. **No `$`-prefixed schema keyword** (which covers `$ref` and every relative
 *    of it), and no `__proto__` / `constructor` / `prototype` property name.
 * 7. **A closed schema keyword set** ({@link SCHEMA_KEYWORDS}) — a keyword the
 *    grammar admits but nothing enforces is a constraint consent displays and
 *    nothing applies.
 * 8. **Canonical form**: no whitespace; object members in ascending **code
 *    point** order; integers as plain decimal; strings quoted with exactly two
 *    escapes, `\"` and `\\`.
 *
 * # Clause 8 is where the widening nearly introduced a divergence
 *
 * M14's clause 8 read "ascending order of UTF-16 code units, which
 * `Array.prototype.sort` produces with no comparator — and which equals
 * ascending UTF-8 byte order because the repertoire admits no code point above
 * `U+044F`". **That premise is what M27 removed.** The Rust side's `BTreeMap`
 * orders by UTF-8 bytes, which is **code-point** order; JavaScript's default
 * string comparison is **UTF-16 code-unit** order; and the two disagree exactly
 * when an astral code point meets one in `U+E000..=U+FFFF` — `U+10400` sorts
 * *above* `U+FF21` by code point and *below* it by UTF-16 unit.
 *
 * Both halves of the fix are here, because they close different doors:
 *
 * * An astral **object key** is **refused** on both sides
 *   ({@link screenObjectKey}, `key_outside_bmp`), so no comparator has to be
 *   trusted. A refusal is a property of the grammar; a comparator is a property
 *   of whoever wrote the other parser.
 * * The canonical writer sorts with {@link compareByCodePoint} rather than with
 *   the default comparison, so the order is right **independently** of the
 *   refusal being in place. Sorting with `sort()` and relying on the refusal
 *   would make the key bound load-bearing for canonical bytes as well as for the
 *   grammar, and a later widening of the key bound would then move hashes.
 *
 * The same question for **tool names** has a different answer and it is
 * measured, not assumed: the canonical document lists tools sorted by name, and
 * the identifier domain admits 94 astral code points — but **zero** in
 * `U+E000..=U+FFFF`, so the two orders provably coincide there and no refusal is
 * needed. That premise is a fact about a derived table rather than about the
 * code, so it is **asserted** by
 * `t_tool_manifest_parser_differential`; a Unicode revision that admits an
 * identifier character in that block fails a test instead of silently moving a
 * hash. The tool sort uses {@link compareByCodePoint} regardless.
 *
 * String **values** are deliberately unscreened for order on both sides, and
 * astral values are admitted. Nothing sorts them.
 */

import { MANIFEST_FOLD_TABLE, MANIFEST_SKELETON_PASSES } from './generated/manifest-fold-table.js';
import {
  MANIFEST_HIGHLY_RESTRICTIVE_SETS,
  MANIFEST_IDENTIFIER_ALLOWED,
  MANIFEST_MAX_OBJECT_KEY_CODE_POINT,
  MANIFEST_SCRIPT_EXTENSION_SETS,
  MANIFEST_SCRIPT_RUNS,
  MANIFEST_STRING_ALLOWED,
} from './generated/manifest-screen-tables.js';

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

/** The schema-registry version a **new** consent is taken under. */
export const SCHEMA_REGISTRY_VERSION = 1;

/**
 * The second schema-registry version (TPWI M22; transcribed here by M28 closing
 * M22 residual 2).
 *
 * Two differences from version 1, and they are different *kinds* of difference
 * on purpose:
 *
 * 1. **A new required member**, {@link MAX_TOOL_TIMEOUT_MS}-bounded
 *    `timeout_ms`. A manifest cannot declare it under version 1 and must
 *    declare it under version 2 — refused in **both** directions, because an
 *    ignored member would hash to a value that version's own parser cannot
 *    reproduce, so the manifest's freeze would not round-trip.
 * 2. **A changed MEANING for an existing keyword.** Under version 1
 *    `max_result_bytes` bounds the JSON payload bytes of a result; under
 *    version 2 it bounds the payload **plus every attachment's declared byte
 *    count**. Same keyword, same number, same ceiling, strictly less admitted —
 *    see {@link maxResultBytesCountsAttachmentBytes}.
 *
 * The second is why a version mismatch is a **re-consent** rather than a
 * relabelling, and it is unsafe in both directions: a version-1 grant read with
 * version-2 meaning refuses results the user consented to, and a version-2
 * grant read with version-1 meaning admits **more bytes than the user consented
 * to**, which is the security direction. This transcription therefore refuses to
 * reinterpret: the version is read from the document and every rule below is
 * selected by it.
 */
export const SCHEMA_REGISTRY_VERSION_2 = 2;

/**
 * Every schema-registry version this transcription implements, ascending.
 *
 * The version check is a **match against this list**, not a floor: a manifest
 * declaring 0 and a manifest declaring 3 are both refused, because "at least
 * version N" would admit a newer registry whose keyword meanings nobody here
 * knows. M14's transcription compared for equality with
 * {@link SCHEMA_REGISTRY_VERSION}, which was the same rule while there was one
 * version and became "version 2 is not implemented here" when there were two.
 */
export const IMPLEMENTED_SCHEMA_REGISTRY_VERSIONS: readonly number[] = Object.freeze([
  SCHEMA_REGISTRY_VERSION,
  SCHEMA_REGISTRY_VERSION_2,
]);

/**
 * The per-tool call timeout version 1 enforces, which no version-1 manifest can
 * declare.
 *
 * Exported and named because it is the **fallback** the canonical writer uses
 * for a tool assembled outside the parser, and because it is the value a
 * version-2 conformance vector must deliberately avoid: a vector declaring
 * 30 000 would carry the same canonical bytes as a parser that dropped the
 * member and defaulted, which is a non-distinguishing fixture inside the one
 * property the version-2 vectors exist to establish.
 */
export const DEFAULT_TOOL_TIMEOUT_MS = 30_000;

/**
 * The smallest per-tool timeout a manifest may declare, **inclusive**.
 *
 * Zero and every negative value are outside it because a call whose budget has
 * already elapsed is not a timeout a user can consent to.
 */
export const MIN_TOOL_TIMEOUT_MS = 1;

/**
 * The largest per-tool timeout a manifest may declare, **inclusive** — so a
 * declaration of exactly this value is admitted and the ceiling is reachable.
 */
export const MAX_TOOL_TIMEOUT_MS = 120_000;

/**
 * Whether `max_result_bytes` counts declared attachment bytes at `version`.
 *
 * Version 2's changed keyword meaning, as a predicate rather than as a sentence
 * in a comment: the keyword, the type and the ceiling are identical in both
 * versions and only what the number bounds has moved, which no member list can
 * express. The value is diffed against the generated artifact's
 * `max_result_bytes_counts_attachment_bytes`, so the two implementations cannot
 * part over it quietly.
 *
 * Nothing in *this* file consumes it: the bound a page applies to a result is
 * the enforcement layer's, not the parser's. It is exported so the enforcement
 * layer and the tests read the version's meaning from one place.
 */
export function maxResultBytesCountsAttachmentBytes(version: number): boolean {
  return version >= SCHEMA_REGISTRY_VERSION_2;
}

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
// The character screen (the derived tables, with the algorithm written here)
// ---------------------------------------------------------------------------

/**
 * A script, by its ISO 15924 four-letter tag.
 *
 * A tag rather than a union of the four scripts M14's closed repertoire
 * admitted: the screen now admits every script UTS-39 does, so an enumeration
 * here would be the hand-maintained table the derived data exists to retire. The
 * tag is also the ordering key, so a `mixed_script` refusal's script list has a
 * canonical order without a hand-written one.
 */
export type Script = string;

/** UTS-39's "Common" — digits, punctuation, space — which never counts toward mixing. */
export const SCRIPT_COMMON: Script = 'Zyyy';

/** "Inherited" — a combining mark takes its base character's script. */
export const SCRIPT_INHERITED: Script = 'Zinh';

/** A code point the `Script` property does not assign. Refused, never neutral. */
export const SCRIPT_UNKNOWN: Script = 'Zzzz';

/**
 * How many range comparisons {@link inRanges} has performed.
 *
 * The **cost instrument** for the resource axis on this side (TPWI M27 unit 3;
 * M27 unit 2's `R01`). That row degraded this function's binary search to a
 * linear scan and did **not** time out — 43.2 s against a 44.7 s baseline —
 * because a wall clock over a 33 820-code-point sweep on a loaded 32-core host
 * cannot separate `O(log r)` from `O(r)` with a factor of 160 hidden under
 * normalization and allocation. So the axis is measured as a **count of probes**
 * instead: deterministic, load-independent, and the same move as the counting
 * `#[global_allocator]` that made the reorder rows observable in M26 unit 4.
 *
 * One integer increment per probe, inside a loop that already indexes the array
 * twice. It is not free, and a counter nobody reads would be decoration — which
 * is why `t_range_membership_costs_log_r_probes_not_r` asserts against it, and
 * asserts a reference linear scan **exceeds** the same bound, so the bound is
 * known to separate the two implementations rather than merely to hold.
 */
let rangeProbes = 0;

/** The probe count since the last {@link resetRangeProbeCount}. */
export function rangeProbeCount(): number {
  return rangeProbes;
}

/** Zero the probe counter. */
export function resetRangeProbeCount(): void {
  rangeProbes = 0;
}

/**
 * The most probes a binary search over `ranges` may take: `floor(log2(r)) + 1`.
 *
 * DERIVED from the table rather than typed, so it cannot drift when the Unicode
 * revision moves a range count. `t_range_membership_costs_log_r_probes_not_r`
 * also carries the two bare literals (10 and 11) transcribed independently,
 * placed after this derivation so they cannot be shadowed by it.
 */
export function maxRangeProbes(ranges: readonly number[]): number {
  return Math.floor(Math.log2(ranges.length / 2)) + 1;
}

/**
 * Membership in a flat `[first, last, …]` range table, by binary search.
 *
 * The same shape as the Rust side's `in_ranges`, over the same generated table.
 * Linear scanning 741 or 1 608 ranges per character would make every string
 * screen O(n·r); this is the reason the artifact carries sorted ranges and the
 * reason {@link rangeTableIsSorted} exists to assert they are.
 *
 * Every probe is counted into {@link rangeProbeCount}, which is how that O(n·r)
 * sentence became a checked property rather than a comment.
 */
function inRanges(ranges: readonly number[], codePoint: number): boolean {
  let low = 0;
  let high = ranges.length / 2 - 1;
  while (low <= high) {
    rangeProbes += 1;
    const middle = (low + high) >> 1;
    const first = ranges[middle * 2] as number;
    const last = ranges[middle * 2 + 1] as number;
    if (codePoint < first) {
      high = middle - 1;
    } else if (codePoint > last) {
      low = middle + 1;
    } else {
      return true;
    }
  }
  return false;
}

/**
 * Whether a flat range table is sorted, disjoint and non-empty per range, and
 * how many code points it covers.
 *
 * Exported because {@link inRanges} is a binary search and a binary search over
 * an unsorted table silently answers "no" — so the premise the search rests on
 * has to be asserted rather than assumed. The returned count is what the
 * generated `…_COUNT` constant is compared against: two independent walks of one
 * table, which is what makes a drift in either visible.
 */
export function rangeTableIsSorted(ranges: readonly number[]): {
  readonly sorted: boolean;
  readonly codePoints: number;
  readonly ranges: number;
} {
  let sorted = ranges.length % 2 === 0;
  let codePoints = 0;
  let previousLast = -1;
  for (let index = 0; index + 1 < ranges.length; index += 2) {
    const first = ranges[index] as number;
    const last = ranges[index + 1] as number;
    if (first > last || first <= previousLast) {
      sorted = false;
    }
    previousLast = last;
    codePoints += last - first + 1;
  }
  return { sorted, codePoints, ranges: ranges.length / 2 };
}

/** Whether a code point may appear in **any** manifest string. */
export function stringCharAdmitted(codePoint: number): boolean {
  return inRanges(MANIFEST_STRING_ALLOWED, codePoint);
}

/**
 * Whether a code point may appear in a manifest **identifier**.
 *
 * UTS-39 §3 `Identifier_Status=Allowed`, plus `U+0020..=U+007E`. Strictly
 * narrower than {@link stringCharAdmitted}, which the differential asserts over
 * the whole table rather than assuming.
 */
export function identifierCharAdmitted(codePoint: number): boolean {
  return inRanges(MANIFEST_IDENTIFIER_ALLOWED, codePoint);
}

/** The script data one admitted identifier code point carries. */
export interface ScriptData {
  /** The `Script` property's tag. */
  readonly script: Script;
  /**
   * `Script_Extensions`, or `null` for `Common`/`Inherited`.
   *
   * `null` means "intersects everything", which is how `unicode-script`
   * represents those two values and why the intersection over a string is
   * decided entirely by its non-`null` members. An empty array is `Unknown`,
   * which intersects nothing.
   */
  readonly extension: readonly Script[] | null;
}

/**
 * The script data for one code point, or `undefined` outside the identifier
 * domain.
 *
 * The generated run table covers the **identifier** domain only, which is the
 * domain every caller in this file has already screened: {@link
 * identifierScripts} checks {@link identifierCharAdmitted} before asking, and
 * {@link screenIdentifier} reaches {@link isHighlyRestrictive} only after that
 * succeeded. `undefined` is therefore unreachable through the grammar and is
 * handled **fail-closed** (treated as `Unknown`, which no restriction level
 * admits) rather than left to a `!`.
 */
export function scriptDataOf(codePoint: number): ScriptData | undefined {
  let low = 0;
  let high = MANIFEST_SCRIPT_RUNS.length - 1;
  while (low <= high) {
    // Counted into the SAME instrument as `inRanges`, because this is the
    // module's SECOND binary search over attacker-reachable input and the
    // first draft of the probe counter covered only the first. Found by this
    // unit's census-row generator refusing to emit a row whose replacement text
    // already existed in the file -- the duplicate being the uninstrumented
    // loop right here. `identifierScripts` calls this per character, so the
    // O(log n) claim has to cover both or it covers half the walk.
    rangeProbes += 1;
    const middle = (low + high) >> 1;
    const run = MANIFEST_SCRIPT_RUNS[middle] as readonly [number, number, string, number];
    if (codePoint < run[0]) {
      high = middle - 1;
    } else if (codePoint > run[1]) {
      low = middle + 1;
    } else {
      // NOT `?? []`: the SECOND place that would collapse `null` (Common or
      // Inherited, which intersects everything) into `[]` (Unknown, which
      // intersects nothing). The hazard appeared twice in one call chain, which
      // is why the index is bounds-checked explicitly and the fallback is
      // spelled out — an out-of-range index is a malformed artifact and `[]` is
      // the fail-closed answer for it, while a `null` ENTRY must survive.
      const index = run[3];
      const extension =
        index >= 0 && index < MANIFEST_SCRIPT_EXTENSION_SETS.length
          ? (MANIFEST_SCRIPT_EXTENSION_SETS[index] as readonly Script[] | null)
          : [];
      return { script: run[2], extension };
    }
  }
  return undefined;
}

/** Why a string was refused by the text screen. */
export type TextRefusal =
  /** The string is not in Unicode Normalization Form C. */
  | { readonly kind: 'not_nfc'; readonly codePoint: number; readonly offset: number }
  /** A code point no manifest string of any kind may contain. */
  | {
      readonly kind: 'disallowed_character';
      readonly codePoint: number;
      readonly offset: number;
    }
  /** A code point outside UTS-39 §3 `Identifier_Status=Allowed`. */
  | {
      readonly kind: 'not_an_identifier_character';
      readonly codePoint: number;
      readonly offset: number;
    }
  /** An object KEY containing a code point above the Basic Multilingual Plane. */
  | { readonly kind: 'key_outside_bmp'; readonly codePoint: number; readonly offset: number }
  /** An identifier whose script mix is not UTS-39 §5.2 Highly Restrictive. */
  | { readonly kind: 'mixed_script'; readonly scripts: readonly Script[] }
  /** An identifier that is empty or is only common-script characters. */
  | { readonly kind: 'no_letters' }
  /** An identifier longer than the grammar permits. */
  | { readonly kind: 'too_long'; readonly bytes: number; readonly limit: number };

/**
 * The first code point at which `value` differs from its NFC form, or
 * `undefined` when it is already NFC.
 *
 * The offset is in **UTF-8 bytes**, like every offset the Rust side reports, so
 * the two refusals are comparable values rather than two conventions.
 *
 * For a decomposed spelling the reported code point is the **base letter**, not
 * the mark: NFC composes `e` + `U+0301` into `é`, so the two sequences already
 * disagree at the `e`. That is measured rather than reasoned — the Rust side's
 * first draft named the mark and was wrong.
 */
function firstNonNfc(value: string): { codePoint: number; offset: number } | undefined {
  const normalized = value.normalize('NFC');
  if (normalized === value) {
    return undefined;
  }
  const expected = [...normalized];
  let index = 0;
  let offset = 0;
  for (const char of value) {
    if (expected[index] !== char) {
      return { codePoint: char.codePointAt(0) as number, offset };
    }
    index += 1;
    offset += utf8CharLength(char.codePointAt(0) as number);
  }
  // The input is a strict prefix of its own NFC form. NFC never lengthens a
  // string it leaves otherwise alone, so this is unreachable — but a screen that
  // returned "already NFC" here would accept a non-NFC string, so it fails
  // closed on the end of the input rather than falling through.
  return { codePoint: 0, offset };
}

/**
 * Screen an arbitrary manifest string — a description, a schema key, an enum
 * member.
 *
 * Two rules, in this order: the string must be NFC, and every code point must be
 * in {@link stringCharAdmitted}.
 *
 * The NFC check runs **first**, and the order is observable: a decomposed
 * Devanagari spelling is made of admitted characters, so only the NFC rule
 * refuses it, while a bidi override is NFC-stable, so only the character rule
 * refuses that. A string failing both reports `not_nfc`, which is the more
 * specific fact about it — and that precedence is the only thing the ordering
 * changes, because nothing between the two rules has a side effect.
 */
export function screenString(value: string): TextRefusal | undefined {
  const nonNfc = firstNonNfc(value);
  if (nonNfc !== undefined) {
    return { kind: 'not_nfc', codePoint: nonNfc.codePoint, offset: nonNfc.offset };
  }
  let offset = 0;
  for (const char of value) {
    const codePoint = char.codePointAt(0) as number;
    if (!stringCharAdmitted(codePoint)) {
      return { kind: 'disallowed_character', codePoint, offset };
    }
    offset += utf8CharLength(codePoint);
  }
  return undefined;
}

/**
 * Screen an object member KEY: {@link screenString} plus the
 * Basic-Multilingual-Plane bound.
 *
 * Separately callable so a test can drive the bound at its **own** entry point
 * rather than only through a document — the shape M14's census row `T12` earned,
 * where a check reachable only through a caller that pre-empts it reads as
 * covered and is not.
 */
export function screenObjectKey(key: string): TextRefusal | undefined {
  const refusal = screenString(key);
  if (refusal !== undefined) {
    return refusal;
  }
  let offset = 0;
  for (const char of key) {
    const codePoint = char.codePointAt(0) as number;
    if (codePoint > MANIFEST_MAX_OBJECT_KEY_CODE_POINT) {
      return { kind: 'key_outside_bmp', codePoint, offset };
    }
    offset += utf8CharLength(codePoint);
  }
  return undefined;
}

/**
 * The scripts an identifier draws on, excluding {@link SCRIPT_COMMON} and
 * {@link SCRIPT_INHERITED}, in ISO 15924 tag order.
 *
 * Separate from {@link screenIdentifier} so a test can drive the script
 * computation directly with a deliberately-wrong input rather than only
 * observing that some refusal happened — and it carries its **own** domain arm
 * for the reason the Rust side's does: "unreachable through the current
 * supervisor" is not a defence for an exported function.
 *
 * A code point whose script is {@link SCRIPT_UNKNOWN} is refused rather than
 * contributing no script. That is the version-skew guard: the script tables and
 * the derived identifier domain are at **different** Unicode revisions
 * (`MANIFEST_SCRIPT_DATA_VERSION` against `MANIFEST_SCREEN_UCD_VERSION`), so a
 * code point the newer file admits and the older table cannot classify is
 * refused rather than silently treated as script-neutral.
 */
export function identifierScripts(value: string): readonly Script[] | TextRefusal {
  const seen = new Set<Script>();
  let offset = 0;
  for (const char of value) {
    const codePoint = char.codePointAt(0) as number;
    if (!identifierCharAdmitted(codePoint)) {
      return { kind: 'not_an_identifier_character', codePoint, offset };
    }
    const script = scriptDataOf(codePoint)?.script ?? SCRIPT_UNKNOWN;
    if (script === SCRIPT_UNKNOWN) {
      return { kind: 'not_an_identifier_character', codePoint, offset };
    }
    if (script !== SCRIPT_COMMON && script !== SCRIPT_INHERITED) {
      seen.add(script);
    }
    offset += utf8CharLength(codePoint);
  }
  // Tag order, which is what the Rust side's `BTreeSet<Script>` produces, so a
  // `mixed_script` refusal renders its list identically on both sides.
  return [...seen].sort();
}

/**
 * One code point's `Script_Extensions`, with "no row" and "universal"
 * distinguished.
 *
 * `null` means `Common`/`Inherited` — intersects everything. `[]` means
 * `Unknown` — intersects nothing. The two are **opposite** answers, and
 * `scriptDataOf(cp)?.extension ?? []` silently merges them, because `??` fires
 * on `null` as readily as on `undefined`. That is not a hypothetical: it was the
 * first defect this implementation had, and it made every name containing an
 * ASCII `_` or a digit read as script-mixing — `read_doc` refused with
 * `scripts: ['Latn']`, a refusal naming one script. Caught by the per-script
 * conformance fixtures on their first run.
 *
 * A code point with no row is outside the identifier domain, which
 * {@link screenIdentifier} has already refused; `[]` is the fail-closed answer
 * for it.
 */
function extensionOf(codePoint: number): readonly Script[] | null {
  const data = scriptDataOf(codePoint);
  return data === undefined ? [] : data.extension;
}

/**
 * Whether `value` meets UTS-39 §5.2 **Highly Restrictive**.
 *
 * Written straight from §5.2's two clauses, like the Rust side and for the same
 * reason — §5.1's augmented-script-set machinery needs the pseudo-scripts
 * `Jpan`, `Hanb` and `Kore`, which are not `Script` property values, so a reader
 * could not check an implementation of them against the specification:
 *
 * 1. **Single Script** — the intersection of every character's
 *    `Script_Extensions` is non-empty. `Common` and `Inherited` intersect
 *    everything, so digits, punctuation and combining marks never decide it.
 * 2. Otherwise, **one of `MANIFEST_HIGHLY_RESTRICTIVE_SETS` covers every
 *    character** — each character's `Script_Extensions` either is
 *    `Common`/`Inherited` or intersects that set.
 *
 * The empty string meets clause 1, because the intersection over no characters
 * is `Common`. That matches the Rust side exactly (`ScriptExtension::for_str`
 * starts from `Common`), and the emptiness of an identifier is
 * {@link TextRefusal} `no_letters`'s question rather than this one's.
 */
export function isHighlyRestrictive(value: string): boolean {
  // Clause 1. `undefined` is the still-universal state — every character seen so
  // far was `Common` or `Inherited` — which intersects everything and therefore
  // cannot be empty.
  let intersection: Set<Script> | undefined;
  for (const char of value) {
    const extension = extensionOf(char.codePointAt(0) as number);
    if (extension === null) {
      continue;
    }
    if (intersection === undefined) {
      intersection = new Set(extension);
    } else {
      for (const tag of [...intersection]) {
        if (!extension.includes(tag)) {
          intersection.delete(tag);
        }
      }
    }
  }
  if (intersection === undefined || intersection.size > 0) {
    return true;
  }
  // Clause 2.
  return MANIFEST_HIGHLY_RESTRICTIVE_SETS.some(set =>
    [...value].every(char => {
      const extension = extensionOf(char.codePointAt(0) as number);
      if (extension === null) {
        return true;
      }
      return extension.some(tag => set.includes(tag));
    }),
  );
}

/**
 * Screen an identifier — a tool name — under the full rule.
 *
 * NFC and the any-string character domain, then length, then the identifier
 * character domain, then the restriction level, then "has at least one letter".
 *
 * Ordering is deliberate and matches the Rust side: the character screens are
 * what make every later rule's input well-defined, and the length check runs
 * before the script computation so an over-long name is refused without being
 * walked twice.
 */
export function screenIdentifier(
  value: string,
  maxBytes = MAX_TOOL_NAME_BYTES,
): TextRefusal | undefined {
  const refusal = screenString(value);
  if (refusal !== undefined) {
    return refusal;
  }
  const bytes = utf8Length(value);
  if (bytes > maxBytes) {
    return { kind: 'too_long', bytes, limit: maxBytes };
  }
  const scripts = identifierScripts(value);
  if (!Array.isArray(scripts)) {
    return scripts as TextRefusal;
  }
  if (!isHighlyRestrictive(value)) {
    return { kind: 'mixed_script', scripts };
  }
  if (scripts.length === 0) {
    return { kind: 'no_letters' };
  }
  return undefined;
}

// ---------------------------------------------------------------------------
// The confusable skeleton (the derived table, with the algorithm written here)
// ---------------------------------------------------------------------------

/** `U+XXXX` or a space-separated run of them, as the artifact spells a target. */
function decodeCodePoints(spelling: string): string {
  let out = '';
  for (const token of spelling.split(' ')) {
    if (!/^U\+[0-9A-F]{4,6}$/.test(token)) {
      // A generated artifact that does not parse is a build defect, not input:
      // there is no caller who could supply this and no fail-closed answer that
      // is honest. Refusing loudly at module load is the only reading that does
      // not silently ship a partial fold table.
      throw new Error(`manifest fold table: \`${token}\` is not a \`U+XXXX\` code point`);
    }
    out += String.fromCodePoint(Number.parseInt(token.slice(2), 16));
  }
  return out;
}

/**
 * The derived fold table, as a lookup from source code point to prototype.
 *
 * Built from the generated artifact at module load rather than written out: the
 * 750 rows and their multi-code-point targets are what a fourth hand
 * transcription would get wrong, and M14's three transcriptions parting over
 * `U+03C5` is the measured precedent.
 */
const CONFUSABLE_FOLDS: ReadonlyMap<number, string> = (() => {
  const folds = new Map<number, string>();
  for (const row of MANIFEST_FOLD_TABLE) {
    const from = decodeCodePoints(row.from);
    if ([...from].length !== 1) {
      throw new Error(`manifest fold table: \`${row.from}\` is not a single code point`);
    }
    const codePoint = from.codePointAt(0) as number;
    if (folds.has(codePoint)) {
      throw new Error(`manifest fold table: \`${row.from}\` appears twice`);
    }
    folds.set(codePoint, decodeCodePoints(row.to));
  }
  return folds;
})();

/**
 * The UTS-39 §4 confusable prototype of one code point, if it has one.
 *
 * The target is a **string**: UTS-39's targets are sequences — `U+004D` M folds
 * to `rn` — and two of the eight lookalikes M14 shipped unguarded fold to
 * **digits**, which a "lowercase Latin letter" codomain could hold neither of.
 */
export function confusableFold(codePoint: number): string | undefined {
  return CONFUSABLE_FOLDS.get(codePoint);
}

/** The number of rows the derived table carries, for a test to compare. */
export const CONFUSABLE_FOLD_COUNT = CONFUSABLE_FOLDS.size;

/**
 * One (fold, lowercase, NFD) pass.
 *
 * The lowercase step is applied **per code point** and that is the *contract*,
 * not an implementation note. `String.prototype.toLowerCase` over a whole string
 * applies the context-sensitive `Final_Sigma` rule, so `Σ` at the end of a word
 * lowercases to `ς` and elsewhere to `σ` — a position-dependent rule, and two
 * independent implementations will not agree about where a word ends. Lowercasing
 * each code point on its own removes the context, which is why
 * `MANIFEST_LOWERCASE_FOLD` names the rule in the generated module.
 *
 * Exported so the **fixed point** is assertable: `MANIFEST_SKELETON_PASSES` is a
 * measured count, and the claim that a further pass is a no-op over the whole
 * admitted domain is a claim about this function rather than about
 * {@link skeleton}. A test that could only call `skeleton` would have to compare
 * two and four passes, which is a different and weaker statement.
 */
export function skeletonPass(value: string): string {
  let folded = '';
  for (const char of value) {
    const target = CONFUSABLE_FOLDS.get(char.codePointAt(0) as number);
    folded += target !== undefined ? target : char;
  }
  let lowered = '';
  for (const char of folded) {
    lowered += char.toLowerCase();
  }
  return lowered.normalize('NFD');
}

/**
 * The confusable skeleton of a string.
 *
 * NFD, then exactly `MANIFEST_SKELETON_PASSES` (fold, lowercase, NFD) passes —
 * a count the generator **measured** over the whole admitted domain rather than
 * chose. One pass is not enough: `U+00DE` Þ folds to `þ`, whose own fold is `p`,
 * so the second pass is reachable; a third is a provable no-op over all 33 820
 * admitted code points, which the differential asserts rather than states.
 *
 * Total: any string has a skeleton, including one outside the identifier domain.
 * The domain check is {@link screenIdentifier}'s job and doing it twice would
 * make this function fallible for no gain.
 */
export function skeleton(value: string): string {
  let current = value.normalize('NFD');
  for (let pass = 0; pass < MANIFEST_SKELETON_PASSES; pass += 1) {
    current = skeletonPass(current);
  }
  return current;
}

/** The skeleton of a single code point. */
export function skeletonOfCodePoint(codePoint: number): string {
  return skeleton(String.fromCodePoint(codePoint));
}

/**
 * The UTF-8 length of one code point, in bytes.
 *
 * Every offset and every length in this file is in UTF-8 bytes, because that is
 * the unit the Rust side's bounds and refusals are written in. A transcription
 * that used `String.length` would accept a Greek name the Rust side refuses,
 * which is precisely a divergence in the effective manifest.
 */
function utf8CharLength(codePoint: number): number {
  if (codePoint < 0x80) {
    return 1;
  }
  if (codePoint < 0x800) {
    return 2;
  }
  if (codePoint < 0x10000) {
    return 3;
  }
  return 4;
}

/** The UTF-8 length of a string, in bytes. */
export function utf8Length(value: string): number {
  let total = 0;
  for (const char of value) {
    total += utf8CharLength(char.codePointAt(0) as number);
  }
  return total;
}

/**
 * Compare two strings by **code point**, which is ascending UTF-8 byte order and
 * therefore the order the Rust side's `BTreeMap` and `sort_by(name)` produce.
 *
 * Not `Array.prototype.sort`'s default: that is UTF-16 code-unit order, and the
 * two disagree whenever an astral code point meets one in `U+E000..=U+FFFF`.
 * See the module header for which surfaces each half of the fix covers.
 */
export function compareByCodePoint(left: string, right: string): number {
  const first = [...left];
  const second = [...right];
  const shared = Math.min(first.length, second.length);
  for (let index = 0; index < shared; index += 1) {
    const a = (first[index] as string).codePointAt(0) as number;
    const b = (second[index] as string).codePointAt(0) as number;
    if (a !== b) {
      return a < b ? -1 : 1;
    }
  }
  return first.length - second.length;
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
    const keyOpen = this.at;
    const key = this.readString();
    // Object members are SORTED by key, and the canonical order has to be the
    // same order on both sides of the contract. `readString` has already applied
    // the character screen; what is added here is the ORDERING bound, on the
    // DECODED key rather than its raw span — a key written `\uD801\uDC00` must
    // reach the same refusal as the literal character, which is the bypass
    // `readString` already warns about, at the key position.
    if (this.policy === 'manifest_repertoire') {
      const refusal = screenObjectKey(key);
      if (refusal !== undefined) {
        throw new Refused({ kind: 'text', refusal, offset: keyOpen });
      }
    }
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
        // Ascending CODE-POINT order, which is ascending UTF-8 byte order and
        // therefore the order the Rust side's `BTreeMap` produces. NOT
        // `sort()`'s default UTF-16 code-unit order — see the module header for
        // why both this comparator and the astral-key refusal are here.
        const keys = [...current.members.keys()].sort(compareByCodePoint);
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

/**
 * The members every tool object must carry, with the first schema-registry
 * version that carries each one.
 *
 * Transcribed from `ToolCommitmentField::since_registry_version`, which is the
 * **algorithm** half of this file's split: the Rust side derives its member set
 * from this same per-member version and nothing on either side carries a
 * hand-written per-version list. Seven members over two versions is a thing a
 * person can transcribe correctly — unlike the 1 608-range character screen,
 * which is generated — but it is still *a* transcription, so it is diffed as a
 * SET against the generated artifact's `tool_members` in both directions by
 * `t_tool_manifest_parser_differential`, never against the Rust source and
 * never against the other implementation.
 *
 * # Why a member filtered out must be ABSENT rather than `null`
 *
 * A `null` member is a member: it occupies a key in the canonical object and
 * therefore changes the bytes `tool_manifest_hash` is taken over. Emitting
 * `"timeout_ms":null` under version 1 would move **every existing grant's
 * hash**, which is a forced re-consent for every live grant over a change that
 * does not affect them.
 */
export const TOOL_COMMITMENT_FIELDS: readonly {
  readonly id: string;
  readonly since: number;
}[] = Object.freeze([
  Object.freeze({ id: 'egress_class', since: SCHEMA_REGISTRY_VERSION }),
  Object.freeze({ id: 'idempotent', since: SCHEMA_REGISTRY_VERSION }),
  Object.freeze({ id: 'max_result_bytes', since: SCHEMA_REGISTRY_VERSION }),
  Object.freeze({ id: 'name', since: SCHEMA_REGISTRY_VERSION }),
  Object.freeze({ id: 'read_write_class', since: SCHEMA_REGISTRY_VERSION }),
  Object.freeze({ id: 'schema', since: SCHEMA_REGISTRY_VERSION }),
  Object.freeze({ id: 'timeout_ms', since: SCHEMA_REGISTRY_VERSION_2 }),
]);

/**
 * The members `version` requires and hashes, in canonical (code-point) order.
 *
 * Both halves of "explicit defaults only" run off this one list, so a manifest
 * that declares `timeout_ms` under version 1 is an `unknown_member` and one
 * that omits it under version 2 is a `missing_member` — the same precedence the
 * Rust grammar has, where the member-set check runs before the typed read.
 */
export function toolMembersForVersion(version: number): readonly string[] {
  return TOOL_COMMITMENT_FIELDS.filter(field => version >= field.since)
    .map(field => field.id)
    .sort(compareByCodePoint);
}

/**
 * The members every tool object must carry under version 1.
 *
 * Kept as a named export because M14 published it, and **derived** from
 * {@link toolMembersForVersion} rather than re-listed: two spellings of the
 * version-1 member set is the drift this file's own header warns about.
 */
export const TOOL_MEMBERS: readonly string[] = Object.freeze(
  toolMembersForVersion(SCHEMA_REGISTRY_VERSION),
);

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
  /**
   * The maximum size of one result, in bytes.
   *
   * **Its meaning depends on the schema-registry version** the manifest was
   * frozen under: version 1 counts the JSON payload only, version 2 counts the
   * payload plus every attachment's declared bytes
   * ({@link maxResultBytesCountsAttachmentBytes}). The *ceiling* is the same in
   * both.
   */
  readonly maxResultBytes: number;
  readonly idempotent: boolean;
  /**
   * The per-tool call timeout, in milliseconds — schema-registry version 2 and
   * later.
   *
   * `undefined` under version 1, where the grammar refuses the member outright,
   * so a version-1 manifest's canonical bytes and hash are **unchanged** by
   * version 2 existing.
   *
   * Spelled `?: number | undefined` rather than `?: number` because this
   * package compiles under `exactOptionalPropertyTypes`: with the shorter
   * spelling the member may be *absent* but may not be *present and undefined*,
   * and the parser produces exactly the latter for a version-1 tool. Writing
   * the union is what keeps one construction site for both versions — the
   * alternative is two object literals, which is two places for a member to be
   * forgotten.
   */
  readonly timeoutMs?: number | undefined;
}

/** A manifest that parsed, validated and froze. */
export interface ParsedManifest {
  readonly tools: readonly ParsedTool[];
  /**
   * The schema-registry version the **document declared**, which is inside the
   * freeze: a schema whose meaning changed between registry versions must
   * re-consent, and a hash that omitted the version could not say so.
   */
  readonly schemaRegistryVersion: number;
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

  const declaredVersion = document.members.get('schema_registry_version');
  if (declaredVersion === undefined || declaredVersion.type !== 'integer') {
    return refuse('wrong_type', 'manifest.schema_registry_version must be an integer');
  }
  // A MATCH against the implemented list, never a floor: version 0 and version
  // 3 are both refused, because "at least version N" would admit a registry
  // whose keyword meanings this build does not know. M14 compared for equality
  // with the DEFAULT version, which silently meant "version 2 is unimplemented
  // here" once M22 implemented it on the Rust side (M22 residual 2).
  if (!IMPLEMENTED_SCHEMA_REGISTRY_VERSIONS.includes(declaredVersion.value)) {
    return refuse(
      'unsupported_schema_registry_version',
      `declared ${declaredVersion.value}, implemented ${IMPLEMENTED_SCHEMA_REGISTRY_VERSIONS.join(
        ', ',
      )}`,
    );
  }
  const version = declaredVersion.value;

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
    const parsed = parseTool(toolsValue.items[index] as CanonicalValue, index, version);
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
    // The timeout range, at the SEMANTIC layer rather than in `parseTool`, for
    // the reason the Rust side gives: the member's presence and type are the
    // member set's and the typed read's business, and its VALUE is a defect the
    // consent surface must be able to report beside every other defect of the
    // same manifest.
    //
    // An INCLUSIVE range at both ends. The `!== undefined` guard is what makes
    // the check version-selected without a second version test: `timeout_ms` is
    // read only when the version carries it, and the member set has already
    // refused a version-1 manifest that declared one.
    if (tool.timeoutMs !== undefined) {
      if (tool.timeoutMs < MIN_TOOL_TIMEOUT_MS || tool.timeoutMs > MAX_TOOL_TIMEOUT_MS) {
        defects.push(
          `tool \`${tool.name}\` declares a timeout of ${tool.timeoutMs} ms, outside the ` +
            `inclusive range ${MIN_TOOL_TIMEOUT_MS}..=${MAX_TOOL_TIMEOUT_MS}`,
        );
      }
    }
  }
  if (defects.length > 0) {
    return refuse('semantics', defects.join('; '));
  }

  // Sorted by name, so the canonical form does not depend on the order the
  // client happened to send them in — and sorted by CODE POINT, which is what
  // the Rust side's `sort_by(|a, b| a.name.cmp(&b.name))` over UTF-8 bytes
  // produces. A tool NAME is not bounded to the BMP the way an object key is,
  // so unlike the key order this one has no refusal behind it: the comparator is
  // the whole mechanism.
  const sorted = [...tools].sort((left, right) => compareByCodePoint(left.name, right.name));
  return {
    tools: sorted,
    schemaRegistryVersion: version,
    // The version the DOCUMENT declared, never the default: a version-2
    // manifest re-canonicalized as version 1 drops `timeout_ms` from the bytes
    // the hash is taken over, which is a hash the user's consent was never
    // bound to.
    canonicalJson: canonicalDocument(sorted, version),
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

function parseTool(
  value: CanonicalValue,
  index: number,
  version: number,
): ParsedTool | ManifestRefusal {
  const path = `manifest.tools[${index}]`;
  if (value.type !== 'object') {
    return refuse('wrong_type', `${path} must be an object, got ${value.type}`);
  }
  const memberRefusal = checkMemberSet(value.members, path, toolMembersForVersion(version));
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
  // Version-gated, and the gate is the member set above rather than a second
  // rule here: under version 1 `timeout_ms` is already an `unknown_member`, so
  // this lookup cannot find one. `undefined` under version 1 is therefore an
  // ABSENCE the canonical writer must reproduce, not a missing value to default.
  let timeoutMs: number | undefined;
  if (version >= SCHEMA_REGISTRY_VERSION_2) {
    const declared = value.members.get('timeout_ms');
    if (declared === undefined || declared.type !== 'integer') {
      return refuse('wrong_type', `${path}.timeout_ms must be an integer`);
    }
    timeoutMs = declared.value;
  }
  return {
    name: name.value,
    schemaJson: toCanonicalJson(schema),
    readWriteClass: readWrite.value,
    egressClass: egress.value,
    maxResultBytes: maxResult.value,
    idempotent: idempotent.value,
    timeoutMs,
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
export function canonicalDocument(tools: readonly ParsedTool[], version: number): string {
  // Which members this version hashes, read from the ONE per-member version
  // table the member-set check also reads. A second list here would be a second
  // answer to "does version 1 hash `timeout_ms`", and the two would part.
  const hashed = new Set(toolMembersForVersion(version));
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
    if (hashed.has('timeout_ms')) {
      // `DEFAULT_TOOL_TIMEOUT_MS`'s counterpart on the Rust side, and the same
      // reasoning: the fallback is for a tool assembled outside the parser,
      // because under version 2 the grammar requires the member and
      // `undefined` cannot reach here from a parsed manifest. Hashing a NUMBER
      // rather than `null` keeps the canonical form one the parser could
      // itself emit.
      members.set('timeout_ms', {
        type: 'integer',
        value: tool.timeoutMs ?? DEFAULT_TOOL_TIMEOUT_MS,
      });
    }
    return { type: 'object', members };
  });
  const document = new Map<string, CanonicalValue>();
  document.set('schema_registry_version', {
    type: 'integer',
    value: version,
  });
  document.set('tools', { type: 'array', items: toolValues });
  return toCanonicalJson({ type: 'object', members: document });
}
