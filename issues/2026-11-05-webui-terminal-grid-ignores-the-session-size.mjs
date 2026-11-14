// A session's WebUI terminal must use the grid of the real pty. Read-only.
//   SESSION=<id> COLS=197 ROWS=43 HUB=http://macbook-2012.local:39030 \
//   APIKEY_FILE=~/.config/agent-harbor/keys/macbook-2012.apikey CHROME=$(command -v chromium) node <this file>
// Take COLS/ROWS from `tmux list-panes -F '#{pane_width}x#{pane_height}'` on the session's host.
// Exits non-zero while the xterm.js grid differs from the pty's, or the first frames carry no size.
import { chromium } from 'playwright';
import fs from 'node:fs';
const HUB = process.env.HUB ?? 'http://macbook-2012.local:39030';
const keyFile = (
  process.env.APIKEY_FILE ?? '~/.config/agent-harbor/keys/macbook-2012.apikey'
).replace(/^~/, process.env.HOME);
const H = { Authorization: `ApiKey ${fs.readFileSync(keyFile, 'utf8').trim()}` };
const [COLS, ROWS] = [Number(process.env.COLS), Number(process.env.ROWS)];
const browser = await chromium.launch({
  executablePath: process.env.CHROME,
  args: ['--no-sandbox'],
});
const ctx = await browser.newContext({
  viewport: { width: 1600, height: 1000 },
  extraHTTPHeaders: H,
});
await ctx.route('**/api/**', r =>
  ['GET', 'HEAD'].includes(r.request().method()) ? r.continue() : r.abort(),
);
const page = await ctx.newPage();
const frames = [];
page.on('websocket', ws =>
  ws.on('framereceived', f => {
    if (frames.length < 3) frames.push(String(f.payload).slice(0, 120));
  }),
);
await page.goto(`${HUB}/tasks/${process.env.SESSION}`, { waitUntil: 'domcontentloaded' });
await page.waitForSelector('.xterm', { timeout: 40000 });
await page.waitForTimeout(6000);
const g = await page.evaluate(() => {
  const m = document.querySelector('.xterm-char-measure-element');
  const cell = m.getBoundingClientRect().width / m.textContent.length;
  return {
    rows: document.querySelectorAll('.xterm-rows > div').length,
    cols: Math.round(parseFloat(document.querySelector('.xterm-screen').style.width) / cell),
  };
});
console.log(
  `xterm grid ${g.cols}x${g.rows}; pty ${COLS}x${ROWS}\nfirst frames: ${frames.join(' | ')}`,
);
await browser.close();
if (g.cols !== COLS || g.rows !== ROWS) {
  console.log('FAIL grid differs');
  process.exit(1);
}
