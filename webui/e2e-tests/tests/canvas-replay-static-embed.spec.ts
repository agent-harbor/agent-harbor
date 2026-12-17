/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * End-to-end verification `e2e_static_embed_zero_backend_range_loading`
 * (`ICSR-AREQ9`, `ICSR-AREQ10`):
 *   Serves the built zero-backend static embed (`webui/canvas-replay/dist/static`)
 *   and a 250-session `.ahrc` bundle (from `ah-canvas-synth`) over a plain static
 *   HTTP file server with zero Agent Harbor API backend, verifying:
 *     1. HTTP `Range` (`206 Partial Content`) lazy hydration (never full download).
 *     2. First meaningful paint `< 1500 ms` on a 250-session `.ahrc` bundle.
 *     3. Clean timeline scrubbing across 250 sessions.
 *     4. Provenance Inspector metadata + exact decoded terminal text copy.
 *     5. Bidirectional URL-hash deep-link state restore (`#t=&session=&layout=&zoom=&x=&y=`).
 */

import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, openSync, readSync, closeSync, statSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import { tmpdir } from 'node:os';
import { extname, join, normalize, resolve } from 'node:path';

import { expect, test } from '@playwright/test';

const REPO_ROOT = resolve(__dirname, '../../..');
const CANVAS_REPLAY_DIR = resolve(REPO_ROOT, 'webui/canvas-replay');
const STATIC_DIST_DIR = resolve(CANVAS_REPLAY_DIR, 'dist/static');

interface RecordedRequest {
  method: string;
  url: string;
  range: string | null;
  status: number;
  bytesSent: number;
}

const MIME_TYPES: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.mjs': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.map': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.ahrc': 'application/octet-stream',
  '.ahcf': 'application/octet-stream',
  '.bin': 'application/octet-stream',
};

function ensureStaticBuild(): void {
  if (!existsSync(join(STATIC_DIST_DIR, 'index.html'))) {
    execFileSync('yarn', ['build:static'], {
      cwd: CANVAS_REPLAY_DIR,
      stdio: 'inherit',
    });
  }
  if (!existsSync(join(STATIC_DIST_DIR, 'index.html'))) {
    throw new Error(`Expected static embed output at ${STATIC_DIST_DIR}/index.html`);
  }
}

function ensure250SessionAhrcBundle(): string {
  const override = process.env['AH_CANVAS_SYNTH_250_AHRC'];
  if (override && existsSync(override)) {
    return override;
  }

  const outDir = join(tmpdir(), 'ah-icsr-m5-e2e');
  mkdirSync(outDir, { recursive: true });
  const bundlePath = join(outDir, 'fleet-250-gzip.ahrc');
  if (existsSync(bundlePath) && statSync(bundlePath).size > 4096) {
    return bundlePath;
  }

  // Prefer already-built binary if present, otherwise build/run via cargo.
  const releaseBin = join(REPO_ROOT, 'target/release/ah-canvas-synth');
  const debugBin = join(REPO_ROOT, 'target/debug/ah-canvas-synth');
  const args = [
    '--sessions',
    '250',
    '--mode',
    'ahrc',
    '--compression',
    'gzip',
    '--out',
    bundlePath,
  ];

  if (existsSync(releaseBin)) {
    execFileSync(releaseBin, args, { cwd: REPO_ROOT, stdio: 'inherit' });
  } else if (existsSync(debugBin)) {
    execFileSync(debugBin, args, { cwd: REPO_ROOT, stdio: 'inherit' });
  } else {
    execFileSync(
      'cargo',
      ['run', '--release', '-p', 'ah-canvas-replay', '--bin', 'ah-canvas-synth', '--', ...args],
      { cwd: REPO_ROOT, stdio: 'inherit' },
    );
  }

  return bundlePath;
}

