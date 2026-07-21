// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Generator for the `github-actions` recorded-response fixture. The runs/jobs/
// artifact-list responses are plain JSON, but the artifact DOWNLOAD is a real ZIP
// (as GitHub Actions serves it), so this script builds genuine deflate zips
// containing `.ah/metrics/*.jsonl` and embeds them base64 into the recordings.
//
// Re-run after editing the metrics content:
//   node tests/fixtures/plugins-live-x9c/tools/make-ci-fixture.mjs

import { deflateRawSync } from 'node:zlib';
import { writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

function crc32(buf) {
  let crc = ~0;
  for (let i = 0; i < buf.length; i++) {
    crc ^= buf[i];
    for (let j = 0; j < 8; j++) crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1));
  }
  return ~crc >>> 0;
}

/** Build a minimal but valid deflate ZIP from `{ path: string }` entries. */
function makeZip(entries) {
  const locals = [];
  const centrals = [];
  let offset = 0;
  for (const [name, text] of Object.entries(entries)) {
    const nameBuf = Buffer.from(name, 'utf8');
    const raw = Buffer.from(text, 'utf8');
    const comp = deflateRawSync(raw);
    const crc = crc32(raw);

    const lfh = Buffer.alloc(30);
    lfh.writeUInt32LE(0x04034b50, 0);
    lfh.writeUInt16LE(20, 4);
    lfh.writeUInt16LE(0, 6);
    lfh.writeUInt16LE(8, 8); // deflate
    lfh.writeUInt16LE(0, 10);
    lfh.writeUInt16LE(0, 12);
    lfh.writeUInt32LE(crc, 14);
    lfh.writeUInt32LE(comp.length, 18);
    lfh.writeUInt32LE(raw.length, 22);
    lfh.writeUInt16LE(nameBuf.length, 26);
    lfh.writeUInt16LE(0, 28);
    locals.push(lfh, nameBuf, comp);

    const cdh = Buffer.alloc(46);
    cdh.writeUInt32LE(0x02014b50, 0);
    cdh.writeUInt16LE(20, 4);
    cdh.writeUInt16LE(20, 6);
    cdh.writeUInt16LE(0, 8);
    cdh.writeUInt16LE(8, 10);
    cdh.writeUInt16LE(0, 12);
    cdh.writeUInt16LE(0, 14);
    cdh.writeUInt32LE(crc, 16);
    cdh.writeUInt32LE(comp.length, 20);
    cdh.writeUInt32LE(raw.length, 24);
    cdh.writeUInt16LE(nameBuf.length, 28);
    cdh.writeUInt32LE(offset, 42);
    centrals.push(cdh, nameBuf);

    offset += lfh.length + nameBuf.length + comp.length;
  }
  const localPart = Buffer.concat(locals);
  const centralPart = Buffer.concat(centrals);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(Object.keys(entries).length, 8);
  eocd.writeUInt16LE(Object.keys(entries).length, 10);
  eocd.writeUInt32LE(centralPart.length, 12);
  eocd.writeUInt32LE(localPart.length, 16);
  return Buffer.concat([localPart, centralPart, eocd]);
}

const API = 'https://api.github.com';
const REPO = 'acme/core';

const coverageJsonl =
  '{"metric":"coverage.line","value":87.4,"unit":"percent","file":"src/router.rs","labels":{"project":"core"},"ts":"2026-07-11T16:05:00Z"}\n' +
  '{"metric":"coverage.line","value":88.1,"unit":"percent","file":"src/router.rs","labels":{"project":"core"},"ts":"2026-07-12T16:05:00Z"}\n';
const bundleJsonl =
  '{"metric":"bundle.bytes","value":148213,"unit":"bytes","file":"webui/app/dist/index.js","labels":{"project":"webui"},"ts":"2026-07-12T13:05:00Z"}\n';

const coverageZip = makeZip({ '.ah/metrics/coverage.jsonl': coverageJsonl }).toString('base64');
const bundleZip = makeZip({ '.ah/metrics/bundle.jsonl': bundleJsonl }).toString('base64');

const run = (id, name, sha, conclusion, started, updated) => ({
  id,
  name,
  display_title: name,
  html_url: `https://github.com/${REPO}/actions/runs/${id}`,
  head_sha: sha,
  head_branch: 'main',
  status: 'completed',
  conclusion,
  run_started_at: started,
  updated_at: updated,
  path: `.github/workflows/${name.toLowerCase()}.yml`,
});

