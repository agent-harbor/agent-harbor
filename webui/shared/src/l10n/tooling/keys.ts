// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Message keys (specs/Localization.md § Message API, "Keys"): the first eight
 * bytes, read big-endian, of SHA-256 over the UTF-8 string
 * `"l10n-msg-1" 0x00 domain 0x00 …`. The same derivation runs in Nim, Rust
 * (`crates/ah-l10n`) and here; `l10n/key-vectors.toml` pins all of them.
 *
 * Build-time only (the Vite plugin and the extractor): it uses Node's crypto,
 * and the runtime receives keys already computed.
 */

import { createHash } from 'node:crypto';

const TAG = 'l10n-msg-1';
const CROCKFORD = '0123456789abcdefghjkmnpqrstvwxyz';
const SPELLING_DIGITS = 13;

/** NFC with each CR LF turned into LF; nothing else is normalized. */
export function normalizeText(text: string): string {
  return text.replace(/\r\n/g, '\n').normalize('NFC');
}

function digest(parts: readonly string[]): bigint {
  const hash = createHash('sha256');
  hash.update(TAG, 'utf8');
  for (const part of parts) {
    hash.update(Buffer.from([0]));
    hash.update(part, 'utf8');
  }
  return hash.digest().readBigUInt64BE(0);
}

/** A source-text literal: domain `lit`, then `ctx 0x00 text`. */
export function literalKey(ctx: string | undefined, text: string): bigint {
  return digest(['lit', ctx ?? '', normalizeText(text)]);
}

/** A typed ID, or a literal with an explicit `id`: domain `id`. */
export function idKey(id: string): bigint {
  return digest(['id', id]);
}

/** A plural helper (`tn`): domain `tn`, then ctx, count name, singular, plural. */
export function pluralKey(
  ctx: string | undefined,
  count: string,
  singular: string,
  plural: string,
): bigint {
  return digest(['tn', ctx ?? '', count, normalizeText(singular), normalizeText(plural)]);
}

/** `t-` and 13 lower-case Crockford base32 digits, most significant first. */
export function spell(key: bigint): string {
  let out = '';
  let value = key;
  for (let i = 0; i < SPELLING_DIGITS; i++) {
    out = CROCKFORD[Number(value & 31n)] + out;
    value >>= 5n;
  }
  return `t-${out}`;
}