function serveStaticFile(
  filePath: string,
  req: IncomingMessage,
  res: ServerResponse,
  log: RecordedRequest[],
): void {
  if (!existsSync(filePath)) {
    res.writeHead(404);
    res.end('Not Found');
    log.push({
      method: req.method ?? 'GET',
      url: req.url ?? '/',
      range: req.headers.range ?? null,
      status: 404,
      bytesSent: 0,
    });
    return;
  }

  const stat = statSync(filePath);
  const totalSize = stat.size;
  const contentType = MIME_TYPES[extname(filePath).toLowerCase()] ?? 'application/octet-stream';
  const rangeHeader = req.headers.range;

  if (rangeHeader) {
    const match = /^bytes=(\d*)-(\d*)$/.exec(rangeHeader.trim());
    if (!match) {
      res.writeHead(416, { 'Content-Range': `bytes */${totalSize}` });
      res.end();
      log.push({
        method: req.method ?? 'GET',
        url: req.url ?? '/',
        range: rangeHeader,
        status: 416,
        bytesSent: 0,
      });
      return;
    }

    const start = match[1] ? Number(match[1]) : Math.max(0, totalSize - Number(match[2] || '0'));
    const end = match[2] ? Math.min(totalSize - 1, Number(match[2])) : totalSize - 1;
    if (start > end || start >= totalSize) {
      res.writeHead(416, { 'Content-Range': `bytes */${totalSize}` });
      res.end();
      log.push({
        method: req.method ?? 'GET',
        url: req.url ?? '/',
        range: rangeHeader,
        status: 416,
        bytesSent: 0,
      });
      return;
    }

    const len = end - start + 1;
    const buf = Buffer.allocUnsafe(len);
    const fd = openSync(filePath, 'r');
    try {
      readSync(fd, buf, 0, len, start);
    } finally {
      closeSync(fd);
    }

    res.writeHead(206, {
      'Content-Type': contentType,
      'Accept-Ranges': 'bytes',
      'Content-Range': `bytes ${start}-${end}/${totalSize}`,
      'Content-Length': String(len),
      'Cache-Control': 'public, max-age=31536000, immutable',
    });
    res.end(buf);
    log.push({
      method: req.method ?? 'GET',
      url: req.url ?? '/',
      range: rangeHeader,
      status: 206,
      bytesSent: len,
    });
    return;
  }

  const buf = Buffer.allocUnsafe(totalSize);
  const fd = openSync(filePath, 'r');
  try {
    readSync(fd, buf, 0, totalSize, 0);
  } finally {
    closeSync(fd);
  }
  res.writeHead(200, {
    'Content-Type': contentType,
    'Accept-Ranges': 'bytes',
    'Content-Length': String(totalSize),
  });
  res.end(buf);
  log.push({
    method: req.method ?? 'GET',
    url: req.url ?? '/',
    range: null,
    status: 200,
    bytesSent: totalSize,
  });
}

