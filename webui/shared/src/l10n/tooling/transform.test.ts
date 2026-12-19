// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The source-text form's build step (specs/Localization.md § Message API,
 * L10N-AREQ2): rewriting, keys shared with Rust's t!/tn!, and the build errors
 * of l10n_ts_compile_errors that the plugin owns (each with a twin that builds).
 */

import { describe, expect, it } from 'vitest';

import { KeyRegistry, L10nSourceError, transformSource } from './transform';

const run = (code: string, registry = new KeyRegistry()) =>
  transformSource(code, 'fixture.tsx', 'fixture', registry);

describe('l10n source transform', () => {
  it("rewrites both source-text forms with Rust's keys", () => {
    const { code, literals } = run(
      'const a = t`Save draft`; const b = t`${user} replied`; const c = tn("{$count} file", "{$count} files", { count }); const d = t({ ctx: "verb" })`Open`;',
    );
    // The same keys as crates/ah-l10n-tests' t!("Save draft"), t!("{$user} replied"),
    // tn!(…, count = …) and t!("Open", ctx = "verb").
    expect(literals.map(l => l.id)).toEqual([
      't-5hhb7sf69eyhk',
      't-fmz1zb6rydqp1',
      't-94m8hcmfnk80w',
      't-36zbbz93zg5k5',
    ]);
    expect(code).toContain('__ahL10nMsg("fixture", "t-5hhb7sf69eyhk", "Save draft", {})');
    expect(code).toContain(
      '__ahL10nMsg("fixture", "t-fmz1zb6rydqp1", "{$user} replied", { "user": user })',
    );
    expect(code).toContain(
      '.local $__n = {$count :number}\\n.match $__n\\none {{{$count} file}}\\n* {{{$count} files}}',
    );
    expect(code).not.toMatch(/\bt`|\btn\(/);
  });

  it('declares vars as MessageFormat 2 inputs and hashes the complete form', () => {
    const { literals } = run('const m = t({ vars: { gender } })`${user} is online`;');
    expect(literals[0].source).toBe('.input {$gender :string}\n{{{$user} is online}}');
    expect(literals[0].text).toBe('.input {$gender :string}\n{{{$user} is online}}');
  });

  it('l10n_ts_compile_errors (plugin cases)', () => {
    // An interpolation that is not a bare identifier, and its twin.
    expect(() => run('const m = t`${user.name} replied`;')).toThrow(/bare identifier/);
    expect(() => run('const name = user.name; const m = t`${name} replied`;')).not.toThrow();
    // An unknown option, and its twin.
    expect(() => run('const m = t({ context: "verb" })`Open`;')).toThrow(/unknown t\(…\) option/);
    expect(() => run('const m = t({ ctx: "verb" })`Open`;')).not.toThrow();
    // tn with text that is not a literal.
    expect(() => run('const m = tn(one, many, { count });')).toThrow(/string literal/);
    // Two literals forced to collide (every key masked to one value), and the
    // twin where the same literal appears twice.
    expect(() => run('const a = t`One`; const b = t`Two`;', new KeyRegistry(0n))).toThrow(
      L10nSourceError,
    );
    expect(() => run('const a = t`One`; const b = t`One`;', new KeyRegistry(0n))).not.toThrow();
  });

  it('stores a literal with an explicit id under that id (fleet-review-2, M1)', () => {
    const { code, literals } = run('const m = t({ id: "fixture-save-label" })`Save`;');
    // The catalog holds it as msgctxt "id:fixture-save-label", which compiles to this ID.
    expect(literals[0].id).toBe('fixture-save-label');
    expect(code).toContain('__ahL10nMsg("fixture", "fixture-save-label", "Save", {})');
  });

  it('keeps the value expression of a vars entry (fleet-review-2, M2)', () => {
    const { code } = run('const m = t({ vars: { gender: profile.gender } })`${user} is online`;');
    expect(code).toContain('"gender": profile.gender');
    expect(code).not.toContain('"gender": gender');
  });

  it('refuses what a source-text message cannot carry, each with a twin', () => {
    expect(() => run('const m = t`Use {braces}`;')).toThrow(/cannot contain/);
    expect(() => run('const m = t`Use braces`;')).not.toThrow();
    expect(() => run('const m = t`a back\\\\slash`;')).toThrow(/cannot contain/);
    expect(() => run('const m = t`.hidden files`;')).toThrow(/cannot start with/);
    expect(() => run('const m = t`Hidden files`;')).not.toThrow();
    expect(() => run('const m = t({ ctx: "id:x" })`Open`;')).toThrow(/cannot start with "id:"/);
    expect(() => run('const m = t("Save draft");')).toThrow(/template tag/);
    expect(() => run('const m = t`Save draft`;')).not.toThrow();
  });
});
