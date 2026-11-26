/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The committed fleet fixtures (specs/Fleet-Balance/fixtures) are the
 * exporter's output (stand-ins/fleet-fixtures.ts), so they cannot drift from
 * the simulation the WebUI's stories run: every file matches, none is extra,
 * the README names each one, and every balance snapshot has the
 * `fleet-balance-snapshot.v1` schema's required and allowed fields (the
 * schema's objects, checked by a small walker: no validator dependency). Run with `FLEET_FIXTURES_UPDATE=1` to rewrite
 * the files after changing the simulation or the exporter.
 */

import { mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

import { FIXTURE_POINTS, FIXTURE_SCENARIOS, fleetFixtures } from '../fleet-fixtures';

const SPECS = resolve(process.cwd(), '../../specs');
const ROOT = join(SPECS, 'Fleet-Balance/fixtures');
const fixtures = fleetFixtures();
const text = (body: unknown) => `${JSON.stringify(body, null, 2)}\n`;

if (process.env['FLEET_FIXTURES_UPDATE'] === '1') {
  for (const scenario of FIXTURE_SCENARIOS)
    rmSync(join(ROOT, scenario), { recursive: true, force: true });
  for (const [path, body] of fixtures) {
    mkdirSync(dirname(join(ROOT, path)), { recursive: true });
    writeFileSync(join(ROOT, path), text(body));
  }
}

const committed = FIXTURE_SCENARIOS.flatMap(scenario =>
  readdirSync(join(ROOT, scenario))
    .filter(name => name.endsWith('.json'))
    .map(name => `${scenario}/${name}`),
);

describe('the fleet fixtures', () => {
  it('are the exporter output, file for file', () => {
    expect(committed.sort()).toEqual([...fixtures.keys()].sort());
    for (const [path, body] of fixtures) {
      // Compared as JSON: a formatter may lay the committed files out differently.
      expect(JSON.parse(readFileSync(join(ROOT, path), 'utf8')), path).toEqual(body);
    }
  });

  it('are each named in the README', () => {
    const readme = readFileSync(join(ROOT, 'README.md'), 'utf8');
    const names = new Set(
      [...fixtures.keys()].map(p => p.split('/')[1]!.replace(/\.t\d\d\.json$/, '.tNN.json')),
    );
    for (const name of names) expect(readme, name).toContain(`\`${name}\``);
  });

  it('carry balance snapshots with the required and allowed fields of the schema', () => {
    type Schema = {
      type?: string;
      required?: string[];
      properties?: Record<string, Schema>;
      additionalProperties?: boolean | Schema;
      items?: Schema;
      $ref?: string;
    };
    const schema = JSON.parse(
      readFileSync(join(SPECS, 'Schemas/fleet-balance-snapshot.v1.schema.json'), 'utf8'),
    ) as Schema & { $defs: Record<string, Schema> };
    const deref = (s: Schema): Schema =>
      s.$ref ? deref(schema.$defs[s.$ref.replace('#/$defs/', '')]!) : s;
    const problems: string[] = [];
    const walk = (value: unknown, s0: Schema, at: string) => {
      const s = deref(s0);
      if (Array.isArray(value)) {
        if (s.items) value.forEach((v, i) => walk(v, s.items!, `${at}[${i}]`));
        return;
      }
      if (typeof value !== 'object' || value === null || !s.properties) return;
      const o = value as Record<string, unknown>;
      for (const key of s.required ?? []) if (!(key in o)) problems.push(`${at}.${key} missing`);
      for (const [key, v] of Object.entries(o)) {
        const p = s.properties[key];
        if (p) walk(v, p, `${at}.${key}`);
        else if (s.additionalProperties === false) problems.push(`${at}.${key} not allowed`);
      }
    };
    const snapshots = [...fixtures].filter(([p]) => p.includes('/fleet-balance.t'));
    // Every scenario but today's server, at each point.
    expect(snapshots.length).toBe((FIXTURE_SCENARIOS.length - 1) * FIXTURE_POINTS.length);
    for (const [path, body] of snapshots) walk(body, schema, path);
    expect(problems).toEqual([]);
  });
});