test.describe('ICSR M5 Static Zero-Backend Embed', () => {
  let server: Server;
  let baseUrl = '';
  let ahrcPath = '';
  let ahrcTotalBytes = 0;
  const requests: RecordedRequest[] = [];

  test.beforeAll(async () => {
    ensureStaticBuild();
    ahrcPath = ensure250SessionAhrcBundle();
    ahrcTotalBytes = statSync(ahrcPath).size;

    server = createServer((req, res) => {
      const parsed = new URL(req.url ?? '/', 'http://127.0.0.1');
      if (parsed.pathname === '/bundles/fleet-250.ahrc') {
        serveStaticFile(ahrcPath, req, res, requests);
        return;
      }

      const rel = parsed.pathname === '/' ? 'index.html' : parsed.pathname.replace(/^\/+/, '');
      const normalized = normalize(rel);
      if (normalized.startsWith('..')) {
        res.writeHead(400);
        res.end('Bad Request');
        return;
      }
      const target = join(STATIC_DIST_DIR, normalized);
      serveStaticFile(target, req, res, requests);
    });

    await new Promise<void>(resolveListen => {
      server.listen(0, '127.0.0.1', () => resolveListen());
    });
    const addr = server.address();
    if (!addr || typeof addr === 'string') {
      throw new Error('Failed to bind static test HTTP server');
    }
    baseUrl = `http://127.0.0.1:${addr.port}`;
  });

  test.afterAll(async () => {
    if (server) {
      await new Promise<void>(resolveClose => server.close(() => resolveClose()));
    }
  });

  test('e2e_static_embed_zero_backend_range_loading', async ({ page }) => {
    requests.length = 0;
    const pageErrors: string[] = [];
    page.on('pageerror', err => pageErrors.push(err.message));

    // Stub clipboard cleanly so headless Chromium records copied VT text deterministically.
    await page.addInitScript(() => {
      let lastCopied = '';
      (window as unknown as { __LAST_COPIED_TEXT__?: () => string }).__LAST_COPIED_TEXT__ = () =>
        lastCopied;
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: {
          writeText: async (text: string) => {
            lastCopied = text;
          },
          readText: async () => lastCopied,
        },
      });
    });

    const navStart = performance.now();
    await page.goto(`${baseUrl}/?ahrc=/bundles/fleet-250.ahrc`, { waitUntil: 'domcontentloaded' });

    const root = page.getByTestId('ah-canvas-replay-root');
    await expect(root).toHaveAttribute('data-replay-ready', 'true', { timeout: 15000 });
    const wallFirstPaintMs = performance.now() - navStart;
    const playerFirstPaintMs = Number(await root.getAttribute('data-first-paint-ms'));
    const navFirstPaintMs = Number(await root.getAttribute('data-nav-first-paint-ms'));

    console.log(
      `[ICSR M5] 250-session .ahrc (${(ahrcTotalBytes / 1024 / 1024).toFixed(2)} MiB) first paint: ` +
        `player=${playerFirstPaintMs.toFixed(0)}ms, nav=${navFirstPaintMs.toFixed(0)}ms, ` +
        `wall=${wallFirstPaintMs.toFixed(0)}ms`,
    );

    // 1. Assert first meaningful paint < 1500 ms (ICSR-AREQ9) and zero API backend requests.
    expect(playerFirstPaintMs).toBeLessThan(1500);
    expect(requests.some(r => r.url.startsWith('/api/'))).toBe(false);

    // 2. Verify HTTP Range (206 Partial Content) hydration and lazy loading (no full download).
    const ahrcRequests = requests.filter(r => r.url === '/bundles/fleet-250.ahrc');
    expect(ahrcRequests.length).toBeGreaterThanOrEqual(3);
    expect(ahrcRequests[0]!.range).toBe('bytes=0-23');
    for (const r of ahrcRequests) {
      expect(r.status).toBe(206);
    }
    const initialAhrcBytes = ahrcRequests.reduce((sum, r) => sum + r.bytesSent, 0);
    expect(initialAhrcBytes).toBeLessThan(ahrcTotalBytes);

    // Verify 250 sessions hydrated in the fleet HUD.
    await expect(page.getByTestId('ah-fleet-hud')).toContainText('/250');

    // 3. Scrub cleanly across the timeline scrubber.
    const track = page.getByTestId('ah-scrubber-track');
    await expect(track).toBeVisible();
    const initialNow = Number(await track.getAttribute('aria-valuenow'));
    const box = await track.boundingBox();
    expect(box).not.toBeNull();
    await page.mouse.click(box!.x + box!.width * 0.35, box!.y + box!.height / 2);

    await expect
      .poll(async () => Number(await track.getAttribute('aria-valuenow')))
      .toBeGreaterThan(initialNow);

    // 4. Open Provenance Inspector on an active session & copy real decoded terminal text.
    const targetSessionId = await page.evaluate(() => {
      const api = (
        window as unknown as {
          __AH_CANVAS_REPLAY__?: {
            getManifest(): {
              sessions: Array<{ session_id: string; started_at_ms: number; ended_at_ms: number }>;
            } | null;
            selectSession(id: string, openDrawer?: boolean): void;
          };
        }
      ).__AH_CANVAS_REPLAY__;
      const manifest = api?.getManifest();
      if (!api || !manifest || manifest.sessions.length === 0) return null;
      const sess = manifest.sessions[0]!;
      api.selectSession(sess.session_id, true);
      return sess.session_id;
    });
    expect(targetSessionId).toBeTruthy();

    await expect(page.getByTestId('ah-provenance-drawer')).toBeVisible();
    await expect(page.getByTestId('ah-provenance-session-id')).toHaveText(targetSessionId!);

    const preview = page.getByTestId('ah-provenance-terminal-preview');
    await expect
      .poll(async () => (await preview.textContent())?.trim() ?? '', { timeout: 5000 })
      .not.toContain('(No Close-LOD VT frame loaded');

    const expectedTerminalText = (await preview.textContent()) ?? '';
    expect(expectedTerminalText.trim().length).toBeGreaterThan(0);

    await page.getByTestId('ah-copy-terminal-text').click();
    const copied = await page.evaluate(() =>
      (window as unknown as { __LAST_COPIED_TEXT__?: () => string }).__LAST_COPIED_TEXT__?.(),
    );
    expect(copied).toBe(expectedTerminalText);

    // 5. Bidirectional URL-hash deep-link restore on fresh navigation.
    const deepHash = `#t=15000&session=${encodeURIComponent(
      targetSessionId!,
    )}&layout=host_grid&zoom=1.25&x=120&y=80`;
    await page.goto(`${baseUrl}/?ahrc=/bundles/fleet-250.ahrc${deepHash}`, {
      waitUntil: 'domcontentloaded',
    });
    await expect(page.getByTestId('ah-canvas-replay-root')).toHaveAttribute(
      'data-replay-ready',
      'true',
      { timeout: 10000 },
    );

    const restored = await page.evaluate(() =>
      (
        window as unknown as {
          __AH_CANVAS_REPLAY__?: {
            getState(): {
              t?: number;
              session?: string;
              layout?: string;
              zoom?: number;
              x?: number;
              y?: number;
            };
          };
        }
      ).__AH_CANVAS_REPLAY__?.getState(),
    );
    expect(restored).toBeDefined();
    expect(restored?.layout).toBe('host_grid');
    expect(restored?.session).toBe(targetSessionId);
    expect(restored?.t).toBeGreaterThanOrEqual(14500);
    expect(restored?.t).toBeLessThanOrEqual(15500);
    expect(restored?.zoom).toBeCloseTo(1.25, 2);
    expect(restored?.x).toBeCloseTo(120, 0);
    expect(restored?.y).toBeCloseTo(80, 0);
    await expect(page.getByTestId('ah-provenance-drawer')).toBeVisible();
    await expect(page.getByTestId('ah-provenance-session-id')).toHaveText(targetSessionId!);

    expect(pageErrors).toEqual([]);
  });
});
