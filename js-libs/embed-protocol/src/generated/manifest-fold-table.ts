// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// GENERATED FILE — DO NOT EDIT BY HAND.
//
// Rendered from `third_party::manifest::fold_table` by:
//     cargo run -p ah-platform-api \
//     --example dump_third_party_contract
//
// The confusable fold table, pinned. `SKELETON` in `../manifest.ts` and
// `manifest::text::skeleton_char` in the platform repository are two
// hand-written spellings of this mapping; this file is a THIRD, and each
// side asserts itself against it. That is what makes a divergence a
// failing test: both tables once carried 108 entries over the same 108
// code points with exactly one target different (U+03C5, `u` in Rust and
// `y` here), and nothing compared them.

/** One row of the pinned fold table. */
export interface ManifestFoldRow {
  /** The repertoire code point being folded. */
  readonly from: string;
  /** The lowercase Latin representative it folds to. */
  readonly to: string;
}

/** The Latin capitals both implementations fold by a rule rather than by a row. */
export const MANIFEST_ASCII_CASE_FOLD: { readonly first: string; readonly last: string } = {
  first: 'U+0041',
  last: 'U+005A',
};

/** Non-identity folds over the repertoire, per script. */
export const MANIFEST_FOLDS_BY_SCRIPT: readonly (readonly [string, number])[] = [
  ['common', 2],
  ['latin', 81],
  ['greek', 24],
  ['cyrillic', 24],
];

/** Total non-identity folds over the repertoire. */
export const MANIFEST_NON_IDENTITY_FOLD_COUNT = 131;

