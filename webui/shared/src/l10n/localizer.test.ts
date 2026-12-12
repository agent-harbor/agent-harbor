// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The localizer over compiled catalogs (specs/Localization.md § WebUI,
 * § Message format and message IDs, L10N-AREQ5): fallback to English, bidi
 * isolation only for right-to-left locales, MessageFormat 2 selection, and the
 * pseudo-locales on MessageFormat 2 text parts.
 */

import { describe, expect, it } from 'vitest';

import { __msg, type Catalogs, Localizer, verbatim } from './localizer';
import { transformParts } from './pseudo';

const catalogs: Catalogs = {
  de: {
    fixture: {
      't-5hhb7sf69eyhk': 'Entwurf speichern',
      'fixture-greeting': 'Hallo, {$user}!',
    },
  },
  es: {
    fixture: {
      't-dztcw3hfdtt1v':
        '.input {$gender :string}\n.match $gender\nfemale {{{$user} está conectada}}\n* {{{$user} está conectado}}',
    },
  },
  ar: { fixture: { 'fixture-greeting': 'مرحبا {$user}' } },
};

const saveDraft = __msg('fixture', 't-5hhb7sf69eyhk', 'Save draft');
const greeting = (user: string) =>
  __msg('fixture', 'fixture-greeting', 'Hello, {$user}!', { user });
const online = (user: string, gender: string) =>
  __msg('fixture', 't-dztcw3hfdtt1v', '{$user} is online', { user, gender });
const onlyEnglish = __msg('fixture', 't-7zta6qgdn6ps6', 'Only in English');

describe('l10n localizer', () => {
  it('l10n_english_output_unchanged', () => {
    const en = new Localizer(['en-US'], catalogs);
    expect(en.locale).toBe('en');
    expect(en.dir).toBe('ltr');
    const text = en.format(greeting('Ana'));
    expect(text).toBe('Hello, Ana!');
    expect(text).not.toMatch(/[⁦-⁩]/u);
    expect(en.format(saveDraft)).toBe('Save draft');
  });

  it('l10n_translation_and_fallback', () => {
    const de = new Localizer(['de-AT'], catalogs);
    expect(de.locale).toBe('de');
    expect(de.format(saveDraft)).toBe('Entwurf speichern');
    expect(de.format(greeting('Ana'))).toBe('Hallo, Ana!');
    expect(de.format(onlyEnglish)).toBe('Only in English');
    expect(de.format(verbatim('/tmp/a b'))).toBe('/tmp/a b');
  });

  it('l10n_ts_gender_literal', () => {
    const en = new Localizer(['en'], catalogs);
    const es = new Localizer(['es'], catalogs);
    for (const gender of ['female', 'male', 'other'])
      expect(en.format(online('Ana', gender))).toBe('Ana is online');
    expect(es.format(online('Ana', 'female'))).toBe('Ana está conectada');
    expect(es.format(online('Luis', 'male'))).toBe('Luis está conectado');
  });

  it('l10n_pseudo_locales_follow_the_vectors', () => {
    const enXA = new Localizer(['en-XA'], catalogs, true);
    const arXB = new Localizer(['ar-XB'], catalogs, true);
    // The vector `Hello, {$name}!` with name = World (l10n/pseudo-vectors.toml).
    expect(enXA.format(greeting('World'))).toBe('[Ĥéļļö, World! one tw]');
    expect(arXB.format(greeting('World'))).toBe('‮Hello, ‬⁨World⁩‮!‬');
    expect(arXB.dir).toBe('rtl');
    // Not offered: an ordinary negotiation that ends in English.
    expect(new Localizer(['en-XA'], catalogs, false).pseudo).toBeUndefined();
  });

  it('l10n_isolation_only_right_to_left', () => {
    const ar = new Localizer(['ar'], catalogs);
    expect(ar.dir).toBe('rtl');
    expect(ar.format(greeting('Ana'))).toMatch(/⁨Ana⁩|⁧Ana⁩|⁦Ana⁩/u);
  });

  it('passes numbers as plain text; a message that annotates :number gets locale formatting', () => {
    const en = new Localizer(['en'], catalogs);
    expect(en.format(__msg('fixture', 't-n', 'id {$n}', { n: 5234 }))).toBe('id 5234');
    expect(en.format(__msg('fixture', 't-big', 'id {$n}', { n: 12345678901234567890n }))).toBe(
      'id 12345678901234567890',
    );
    expect(en.format(__msg('fixture', 't-g', '{$n :number} files', { n: 5234 }))).toBe(
      '5,234 files',
    );
  });

  it('shows English source that does not format instead of throwing (fleet-review-2)', () => {
    const broken = __msg('fixture', 't-broken', 'Hello, {$user');
    expect(new Localizer(['de'], catalogs).format(broken)).toBe('Hello, {$user');
  });

  it('drops markup under a pseudo-locale instead of an empty placeholder (fleet-review-2)', () => {
    const marked = __msg('fixture', 't-marked', 'Read {#b}this{/b} now');
    // ar-XB isolates every placeholder, so markup taken for one shows as an empty ⁨⁩ pair.
    const arXB = new Localizer(['ar-XB'], catalogs, true);
    const text = arXB.format(marked);
    expect(text).not.toContain('⁨⁩');
    expect(text).toBe(
      transformParts('ar-XB', [{ text: 'Read ' }, { text: 'this' }, { text: ' now' }]),
    );
  });

  it('shows a failed expression as its {source} under a pseudo-locale (fleet-review-2)', () => {
    // No `user` argument: the expression falls back, and shows as {$user}, not as nothing.
    const missing = __msg('fixture', 'fixture-greeting', 'Hello, {$user}!');
    expect(new Localizer(['en-XA'], catalogs, true).format(missing)).toContain('{$user}');
  });
});
