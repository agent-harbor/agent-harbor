// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Deterministic seed+generator for a large protocol-packet corpus
 * ("generate-don't-store"). Given a seed and a count it prints a reproducible,
 * schema-valid stream of Plugin Protocol packets — so large deterministic
 * corpora never need to be committed to git.
 *
 *   node generate_corpus.mjs <seed> <count>
 *
 * The output is byte-for-byte reproducible from (seed, count): a mulberry32 PRNG
 * seeds every choice, and all timestamps derive from a fixed epoch plus the
 * packet index, so there is no wall-clock or ambient nondeterminism.
 */

function mulberry32(seed) {
  let a = seed >>> 0;
  return function () {
    a |= 0;
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const FIXED_EPOCH_MS = Date.parse('2026-07-17T10:00:00Z');
const SURFACES = ['web', 'tui'];

function packet(rand, index) {
  const pluginId = `plugin-${Math.floor(rand() * 1000)
    .toString()
    .padStart(4, '0')}`;
  const panelId = `p${Math.floor(rand() * 100)}`;
  const contributionId = `${pluginId}:${panelId}`;
  const surface = SURFACES[Math.floor(rand() * SURFACES.length)];
  const ts = new Date(FIXED_EPOCH_MS + index * 1000).toISOString();

  if (surface === 'web') {
    return {
      method: 'panel/web/frame',
      params: {
        contributionId,
        viewer: 'corpus',
        html: `<div class="c"><p>packet ${index} @ ${ts}</p></div>`,
        morph: 'outer',
      },
    };
  }
  const ESC = String.fromCharCode(27);
  return {
    method: 'panel/tui/frame',
    params: {
      contributionId,
      viewer: 'corpus',
      ansi: `${ESC}[1mpacket ${index}${ESC}[0m`,
    },
  };
}

const seed = Number.parseInt(process.argv[2] ?? '1', 10);
const count = Number.parseInt(process.argv[3] ?? '100', 10);
const rand = mulberry32(seed);
for (let i = 0; i < count; i++) {
  process.stdout.write(`${JSON.stringify(packet(rand, i))}\n`);
}
