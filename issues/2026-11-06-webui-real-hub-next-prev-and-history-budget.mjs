// Read-only repro for the two 2026-11-06 issues on a hub with REST authentication:
//   2026-11-06-webui-next-prev-alternates-between-two-sessions.org
//   2026-11-06-webui-navigation-exhausts-the-history-read-budget.org
// Usage: AH_HUB=http://host:port AH_API_KEY_FILE=<file holding the key> node <this file>
// Needs playwright and CHROME (a Chromium binary). It only issues GETs and drops every
// WebSocket send, so it types nothing into a real terminal. It exits 1 if either check fails.
import { chromium } from 'playwright';
import fs from 'node:fs';

const B = process.env.AH_HUB;
const key = fs.readFileSync(process.env.AH_API_KEY_FILE, 'utf8').trim();
const AH = { Authorization: `ApiKey ${key}` };
const first = (await (await fetch(`${B}/api/v1/sessions?status=running`, { headers: AH })).json())
  .items[0].id;

const b = await chromium.launch({ executablePath: process.env.CHROME, args: ['--no-sandbox'] });
const ctx = await b.newContext({ viewport: { width: 1600, height: 1000 }, extraHTTPHeaders: AH });
await ctx.route('**/api/**', r =>
  ['GET', 'HEAD'].includes(r.request().method()) ? r.continue() : r.abort(),
);
await ctx.addInitScript(() => {
  WebSocket.prototype.send = function () {};
});
const p = await ctx.newPage();
let budget429 = 0;
p.on('response', r => {
  if (r.status() === 429 && r.url().includes('/chat-history/')) budget429++;
});
await p.goto(`${B}/tasks/${first}`, { waitUntil: 'domcontentloaded' });
await p.waitForTimeout(4000);

const pos = () => p.evaluate(() => (document.body.innerText.match(/(\d+) of (\d+)/) || ['-'])[0]);
const seen = new Set();
for (let i = 0; i < 6; i++) {
  await p.getByRole('button', { name: /Next/ }).first().click();
  await p.waitForTimeout(2500);
  seen.add(await pos());
}
console.log('positions seen after 6 x Next:', [...seen].join(' | '));
console.log('chat-history 429 responses during the run:', budget429);
const sidebar = await p.evaluate(() => document.body.innerText.includes('Too many requests'));
console.log('sidebar says "Too many requests":', sidebar);
await b.close();
let fail = 0;
if (seen.size < 4) {
  console.log('FAIL: Next did not walk the queue');
  fail = 1;
}
if (budget429 > 0) {
  console.log('FAIL: navigation hit the history read budget');
  fail = 1;
}
process.exit(fail);