const jobsBody = jobs => ({ total_count: jobs.length, jobs });

const recordings = [
  {
    method: 'GET',
    url: `${API}/repos/${REPO}/actions/runs?per_page=100`,
    status: 200,
    headers: { 'content-type': 'application/json' },
    body: {
      total_count: 3,
      workflow_runs: [
        run(502, 'WebUI', 'c0ffee3', 'success', '2026-07-12T13:00:00Z', '2026-07-12T13:01:30Z'),
        run(501, 'CI', 'c0ffee2', 'failure', '2026-07-11T16:00:00Z', '2026-07-11T16:07:00Z'),
        run(500, 'CI', 'c0ffee1', 'success', '2026-07-10T13:00:00Z', '2026-07-10T13:06:00Z'),
      ],
    },
  },
  {
    method: 'GET',
    url: `${API}/repos/${REPO}/actions/runs/500/jobs?per_page=100`,
    status: 200,
    headers: { 'content-type': 'application/json' },
    body: jobsBody([
      {
        id: 8000,
        run_id: 500,
        name: 'build',
        status: 'completed',
        conclusion: 'success',
        started_at: '2026-07-10T13:00:00Z',
        completed_at: '2026-07-10T13:02:00Z',
      },
    ]),
  },
  {
    method: 'GET',
    url: `${API}/repos/${REPO}/actions/runs/501/jobs?per_page=100`,
    status: 200,
    headers: { 'content-type': 'application/json' },
    body: jobsBody([
      {
        id: 8010,
        run_id: 501,
        name: 'build',
        status: 'completed',
        conclusion: 'success',
        started_at: '2026-07-11T16:00:00Z',
        completed_at: '2026-07-11T16:02:00Z',
      },
      {
        id: 8011,
        run_id: 501,
        name: 'test',
        status: 'completed',
        conclusion: 'failure',
        started_at: '2026-07-11T16:02:00Z',
        completed_at: '2026-07-11T16:07:00Z',
      },
    ]),
  },
  {
    method: 'GET',
    url: `${API}/repos/${REPO}/actions/runs/502/jobs?per_page=100`,
    status: 200,
    headers: { 'content-type': 'application/json' },
    body: jobsBody([
      {
        id: 8020,
        run_id: 502,
        name: 'bundle',
        status: 'completed',
        conclusion: 'success',
        started_at: '2026-07-12T13:00:00Z',
        completed_at: '2026-07-12T13:01:30Z',
      },
    ]),
  },
  {
    method: 'GET',
    url: `${API}/repos/${REPO}/actions/runs/500/artifacts?per_page=100`,
    status: 200,
    headers: { 'content-type': 'application/json' },
    body: { total_count: 0, artifacts: [] },
  },
  {
    method: 'GET',
    url: `${API}/repos/${REPO}/actions/runs/501/artifacts?per_page=100`,
    status: 200,
    headers: { 'content-type': 'application/json' },
    body: {
      total_count: 1,
      artifacts: [
        {
          id: 7001,
          name: 'ah-metrics',
          archive_download_url: `${API}/repos/${REPO}/actions/artifacts/7001/zip`,
        },
      ],
    },
  },
  {
    method: 'GET',
    url: `${API}/repos/${REPO}/actions/runs/502/artifacts?per_page=100`,
    status: 200,
    headers: { 'content-type': 'application/json' },
    body: {
      total_count: 1,
      artifacts: [
        {
          id: 7002,
          name: 'ah-metrics',
          archive_download_url: `${API}/repos/${REPO}/actions/artifacts/7002/zip`,
        },
      ],
    },
  },
  {
    method: 'GET',
    url: `${API}/repos/${REPO}/actions/artifacts/7001/zip`,
    status: 200,
    headers: { 'content-type': 'application/zip' },
    bodyBase64: coverageZip,
  },
  {
    method: 'GET',
    url: `${API}/repos/${REPO}/actions/artifacts/7002/zip`,
    status: 200,
    headers: { 'content-type': 'application/zip' },
    bodyBase64: bundleZip,
  },
];

const out = fileURLToPath(new URL('../recordings/github-actions.json', import.meta.url));
writeFileSync(out, JSON.stringify(recordings, null, 2) + '\n');
console.log(`wrote ${out}`);
