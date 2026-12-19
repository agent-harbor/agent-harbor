// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// Usage (from the repository root):
//   node crates/ah-cloud-sessions/tests/fixtures/fit/gen-fit-mjs-verdicts.mjs \
//     "$PWD/js-libs/plugin-host/plugins/cloud-fit-monitor" <baseline.json> > <verdicts.json>
//
// Computes fit.mjs verdicts for a baseline document, as the parity fixture
// of ah-cloud-sessions' Rust port.
const [, , pluginDir, baselinePath] = process.argv;
const fs = await import('node:fs');
const { recordsFromBaseline } = await import(pluginDir + '/records.mjs');
const { fitAll, DEFAULT_TIERS } = await import(pluginDir + '/fit.mjs');
const doc = JSON.parse(fs.readFileSync(baselinePath, 'utf8'));
const { records } = recordsFromBaseline(doc, Date.parse('2026-12-17T00:00:00Z'));
const out = [];
for (const r of records) {
  for (const f of fitAll(r.figures, r.status ?? {}, DEFAULT_TIERS)) {
    out.push({
      repo: r.repo,
      scope: r.scope ?? '',
      tier: f.tier,
      verdict: f.verdict,
      diskNeed: f.disk.need,
      diskLowerBound: f.disk.lowerBound,
      memoryNeed: f.memory.need,
    });
  }
}
process.stdout.write(JSON.stringify(out, null, 1) + '\n');
