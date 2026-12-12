// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The WebUI's message value and localizer (specs/Localization.md § Message API,
 * § WebUI, L10N-AREQ2..5).
 *
 * `Msg` is what components take where they show text: a branded object no
 * string literal satisfies, made by the `t` tag, `tn` and the generated `msg`
 * typed IDs (rewritten at build time by the Vite plugin), or by `verbatim` for
 * text that is never translated. A `Localizer` formats it: for each locale of
 * its fallback chain it looks the message up in the compiled catalogs, then
 * formats the English MessageFormat 2 source the message carries, so a missing
 * translation shows English, never an ID.
 */

import { MessageFormat } from 'messageformat';

import { negotiate, SOURCE_LOCALE } from './negotiate';
import { type Part, type Pseudo, PSEUDO_LOCALES, transformParts } from './pseudo';

declare const MSG_BRAND: unique symbol;

/** A translatable message, or verbatim text explicitly marked as such. */
export type Msg = {
  readonly [MSG_BRAND]: true;
  /** The namespace whose catalogs hold the message; empty for verbatim text. */
  readonly ns: string;
  /** The catalog ID: `t-…` for a literal, the typed ID otherwise; empty for verbatim. */
  readonly id: string;
  /** The English MessageFormat 2 source (the verbatim text itself for verbatim). */
  readonly source: string;
  readonly args: Readonly<Record<string, unknown>>;
  readonly verbatim: boolean;
};

/** Text shown as given in every locale: user and agent content, paths, identifiers. */
export function verbatim(text: string): Msg {
  return { ns: '', id: '', source: text, args: {}, verbatim: true } as unknown as Msg;
}

/** What the Vite plugin's rewritten `t`, `tn` and `msg` calls construct. Not public API. */
export function __msg(
  ns: string,
  id: string,
  source: string,
  args: Record<string, unknown> = {},
): Msg {
  return { ns, id, source, args, verbatim: false } as unknown as Msg;
}

/** Compiled catalogs: locale → namespace → catalog ID → MessageFormat 2 source. */
export type Catalogs = Record<string, Record<string, Record<string, string>>>;

/**
 * The arguments as the formatter gets them: numbers and bigints as their plain
 * `String()` form, everything else as is. MessageFormat 2 formats a bare
 * number placeholder with `:number`, which groups digits ("5,234"), so a
 * `t\`waiting ${ms} ms\`` would change today's English output; with plain
 * strings a bare `{$ms}` renders as the template literal did. A message that
 * wants locale formatting declares it (`{$x :number}`), and `:number` accepts
 * a numeric string, so `tn`'s `.input {$count :number}` still selects plurals
 * (specs/Localization.md § Message API).
 */
function plainArgs(args: Readonly<Record<string, unknown>>): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const [name, value] of Object.entries(args))
    out[name] = typeof value === 'number' || typeof value === 'bigint' ? String(value) : value;
  return out;
}

/** Languages written right to left (l10n/locales.toml), by language subtag. */
const RIGHT_TO_LEFT = new Set(['ar', 'fa', 'he', 'ur']);

/** The writing direction of a locale. */
export function directionOf(locale: string): 'ltr' | 'rtl' {
  return RIGHT_TO_LEFT.has((locale.split('-')[0] ?? '').toLowerCase()) ? 'rtl' : 'ltr';
}

/** Formats messages for one resolved locale. */
export class Localizer {
  /** The resolved locale (a pseudo-locale's tag when one is active). */
  readonly locale: string;
  /** The fallback chain, ending in `en`. */
  readonly chain: readonly string[];
  readonly pseudo: Pseudo | undefined;
  readonly dir: 'ltr' | 'rtl';
  private readonly catalogs: Catalogs;
  private readonly compiled = new Map<string, MessageFormat<string, string>>();

  /**
   * Resolves `requested` against the locales `catalogs` holds (plus `en`, and
   * the pseudo-locales when `offerPseudo`).
   */
  constructor(requested: readonly string[], catalogs: Catalogs, offerPseudo = false) {
    this.catalogs = catalogs;
    const first = requested[0] as Pseudo | undefined;
    if (offerPseudo && first !== undefined && PSEUDO_LOCALES.includes(first)) {
      this.pseudo = first;
      this.locale = first;
      this.chain = [SOURCE_LOCALE];
      this.dir = first === 'ar-XB' ? 'rtl' : 'ltr';
      return;
    }
    const available = [SOURCE_LOCALE, ...Object.keys(catalogs).filter(l => l !== SOURCE_LOCALE)];
    this.chain = negotiate(requested, available);
    // negotiate() always ends the chain with the source locale.
    this.locale = this.chain[0] ?? SOURCE_LOCALE;
    this.pseudo = undefined;
    this.dir = directionOf(this.locale);
  }

  private formatter(locale: string, source: string): MessageFormat<string, string> {
    const cacheKey = `${locale}\u0000${source}`;
    let mf = this.compiled.get(cacheKey);
    if (mf === undefined) {
      // Bidi isolation only for right-to-left locales, so English output stays
      // byte-identical to text without localization (spec § Message format).
      mf = new MessageFormat(locale, source, {
        bidiIsolation: this.dir === 'rtl' && this.pseudo === undefined ? 'default' : 'none',
      });
      this.compiled.set(cacheKey, mf);
    }
    return mf;
  }

  /** Formats a message; formatting errors fall back to the English source. */
  format(msg: Msg): string {
    if (msg.verbatim) return msg.source;
    if (this.pseudo !== undefined) return this.formatPseudo(msg);
    for (const locale of this.chain) {
      const source = this.catalogs[locale]?.[msg.ns]?.[msg.id];
      if (source !== undefined) {
        try {
          return this.formatter(locale, source).format(plainArgs(msg.args));
        } catch {
          // A translation that does not format falls through to the next locale.
        }
      }
    }
    try {
      return this.formatter(SOURCE_LOCALE, msg.source).format(plainArgs(msg.args));
    } catch {
      // English source that does not format (a build that skipped the plugin's
      // checks): show it as written rather than throw inside a render.
      return msg.source;
    }
  }

  private formatPseudo(msg: Msg): string {
    const parts: Part[] = [];
    for (const part of this.formatter(SOURCE_LOCALE, msg.source).formatToParts(
      plainArgs(msg.args),
    )) {
      if (part.type === 'text') parts.push({ text: String(part.value) });
      // Markup has no text of its own, and isolation is the transform's job.
      else if (part.type === 'bidiIsolation' || part.type === 'markup') continue;
      // An expression that failed to format shows its source, as format() does.
      else if (part.type === 'fallback')
        parts.push({ placeholder: `{${String((part as { source?: unknown }).source ?? '')}}` });
      else if ('parts' in part && Array.isArray(part.parts))
        parts.push({
          placeholder: part.parts.map((p: { value?: unknown }) => String(p.value ?? '')).join(''),
        });
      else parts.push({ placeholder: String((part as { value?: unknown }).value ?? '') });
    }
    return transformParts(this.pseudo!, parts);
  }
}
