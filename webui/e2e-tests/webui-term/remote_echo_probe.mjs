/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Client half of the network leg of R26 (issues/2026-11-05-webui-terminal-
 * keystroke-to-echo-latency.org). Run on a different machine from the hub that
 * `TERMINAL_LATENCY_REMOTE_HOLD=<file> AH_BENCH_REST_HOST=0.0.0.0 ... test
 * bench_webui_terminal_latency.spec.ts -g hub` keeps up. It types into the
 * stand-in echo agent of that isolated hub only, never into a real session.
 *
 * Needs Node 22 (global WebSocket). Usage:
 *   AH_PROBE_API_KEY=<key> node remote_echo_probe.mjs <host:port> <sessionId> [probes] [spacingMs]
 *
 * RAWT is send → first echo frame (`k<n>`), the network round trip plus the
 * server path (about 1 ms on loopback). RAWB is the gap between that frame and
 * the agent's second write, made 1 ms later: about 1 ms unless the hub's
 * socket delays the second small write (Nagle's algorithm waiting for the
 * client's delayed ACK, tens of milliseconds).
 */
const [hostPort, sessionId, probesArg, spacingArg] = process.argv.slice(2);
const key = process.env.AH_PROBE_API_KEY;
if (!hostPort || !sessionId || !key) {
  console.error(
    'usage: AH_PROBE_API_KEY=… node remote_echo_probe.mjs <host:port> <sessionId> [probes] [spacingMs]',
  );
  process.exit(2);
}
const PROBES = Number(probesArg ?? 200);
const SPACING = Number(spacingArg ?? 120);
const socket = new WebSocket(`ws://${hostPort}/api/v1/sessions/${sessionId}/terminal?mode=rw`, {
  headers: { Authorization: `ApiKey ${key}` },
});
const first = new Map();
const second = new Map();
let baseline;
socket.addEventListener('message', event => {
  const now = performance.now();
  let frame;
  try {
    frame = JSON.parse(String(event.data));
  } catch {
    return;
  }
  if (frame.type !== 'pty') return;
  const text = Buffer.from(frame.data, 'base64').toString('latin1');
  const k = /k(\d+)/.exec(text);
  const m = /m(\d+)/.exec(text);
  if (k && !first.has(Number(k[1]))) first.set(Number(k[1]), now);
  if (m && !second.has(Number(m[1]))) second.set(Number(m[1]), now);
});
await new Promise((resolve, reject) => {
  socket.addEventListener('open', resolve, { once: true });
  socket.addEventListener('error', () => reject(new Error('socket error')), { once: true });
});
const sleep = ms => new Promise(r => setTimeout(r, ms));
await sleep(1500);
// One warm-up byte tells us the agent's current counter; probe i echoes as base+i.
socket.send(JSON.stringify({ type: 'input', data: 'w' }));
await sleep(1000);
baseline = Math.max(...first.keys());
const sends = [];
for (let i = 1; i <= PROBES; i++) {
  sends.push(performance.now());
  socket.send(JSON.stringify({ type: 'input', data: 'r' }));
  await sleep(SPACING);
}
await sleep(1500);
socket.close();
const rawt = [];
const rawb = [];
for (let i = 1; i <= PROBES; i++) {
  const a = first.get(baseline + i);
  if (a === undefined) continue;
  rawt.push(a - sends[i - 1]);
  const b = second.get(baseline + i);
  if (b !== undefined) rawb.push(b - a);
}
const q = (v, p) => {
  const s = [...v].sort((x, y) => x - y);
  return s.length ? Number(s[Math.min(s.length - 1, Math.floor(p * s.length))].toFixed(2)) : NaN;
};
const row = v => ({ p50: q(v, 0.5), p95: q(v, 0.95), max: q(v, 1), n: v.length });
console.log(JSON.stringify({ host: hostPort, RAWT: row(rawt), RAWB: row(rawb) }));