/** Every explicit fold row, sorted by code point. */
export const MANIFEST_FOLD_TABLE: readonly ManifestFoldRow[] = [
  { from: 'U+0030', to: 'U+006F' },
  { from: 'U+0031', to: 'U+006C' },
  { from: 'U+0049', to: 'U+006C' },
  { from: 'U+004F', to: 'U+006F' },
  { from: 'U+006C', to: 'U+006C' },
  { from: 'U+00C0', to: 'U+0061' },
  { from: 'U+00C1', to: 'U+0061' },
  { from: 'U+00C2', to: 'U+0061' },
  { from: 'U+00C3', to: 'U+0061' },
  { from: 'U+00C4', to: 'U+0061' },
  { from: 'U+00C5', to: 'U+0061' },
  { from: 'U+00C7', to: 'U+0063' },
  { from: 'U+00C8', to: 'U+0065' },
  { from: 'U+00C9', to: 'U+0065' },
  { from: 'U+00CA', to: 'U+0065' },
  { from: 'U+00CB', to: 'U+0065' },
  { from: 'U+00CC', to: 'U+0069' },
  { from: 'U+00CD', to: 'U+0069' },
  { from: 'U+00CE', to: 'U+0069' },
  { from: 'U+00CF', to: 'U+0069' },
  { from: 'U+00D1', to: 'U+006E' },
  { from: 'U+00D2', to: 'U+006F' },
  { from: 'U+00D3', to: 'U+006F' },
  { from: 'U+00D4', to: 'U+006F' },
  { from: 'U+00D5', to: 'U+006F' },
  { from: 'U+00D6', to: 'U+006F' },
  { from: 'U+00D8', to: 'U+006F' },
  { from: 'U+00D9', to: 'U+0075' },
  { from: 'U+00DA', to: 'U+0075' },
  { from: 'U+00DB', to: 'U+0075' },
  { from: 'U+00DC', to: 'U+0075' },
  { from: 'U+00DD', to: 'U+0079' },
  { from: 'U+00E0', to: 'U+0061' },
  { from: 'U+00E1', to: 'U+0061' },
  { from: 'U+00E2', to: 'U+0061' },
  { from: 'U+00E3', to: 'U+0061' },
  { from: 'U+00E4', to: 'U+0061' },
  { from: 'U+00E5', to: 'U+0061' },
  { from: 'U+00E7', to: 'U+0063' },
  { from: 'U+00E8', to: 'U+0065' },
  { from: 'U+00E9', to: 'U+0065' },
  { from: 'U+00EA', to: 'U+0065' },
  { from: 'U+00EB', to: 'U+0065' },
  { from: 'U+00EC', to: 'U+0069' },
  { from: 'U+00ED', to: 'U+0069' },
  { from: 'U+00EE', to: 'U+0069' },
  { from: 'U+00EF', to: 'U+0069' },
  { from: 'U+00F1', to: 'U+006E' },
  { from: 'U+00F2', to: 'U+006F' },
  { from: 'U+00F3', to: 'U+006F' },
  { from: 'U+00F4', to: 'U+006F' },
  { from: 'U+00F5', to: 'U+006F' },
  { from: 'U+00F6', to: 'U+006F' },
  { from: 'U+00F8', to: 'U+006F' },
  { from: 'U+00F9', to: 'U+0075' },
  { from: 'U+00FA', to: 'U+0075' },
  { from: 'U+00FB', to: 'U+0075' },
  { from: 'U+00FC', to: 'U+0075' },
  { from: 'U+00FD', to: 'U+0079' },
  { from: 'U+00FF', to: 'U+0079' },
  { from: 'U+0391', to: 'U+0061' },
  { from: 'U+0392', to: 'U+0062' },
  { from: 'U+0395', to: 'U+0065' },
  { from: 'U+0396', to: 'U+007A' },
  { from: 'U+0397', to: 'U+0068' },
  { from: 'U+0399', to: 'U+006C' },
  { from: 'U+039A', to: 'U+006B' },
  { from: 'U+039C', to: 'U+006D' },
  { from: 'U+039D', to: 'U+006E' },
  { from: 'U+039F', to: 'U+006F' },
  { from: 'U+03A1', to: 'U+0070' },
  { from: 'U+03A4', to: 'U+0074' },
  { from: 'U+03A5', to: 'U+0079' },
  { from: 'U+03A7', to: 'U+0078' },
  { from: 'U+03B1', to: 'U+0061' },
  { from: 'U+03B5', to: 'U+0065' },
  { from: 'U+03B9', to: 'U+0069' },
  { from: 'U+03BA', to: 'U+006B' },
  { from: 'U+03BD', to: 'U+0076' },
  { from: 'U+03BF', to: 'U+006F' },
  { from: 'U+03C1', to: 'U+0070' },
  { from: 'U+03C4', to: 'U+0074' },
  { from: 'U+03C5', to: 'U+0075' },
  { from: 'U+03C7', to: 'U+0078' },
  { from: 'U+0410', to: 'U+0061' },
  { from: 'U+0412', to: 'U+0062' },
  { from: 'U+0415', to: 'U+0065' },
  { from: 'U+041A', to: 'U+006B' },
  { from: 'U+041C', to: 'U+006D' },
  { from: 'U+041D', to: 'U+0068' },
  { from: 'U+041E', to: 'U+006F' },
  { from: 'U+0420', to: 'U+0070' },
  { from: 'U+0421', to: 'U+0063' },
  { from: 'U+0422', to: 'U+0074' },
  { from: 'U+0423', to: 'U+0079' },
  { from: 'U+0425', to: 'U+0078' },
  { from: 'U+0430', to: 'U+0061' },
  { from: 'U+0432', to: 'U+0062' },
  { from: 'U+0435', to: 'U+0065' },
  { from: 'U+043A', to: 'U+006B' },
  { from: 'U+043C', to: 'U+006D' },
  { from: 'U+043D', to: 'U+0068' },
  { from: 'U+043E', to: 'U+006F' },
  { from: 'U+0440', to: 'U+0070' },
  { from: 'U+0441', to: 'U+0063' },
  { from: 'U+0442', to: 'U+0074' },
  { from: 'U+0443', to: 'U+0079' },
  { from: 'U+0445', to: 'U+0078' },
];
