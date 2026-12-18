// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Pseudo-locales (specs/Localization.md § Pseudo-locales, L10N-AREQ5): one rule
 * in every product, pinned by `l10n/pseudo-vectors.toml`. `en-XA` accents the
 * message text and pads the whole message inside `[` `]`; `ar-XB` wraps each
 * text run in U+202E … U+202C and isolates each placeholder in U+2068 … U+2069,
 * except a message that is a lone placeholder. Mirrors `crates/ah-l10n`'s
 * `pseudo::transform_parts`.
 */

export type Pseudo = 'en-XA' | 'ar-XB';

export const PSEUDO_LOCALES: readonly Pseudo[] = ['en-XA', 'ar-XB'];

const PLAIN = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ';
const ACCENTED = Array.from('åƀçðéƒĝĥîĵķļɱñöþǫŕšţûṽŵẋýžÅƁÇÐÉƑĜĤÎĴĶĻḾÑÖÞǪŔŠŢÛṼŴẊÝŽ');

/** The filler `en-XA` grows a message with. */
export const FILLER = 'one two three four five six seven eight nine ten ';

/** One part of a message: text the transform changes, or a placeholder value. */
export type Part = { text: string } | { placeholder: string };

/** The look-alike of one character (itself when it is not an ASCII letter). */
export function accent(char: string): string {
  const index = PLAIN.indexOf(char);
  return index >= 0 && char.length === 1 ? (ACCENTED[index] ?? char) : char;
}

/** Characters `en-XA` adds for n characters of message text: ceil(2n/5) + 2. */
export function expansion(n: number): number {
  return n === 0 ? 0 : Math.ceil((2 * n) / 5) + 2;
}

/** Applies a pseudo-locale to a message given as parts. */
export function transformParts(pseudo: Pseudo, parts: readonly Part[]): string {
  if (pseudo === 'en-XA') {
    let body = '';
    let n = 0;
    for (const part of parts) {
      if ('text' in part) {
        const chars = Array.from(part.text);
        n += chars.length;
        body += chars.map(accent).join('');
      } else {
        body += part.placeholder;
      }
    }
    const pad = expansion(n);
    if (pad === 0) return `[${body}]`;
    let filler = '';
    while (filler.length < pad) filler += FILLER;
    return `[${body} ${filler.slice(0, pad).trimEnd()}]`;
  }
  const only = parts.length === 1 ? parts[0] : undefined;
  if (only !== undefined && 'placeholder' in only) return only.placeholder;
  return parts
    .map(part =>
      'text' in part
        ? part.text === ''
          ? ''
          : `\u202E${part.text}\u202C`
        : `\u2068${part.placeholder}\u2069`,
    )
    .join('');
}
