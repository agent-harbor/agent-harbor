/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A link inside a localized sentence. The sentence stays one message (its
 * translation may move the link anywhere: specs/Localization.md § Message
 * API forbids concatenating fragments), with the link as a placeholder whose
 * value is `LINK_MARK`; the formatted text is split around the mark and the
 * caller draws the link between the two halves.
 */

/**
 * The placeholder value that marks where the link goes: a private-use
 * character, so it never occurs in a translation or in English text.
 */
export const LINK_MARK = '\uE000';

/**
 * The mark together with any bidi isolation around it. A right to left
 * locale wraps each placeholder value in an isolate (U+2066 LRI, U+2067 RLI
 * or U+2068 FSI ... U+2069 PDI, see
 * https://www.unicode.org/reports/tr9/#Explicit_Directional_Isolates), so splitting at the bare mark would leave an unpaired opener at the end of
 * the first half and an unpaired closer at the start of the second.
 */
const ISOLATED_MARK = new RegExp(`[\\u2066-\\u2068]?${LINK_MARK}\\u2069?`, 'g');

/**
 * The text before and after the link in a formatted sentence.
 *
 * The isolation marks adjacent to the mark are dropped with it. A repeated
 * mark (a translation that names the link twice) keeps the first position;
 * later ones are removed. When a translation drops the mark, the link cannot
 * be placed inside the sentence: it follows the whole text after a space,
 * so the sentence and the link do not run together.
 */
export function aroundLink(text: string): [before: string, after: string] {
  const parts = text.split(ISOLATED_MARK);
  if (parts.length < 2) return [`${text} `, ''];
  return [parts[0] ?? '', parts.slice(1).join('')];
}
