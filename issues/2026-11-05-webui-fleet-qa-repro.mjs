// Read-only Playwright probe of a fleet hub's WebUI. Exits non-zero while any
// of the QA findings of 2026-11-05 still reproduces. Never types into a
// session, never issues a non-GET request to the API, never prints a secret.
//
//   HUB=http://macbook-2012.local:39030 APIKEY_FILE=~/.config/agent-harbor/keys/macbook-2012.apikey \
//   CHROME=$(command -v chromium) node 2026-11-05-webui-fleet-qa-repro.mjs
//
// Needs `playwright` resolvable from the cwd (npm i playwright@1.59.1) and a
// Chromium it can launch (on NixOS: nixpkgs#chromium; Playwright's download
// is a generic-Linux binary and does not start there).
import { chromium } from 'playwright';
import fs from 'node:fs';

const HUB = process.env.HUB ?? 'http://macbook-2012.local:39030';
const keyFile = (
  process.env.APIKEY_FILE ?? '~/.config/agent-harbor/keys/macbook-2012.apikey'
).replace(/^~/, process.env.HOME);
const H = { Authorization: `ApiKey ${fs.readFileSync(keyFile, 'utf8').trim()}` };
const failures = [];
const check = (id, ok, detail) => {
  console.log(`${ok ? 'ok  ' : 'FAIL'} ${id}: ${detail}`);
  if (!ok) failures.push(id);
};
const json = async path => (await fetch(HUB + path, { headers: H })).json();

const browser = await chromium.launch({
  executablePath: process.env.CHROME,
  args: ['--no-sandbox'],
});
const ctx = await browser.newContext({
  viewport: { width: 1440, height: 900 },
  extraHTTPHeaders: H,
});
await ctx.route('**/api/**', r =>
  ['GET', 'HEAD'].includes(r.request().method()) ? r.continue() : r.abort(),
);
const page = await ctx.newPage();
const bad = [];
page.on('response', r => {
  if (r.status() >= 400) bad.push(`${r.status()} ${new URL(r.url()).pathname}`);
});

// F1: the dashboard lists the hub's sessions, not just hub-created tasks.
const sessions = await json('/api/v1/sessions?limit=50&status=running');
await page.goto(HUB + '/', { waitUntil: 'networkidle' });
await page.waitForTimeout(3000);
const dash = await page.innerText('body');
const sid = sessions.items?.[0]?.id ?? '';
check(
  'F1-dashboard-lists-sessions',
  sid !== '' && (await page.locator(`a[href*="${sid}"]`).count()) > 0,
  `${sessions.total ?? '?'} sessions on the API, running session ${sid.slice(0, 8)} linked from the dashboard: ${(await page.locator(`a[href*="${sid}"]`).count()) > 0}`,
);

// F5/F6: untouched New Task form shows no validation errors.
check(
  'F6-no-premature-validation',
  !/Prompt is required|Select at least one model/.test(dash),
  'validation messages on an untouched form',
);

// F5: no 4xx from an idle dashboard.
check('F5-no-4xx-on-dashboard', bad.length === 0, bad.join(', ') || 'none');

// F7: header executor count matches `ah executor list` usable count (pass EXECUTORS_USABLE=12).
const m = dash.match(/(\d+)\/(\d+) executors/);
if (process.env.EXECUTORS_USABLE)
  check(
    'F7-executor-count',
    m && Number(m[1]) === Number(process.env.EXECUTORS_USABLE),
    `header ${m?.[0]}`,
  );

// F4: a running direct session's details page mounts a terminal.
if (sid) {
  await page.goto(`${HUB}/tasks/${sid}`, { waitUntil: 'domcontentloaded' });
  const t0 = Date.now();
  const mounted = await page.waitForSelector('.xterm', { timeout: 40000 }).then(
    () => true,
    () => false,
  );
  const ms = Date.now() - t0;
  check(
    'F4-terminal-mounts-within-5s',
    mounted && ms < 5000,
    `terminal ${mounted ? 'mounted after ' + ms + ' ms' : 'never mounted'}`,
  );
}
await browser.close();
if (failures.length) {
  console.log(`\n${failures.length} finding(s) still reproduce`);
  process.exit(1);
}
