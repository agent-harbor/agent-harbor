/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Keystroke-to-echo latency of the WebUI terminal, per hop —
 * `bench_webui_terminal_latency` (operator request R26, 2026-11-05; report:
 * issues/2026-11-05-webui-terminal-keystroke-to-echo-latency.org).
 *
 * This is a benchmark, not a pass/fail test of behaviour: it measures and
 * prints a per-hop table (p50/p95/max) and writes it as JSON to
 * `target/test-logs/webui-e2e/webui-term/latency-<scenario>.json`. A fix is
 * measured by running it before and after. It fails only when
 * `TERMINAL_LATENCY_P95_BUDGET_MS` is set and the toDom p95 exceeds it, so a
 * budget can be adopted once the owner chooses one.
 *
 * Nothing is mocked. Two real topologies, each an isolated `AH_HOME`:
 *  - `workstation`: `ah daemon serve` launches the session itself (the
 *    server-resident path with the recorder);
 *  - `hub`: `ah server start` places the session on an enrolled executor
 *    (the hub-to-executor stream).
 * The agent is a stand-in on a real PTY that echoes every byte it reads as
 * `k<n>` at a fixed screen position and logs, with `time.time_ns()`, when it
 * read the byte and when it wrote the echo. Browser and agent run on one
 * machine, so the wall clocks agree; the browser's marks are
 * `performance.timeOrigin + performance.now()`.
 *
 * Hops (one probe = one keystroke):
 *   H1 keydown → WebSocket send        browser input handler (xterm onData)
 *   H2 WebSocket send → agent read     browser→server→[executor]→PTY write→read
 *   H3 agent read → echo written       the stand-in itself (the floor)
 *   H4 echo written → WebSocket message PTY read→recorder→terminal model→fan-out
 *   H5 WebSocket message → DOM updated  xterm.js parse and render (DOM renderer)
 *   H6 DOM updated → next animation frame (a measurement artifact once the
 *      DOM was updated inside a frame: the pixels follow in that frame)
 *   toDom = H1..H5, keydown → DOM updated: the figure a fix is judged by
 *   total = toDom + H6
 *
 * Run: `AH_BIN=$(command -v ah) PLAYWRIGHT_CHROMIUM_EXECUTABLE=$(command -v
 * chromium) node ../../../node_modules/playwright/cli.js test
 * bench_webui_terminal_latency.spec.ts` from this folder, with `python3` on
 * PATH. `TERMINAL_LATENCY_PROBES` sets the probe count (default 120).
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test, type Page } from '@playwright/test';
import WebSocket from 'ws';

import {
  TestLog,
  enrollExecutor,
  ensure,
  removeRoot,
  runAh,
  startHub,
  startWorkstation,
  tempRoot,
  waitFor,
} from '../shf-m14/fleet-harness';

// Tracing snapshots the DOM after every action, which costs the page's main
// thread milliseconds per keystroke and would be measured as terminal latency.
test.use({ trace: 'off', video: 'off', screenshot: 'off' });

const PROBES = Number(process.env.TERMINAL_LATENCY_PROBES ?? 120);
/** Spacing between keystrokes: long enough that probes never overlap. */
const SPACING_MS = 220;
const PASSWORD = 'terminal-latency-bench-password';
const BUDGET = process.env.TERMINAL_LATENCY_P95_BUDGET_MS;

/** The stand-in agent: echoes `k<n>` per byte and logs read/write times. */
function echoAgent(timings: string): string {
  return `#!/usr/bin/env python3
import os, time, tty
fd = os.open('/dev/tty', os.O_RDWR)
tty.setraw(fd)
os.write(fd, b'\\x1b[1;1HLATENCY-AGENT-READY')
out = open('${timings}', 'ab', buffering=0)
n = 0
while True:
    data = os.read(fd, 256)
    t_read = time.time_ns()
    if not data:
        break
    for _ in data:
        n += 1
        os.write(fd, b'\\x1b[3;1H\\x1b[2Kk%d' % n)
        out.write(b'%d %d %d\\n' % (n, t_read, time.time_ns()))
        # A second small write 1 ms later: with Nagle's algorithm on the
        # sender and delayed ACKs on the receiver it is held back (~40 ms).
        time.sleep(0.001)
        os.write(fd, b'\\x1b[4;1Hm%d' % n)
`;
}

/** Marks taken inside the page; see the hop list above. */
const INSTALL_MARKS = `
(() => {
  const now = () => performance.timeOrigin + performance.now();
  const m = (window.__marks = { keys: [], sends: [], recvs: [], dom: {}, frame: {}, canvas: 0 });
  document.addEventListener('keydown', e => { if (e.key.length === 1) m.keys.push(now()); }, true);
  // Who asks for animation frames (a frame loop keeps the page frame-driven).
  m.raf = {};
  const rafNative = window.requestAnimationFrame.bind(window);
  window.requestAnimationFrame = cb => {
    const line = String(new Error().stack || '').split('\\n')[2] || '?';
    const k = line.trim().replace(/https?:\\/\\/[^/]+/, '');
    m.raf[k] = (m.raf[k] || 0) + 1;
    return rafNative(cb);
  };
  const send = WebSocket.prototype.send;
  WebSocket.prototype.send = function (d) {
    try {
      if (typeof d === 'string' && d.includes('"input"')) m.sends.push(now());
      else if (typeof d !== 'string') m.sends.push(now());
    } catch {}
    return send.call(this, d);
  };
  const Native = window.WebSocket;
  window.WebSocket = class extends Native {
    constructor(...a) {
      super(...a);
      this.addEventListener('message', ev => {
        if (typeof ev.data !== 'string' || !ev.data.includes('"pty"')) return;
        try {
          const j = JSON.parse(ev.data);
          if (j.type !== 'pty') return;
          const txt = atob(j.data);
          const mm = /k(\\d+)/.exec(txt);
          if (mm) m.recvs.push([Number(mm[1]), now()]);
        } catch {}
      });
    }
  };
  const seen = () => {
    const rows = document.querySelector('.xterm-rows');
    if (!rows) return;
    const mm = /k(\\d+)/.exec(rows.textContent || '');
    if (!mm) return;
    const n = Number(mm[1]);
    if (m.dom[n] === undefined) {
      m.dom[n] = now();
      requestAnimationFrame(() => { m.frame[n] = now(); });
    }
  };
  new MutationObserver(seen).observe(document, { subtree: true, childList: true, characterData: true });
})();
`;

interface Marks {
  keys: number[];
  sends: number[];
  recvs: Array<[number, number]>;
  dom: Record<string, number>;
  frame: Record<string, number>;
}

function quantile(sorted: number[], q: number): number {
  if (sorted.length === 0) return Number.NaN;
  const i = Math.min(sorted.length - 1, Math.floor(q * sorted.length));
  return sorted[i];
}

/** Type probes into the focused terminal and gather the table. */
async function profile(page: Page, agentTimings: string, scenario: string, log: TestLog) {
  await page.addInitScript(INSTALL_MARKS);
  return async (panelUrl: string) => {
    await page.goto(panelUrl, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    const panel = page.locator('[data-testid="terminal-panel"]');
    await expect(panel).toBeVisible({ timeout: 120_000 });
    await expect(panel).toHaveAttribute('data-readonly', 'false', { timeout: 60_000 });
    await expect(panel.locator('.xterm-rows')).toContainText('LATENCY-AGENT-READY', {
      timeout: 120_000,
    });
    // Experiments to locate the cost (not part of the default measurement):
    //  contain   - CSS containment on the terminal panel
    //  nosidebar - the task list sidebar is not rendered
    //  pulse | ping | cursor - that one animation disabled (animate-pulse,
    //              animate-ping, xterm-cursor-blink)
    //  noanim    - every CSS animation and transition disabled
    //  both
    const experiment = process.env.TERMINAL_LATENCY_EXPERIMENT ?? '';
    if (experiment) {
      await page.addStyleTag({
        content:
          (/contain|both/.test(experiment)
            ? '[data-testid="terminal-panel"]{contain:layout style paint}'
            : '') +
          (/pulse/.test(experiment) ? '.animate-pulse{animation:none!important}' : '') +
          (/ping/.test(experiment) ? '.animate-ping{animation:none!important}' : '') +
          (/cursor/.test(experiment) ? '.xterm-cursor-blink{animation:none!important}' : '') +
          (/noanim/.test(experiment)
            ? '*,*::before,*::after{animation:none!important;transition:none!important}'
            : '') +
          (/nosidebar|both/.test(experiment)
            ? '[data-testid="task-details-task-list-panel"]{display:none!important}'
            : ''),
      });
      log.record(`experiment: ${experiment}`);
      console.log(`experiment: ${experiment}`);
    }
    await panel.click();
    await idleDiagnostics(page, scenario, log);
    // Running animations keep the compositor producing frames; list them, and
    // with TERMINAL_LATENCY_PAUSE_ANIMATIONS=1 pause them to measure without.
    const animations = await page.evaluate(pause => {
      const running = document
        .getAnimations()
        .filter(a => a.playState === 'running')
        .map(a => {
          const t = (a.effect as KeyframeEffect | null)?.target as Element | null;
          const name =
            (a as CSSAnimation).animationName ?? (a as CSSTransition).transitionProperty ?? '?';
          return `${name} on <${t?.tagName?.toLowerCase()} class="${String(t?.getAttribute('class') ?? '').slice(0, 50)}">`;
        });
      if (pause) document.getAnimations().forEach(a => a.pause());
      return running;
    }, process.env.TERMINAL_LATENCY_PAUSE_ANIMATIONS === '1');
    log.record(`running animations: ${JSON.stringify(animations)}`);
    console.log(`running animations (${animations.length}):`, animations.slice(0, 8));
    // Warm up: JIT, sockets and caches settle before the measured probes.
    for (let i = 0; i < 10; i++) {
      await page.keyboard.press('w');
      await page.waitForTimeout(SPACING_MS);
    }
    await page.evaluate(() => {
      const m = (window as any).__marks;
      m.keys.length = 0;
      m.sends.length = 0;
      m.recvs.length = 0;
    });
    const firstProbeIndex =
      fs.readFileSync(agentTimings, 'utf8').split('\n').filter(Boolean).length + 1;
    // A CPU profile of the main thread while typing: what runs between the
    // keystroke and the echo (and so delays the message handler and render).
    const cdp = await page.context().newCDPSession(page);
    await cdp.send('Profiler.enable');
    await cdp.send('Profiler.setSamplingInterval', { interval: 100 });
    await cdp.send('Profiler.start');
    await page.evaluate(() => {
      (window as any).__long = [];
      new PerformanceObserver(l => {
        for (const e of l.getEntries()) (window as any).__long.push(e.duration);
      }).observe({ entryTypes: ['longtask'] });
    });
    for (let i = 0; i < PROBES; i++) {
      await page.keyboard.press('abcdefghij'[i % 10]);
      await page.waitForTimeout(SPACING_MS);
    }
    const { profile } = (await cdp.send('Profiler.stop')) as any;
    const longTasks = (await page.evaluate(() => (window as any).__long)) as number[];
    {
      const self = new Map<string, number>();
      const byId = new Map<number, any>(profile.nodes.map((n: any) => [n.id, n]));
      profile.samples.forEach((id: number, i: number) => {
        const n = byId.get(id);
        const key = `${n.callFrame.functionName || '(anon)'} ${String(n.callFrame.url).split('/').pop()}:${n.callFrame.lineNumber}`;
        self.set(key, (self.get(key) ?? 0) + (profile.timeDeltas[i] ?? 0) / 1000);
      });
      const top = [...self.entries()]
        .filter(([k]) => !k.startsWith('(idle)'))
        .sort((a, b) => b[1] - a[1])
        .slice(0, 15)
        .map(([k, v]) => [k, Number((v / PROBES).toFixed(2))]);
      fs.writeFileSync(
        path.join(log.dir, `typing-profile-${scenario}.json`),
        JSON.stringify({ longTasks, topMsPerKeystroke: top }, null, 2),
      );
      console.log(
        `\n== ${scenario} main thread while typing: ${longTasks.length} long tasks; self ms per keystroke`,
      );
      console.table(top);
    }
    await page.waitForTimeout(1500);
    // Where the main thread's native time goes: a Chromium timeline trace of
    // 40 further keystrokes, summed by event name (ms per keystroke).
    {
      const cdp2 = await page.context().newCDPSession(page);
      const done = new Promise<string>(resolve =>
        cdp2.on('Tracing.tracingComplete', (e: any) => resolve(e.stream)),
      );
      await cdp2.send('Tracing.start', {
        transferMode: 'ReturnAsStream',
        categories:
          'devtools.timeline,disabled-by-default-devtools.timeline,v8.execute,disabled-by-default-devtools.timeline.invalidationTracking',
      });
      for (let i = 0; i < 40; i++) {
        await page.keyboard.press('t');
        await page.waitForTimeout(SPACING_MS);
      }
      await cdp2.send('Tracing.end');
      const stream = await done;
      let text = '';
      for (;;) {
        const chunk = (await cdp2.send('IO.read', { handle: stream })) as any;
        text += chunk.data;
        if (chunk.eof) break;
      }
      const events = (JSON.parse(text).traceEvents ?? JSON.parse(text)) as any[];
      const mainThreads = new Set(
        events
          .filter(
            e => e.ph === 'M' && e.name === 'thread_name' && e.args?.name === 'CrRendererMain',
          )
          .map(e => `${e.pid}:${e.tid}`),
      );
      const totals = new Map<string, number>();
      for (const e of events) {
        if (e.ph !== 'X' || !mainThreads.has(`${e.pid}:${e.tid}`) || typeof e.dur !== 'number')
          continue;
        totals.set(e.name, (totals.get(e.name) ?? 0) + e.dur / 1000);
      }
      const top = [...totals.entries()]
        .sort((a, b) => b[1] - a[1])
        .slice(0, 14)
        .map(([k, v]) => [k, Number((v / 40).toFixed(2))]);
      // What a keystroke invalidates: style/layout invalidation reasons and the
      // elements they hit, per keystroke.
      const inval = new Map<string, number>();
      let layoutElements = 0;
      let styleRecalcs = 0;
      for (const e of events) {
        if (!mainThreads.has(`${e.pid}:${e.tid}`)) continue;
        if (
          e.name === 'StyleRecalcInvalidationTracking' ||
          e.name === 'LayoutInvalidationTracking'
        ) {
          const d = e.args?.data ?? {};
          const key = `${e.name.replace('InvalidationTracking', '')}: ${d.reason ?? ''} <${String(d.nodeName ?? '').toLowerCase()}> ${String(d.selectorPart ?? d.extraData ?? '').slice(0, 40)}`;
          inval.set(key, (inval.get(key) ?? 0) + 1);
        }
        if (e.name === 'UpdateLayoutTree' && e.ph === 'X') {
          styleRecalcs++;
          layoutElements += e.args?.elementCount ?? 0;
        }
      }
      // One keystroke's main-thread timeline (TERMINAL_LATENCY_TRACE_DUMP=1).
      if (process.env.TERMINAL_LATENCY_TRACE_DUMP === '1') {
        const keydowns = events.filter(
          e =>
            e.name === 'EventDispatch' &&
            e.args?.data?.type === 'keydown' &&
            mainThreads.has(`${e.pid}:${e.tid}`),
        );
        const k = keydowns[20];
        if (k) {
          const window_ = events
            .filter(
              e =>
                e.ph === 'X' &&
                mainThreads.has(`${e.pid}:${e.tid}`) &&
                e.ts >= k.ts - 1000 &&
                e.ts <= k.ts + 30000 &&
                e.dur >= 40,
            )
            .sort((a, b) => a.ts - b.ts)
            .slice(0, 60)
            .map(
              e =>
                `+${((e.ts - k.ts) / 1000).toFixed(2)}ms ${e.name} ${(e.dur / 1000).toFixed(2)}ms ${e.args?.data?.type ?? e.args?.data?.functionName ?? ''}`,
            );
          console.log('one keystroke timeline:\n' + window_.join('\n'));
        }
      }
      const invalTop = [...inval.entries()]
        .sort((a, b) => b[1] - a[1])
        .slice(0, 10)
        .map(([k, v]) => [k, Number((v / 40).toFixed(1))]);
      console.log(
        `style recalcs per keystroke ${(styleRecalcs / 40).toFixed(1)}, elements recalculated per keystroke ${Math.round(layoutElements / 40)}; invalidations per keystroke:`,
      );
      console.table(invalTop);
      fs.writeFileSync(
        path.join(log.dir, `timeline-${scenario}.json`),
        JSON.stringify(
          { top, invalTop, styleRecalcs: styleRecalcs / 40, elements: layoutElements / 40 },
          null,
          2,
        ),
      );
      console.log(
        `\n== ${scenario} renderer main-thread events, ms per keystroke (nested events overlap)`,
      );
      console.table(top);
    }
    const marks = (await page.evaluate(() => (window as any).__marks)) as Marks;
    const canvases = await page.locator('[data-testid="terminal-panel"] canvas').count();
    const rows = fs
      .readFileSync(agentTimings, 'utf8')
      .split('\n')
      .filter(Boolean)
      .map(line => line.split(' ').map(Number));
    const agent = new Map(
      rows.map(([n, read, wrote]) => [n, { read: read / 1e6, wrote: wrote / 1e6 }]),
    );
    const recv = new Map(marks.recvs.map(([n, t]) => [n, t]));
    const hops: Record<string, number[]> = {
      H1: [],
      H2: [],
      H3: [],
      H4: [],
      H5: [],
      H6: [],
      toDom: [],
      total: [],
    };
    for (let i = 0; i < Math.min(PROBES, marks.keys.length, marks.sends.length); i++) {
      const n = firstProbeIndex + i;
      const a = agent.get(n);
      const r = recv.get(n);
      const d = marks.dom[n];
      const f = marks.frame[n];
      if (!a || r === undefined || d === undefined || f === undefined) continue;
      hops.H1.push(marks.sends[i] - marks.keys[i]);
      hops.H2.push(a.read - marks.sends[i]);
      hops.H3.push(a.wrote - a.read);
      hops.H4.push(r - a.wrote);
      hops.H5.push(d - r);
      hops.H6.push(f - d);
      hops.toDom.push(d - marks.keys[i]);
      hops.total.push(f - marks.keys[i]);
    }
    const table: Record<string, { p50: number; p95: number; max: number; n: number }> = {};
    for (const [hop, values] of Object.entries(hops)) {
      const sorted = [...values].sort((x, y) => x - y);
      table[hop] = {
        p50: Number(quantile(sorted, 0.5).toFixed(2)),
        p95: Number(quantile(sorted, 0.95).toFixed(2)),
        max: Number((sorted[sorted.length - 1] ?? Number.NaN).toFixed(2)),
        n: sorted.length,
      };
    }
    const result = { scenario, probes: PROBES, webglCanvases: canvases, table };
    log.record(`latency ${JSON.stringify(result)}`);
    fs.writeFileSync(
      path.join(log.dir, `latency-${scenario}.json`),
      JSON.stringify(result, null, 2),
    );
    console.log(
      `\n== ${scenario} (${hops.total.length}/${PROBES} probes matched, ${canvases} canvas) ms`,
    );
    console.table(table);
    return result;
  };
}

/**
 * The same probes without a browser: a raw WebSocket client on the session's
 * terminal endpoint types a byte and waits for the agent's echo. It isolates
 * the server path (input write, recorder, terminal model, fan-out) from the
 * browser's own cost: RAW2 is send → agent read, RAW4 is echo written → frame
 * received, RAWT is send → frame received, RAWB is the gap between the two
 * small writes the agent makes 1 ms apart (about 1 ms unless the sender delays
 * the second: Nagle's algorithm).
 */
async function rawProbe(
  wsUrl: string,
  headers: Record<string, string>,
  timings: string,
  scenario: string,
  log: TestLog,
) {
  const socket = new WebSocket(wsUrl, { headers, perMessageDeflate: false });
  const recv = new Map<number, number>();
  const recv2 = new Map<number, number>();
  socket.on('message', raw => {
    const text = raw.toString();
    if (!text.includes('"pty"')) return;
    try {
      const j = JSON.parse(text);
      if (j.type !== 'pty') return;
      const hit = /k(\d+)/.exec(Buffer.from(j.data, 'base64').toString('latin1'));
      const text2 = Buffer.from(j.data, 'base64').toString('latin1');
      const second = /m(\d+)/.exec(text2);
      if (second) recv2.set(Number(second[1]), performance.timeOrigin + performance.now());
      if (hit) recv.set(Number(hit[1]), performance.timeOrigin + performance.now());
    } catch {
      /* not a terminal frame */
    }
  });
  await new Promise<void>((resolve, reject) => {
    socket.once('open', () => resolve());
    socket.once('error', reject);
  });
  await new Promise(r => setTimeout(r, 1500));
  const read = () => fs.readFileSync(timings, 'utf8').split('\n').filter(Boolean).length;
  const first = read() + 1;
  const sends: number[] = [];
  for (let i = 0; i < PROBES; i++) {
    sends.push(performance.timeOrigin + performance.now());
    socket.send(JSON.stringify({ type: 'input', data: 'r' }));
    await new Promise(r => setTimeout(r, SPACING_MS));
  }
  await new Promise(r => setTimeout(r, 1500));
  socket.close();
  const agent = new Map(
    fs
      .readFileSync(timings, 'utf8')
      .split('\n')
      .filter(Boolean)
      .map(l => {
        const [n, rd, wr] = l.split(' ').map(Number);
        return [n, { read: rd / 1e6, wrote: wr / 1e6 }] as const;
      }),
  );
  const hops: Record<string, number[]> = { RAW2: [], RAW3: [], RAW4: [], RAWT: [], RAWB: [] };
  for (let i = 0; i < PROBES; i++) {
    const a = agent.get(first + i);
    const r = recv.get(first + i);
    if (!a || r === undefined) continue;
    hops.RAW2.push(a.read - sends[i]);
    hops.RAW3.push(a.wrote - a.read);
    hops.RAW4.push(r - a.wrote);
    hops.RAWT.push(r - sends[i]);
    const r2 = recv2.get(first + i);
    if (r2 !== undefined) hops.RAWB.push(r2 - r);
  }
  const table: Record<string, { p50: number; p95: number; max: number; n: number }> = {};
  for (const [hop, values] of Object.entries(hops)) {
    const sorted = [...values].sort((x, y) => x - y);
    table[hop] = {
      p50: Number(quantile(sorted, 0.5).toFixed(2)),
      p95: Number(quantile(sorted, 0.95).toFixed(2)),
      max: Number((sorted[sorted.length - 1] ?? Number.NaN).toFixed(2)),
      n: sorted.length,
    };
  }
  fs.writeFileSync(
    path.join(log.dir, `latency-${scenario}-raw.json`),
    JSON.stringify({ scenario, table }, null, 2),
  );
  console.log(`\n== ${scenario} raw WebSocket client (no browser) ms`);
  console.table(table);
  return table;
}

/**
 * What the page's main thread does while nobody types: frames per second,
 * long tasks, timer lag and a 3 s CPU profile's top self-time functions. It
 * explains H4/H5: a main thread that is busy delays the WebSocket message
 * handler and the xterm render.
 */
async function idleDiagnostics(page: Page, scenario: string, log: TestLog) {
  await page.evaluate(() => {
    (window as any).__marks.raf = {};
  });
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('Profiler.enable');
  await cdp.send('Profiler.setSamplingInterval', { interval: 200 });
  await cdp.send('Profiler.start');
  const stats = await page.evaluate(
    () =>
      new Promise<{
        fps: number;
        longTasks: number;
        longTaskMs: number;
        lagP50: number;
        lagP95: number;
        lagMax: number;
      }>(resolve => {
        let frames = 0;
        let longTasks = 0;
        let longTaskMs = 0;
        const lags: number[] = [];
        try {
          new PerformanceObserver(list => {
            for (const e of list.getEntries()) {
              longTasks++;
              longTaskMs += e.duration;
            }
          }).observe({ entryTypes: ['longtask'] });
        } catch {
          /* long task API unavailable */
        }
        let stopped = false;
        const raf = () => {
          if (stopped) return;
          frames++;
          requestAnimationFrame(raf);
        };
        requestAnimationFrame(raf);
        const tick = () => {
          const t = performance.now();
          setTimeout(() => {
            lags.push(performance.now() - t - 1);
            if (performance.now() - start < 3000) tick();
          }, 1);
        };
        const start = performance.now();
        tick();
        setTimeout(() => {
          stopped = true;
          lags.sort((a, b) => a - b);
          resolve({
            fps: frames / 3,
            longTasks,
            longTaskMs,
            lagP50: lags[Math.floor(lags.length * 0.5)],
            lagP95: lags[Math.floor(lags.length * 0.95)],
            lagMax: lags[lags.length - 1],
          });
        }, 3100);
      }),
  );
  const { profile } = (await cdp.send('Profiler.stop')) as any;
  const self = new Map<string, number>();
  const byId = new Map<number, any>(profile.nodes.map((n: any) => [n.id, n]));
  profile.samples.forEach((id: number, i: number) => {
    const n = byId.get(id);
    const key = `${n.callFrame.functionName || '(anon)'} ${String(n.callFrame.url).split('/').pop()}:${n.callFrame.lineNumber}`;
    self.set(key, (self.get(key) ?? 0) + (profile.timeDeltas[i] ?? 0) / 1000);
  });
  const top = [...self.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 12)
    .map(([k, v]) => [k, Number(v.toFixed(1))]);
  const rafCallers = Object.entries(
    (await page.evaluate(() => (window as any).__marks.raf)) as Record<string, number>,
  )
    .sort((a, b) => b[1] - a[1])
    .slice(0, 6);
  console.log(
    'requestAnimationFrame callers during 3 s idle (my own probe loop included):',
    rafCallers,
  );
  fs.writeFileSync(
    path.join(log.dir, `idle-${scenario}.json`),
    JSON.stringify({ stats, top }, null, 2),
  );
  console.log(`\n== ${scenario} idle main thread (3 s)`, stats);
  console.table(top);
}

function writeAgent(dir: string, timings: string): string {
  fs.mkdirSync(dir, { recursive: true });
  const script = path.join(dir, 'echo-agent.py');
  fs.writeFileSync(script, echoAgent(timings), { mode: 0o755 });
  fs.writeFileSync(timings, '');
  return script;
}

test('bench_webui_terminal_latency_workstation', async ({ page }) => {
  const log = new TestLog('bench_webui_terminal_latency_workstation', 'webui-term');
  const root = tempRoot('lat-ws');
  const timings = path.join(root, 'agent.timings');
  const procs: Array<{ stop: () => Promise<void> }> = [];
  try {
    const script = writeAgent(path.join(root, 'bin'), timings);
    const binDir = path.join(root, 'bin');
    fs.writeFileSync(
      path.join(binDir, 'claude'),
      `#!/bin/sh\ncase "$1" in --version) echo '1.0.0 (Claude Code)'; exit 0;; esac\nexec python3 '${script}'\n`,
      { mode: 0o755 },
    );
    const workstation = await startWorkstation(root, undefined, log, {
      PATH: `${binDir}:${process.env.PATH ?? ''}`,
      AH_CLAUDE_BINARY: path.join(binDir, 'claude'),
      ANTHROPIC_API_KEY: 'sk-ant-latency-bench-not-a-key',
    });
    procs.push(workstation.proc);
    const created = await fetch(`${workstation.restUrl}/api/v1/tasks`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: 'latency bench',
        repo: { mode: 'none' },
        runtime: { type: 'local' },
        agents: [{ type: 'claude', version: 'latest' }],
        output: { format: 'text', flavor: 'native' },
      }),
    });
    ensure(created.ok, `the daemon creates the task (${created.status})`, log);
    const parsed = (await created.json()) as { session_ids?: string[]; sessionIds?: string[] };
    const sessionId = (parsed.session_ids ?? parsed.sessionIds ?? [])[0];
    ensure(sessionId, 'the daemon names the session', log);
    await waitFor('the agent to start', 120_000, log, async () =>
      fs.existsSync(timings) ? true : undefined,
    );
    const raw = await rawProbe(
      `${workstation.restUrl.replace('http', 'ws')}/api/v1/sessions/${sessionId}/terminal?mode=rw`,
      {},
      timings,
      'workstation',
      log,
    );
    // The daemon serves the CSR WebUI only from a build (AH_WEBUI_DIR).
    if (fs.existsSync(path.join(process.env.AH_WEBUI_DIR ?? '', 'index.html'))) {
      await page.goto(await workstation.loginUrl());
      const run = await profile(page, timings, 'workstation', log);
      const result = await run(`${workstation.restUrl}/tasks/${sessionId}`);
      if (BUDGET) expect(result.table.toDom.p95).toBeLessThan(Number(BUDGET));
    }
  } finally {
    for (const proc of procs.reverse()) await proc.stop();
    removeRoot(root);
  }
});

test('bench_webui_terminal_latency_hub', async ({ page }) => {
  const log = new TestLog('bench_webui_terminal_latency_hub', 'webui-term');
  const root = tempRoot('lat-hub');
  const timings = path.join(root, 'agent.timings');
  const procs: Array<{ stop: () => Promise<void> }> = [];
  try {
    const script = writeAgent(path.join(root, 'agent'), timings);
    const hub = await startHub(root, log);
    procs.push(hub.proc);
    const passwordFile = path.join(root, 'webui-password.txt');
    fs.writeFileSync(passwordFile, `${PASSWORD}\n`, { mode: 0o600 });
    await runAh(
      'set-password',
      ['server', 'set-password', '--password-file', passwordFile],
      {
        AH_HOME: hub.home,
        HOME: hub.home,
        AH_DAEMON_DB_PATH: path.join(hub.home, 'daemon.sqlite'),
      },
      log,
    );
    const executor = await enrollExecutor(hub, root, 'lat-hub', log, {
      agentBody: `exec python3 '${script}'`,
    });
    procs.push(executor.proc);
    const created = await fetch(`${hub.restBase}/api/v1/tasks`, {
      method: 'POST',
      headers: { Authorization: `ApiKey ${hub.apiKey}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: 'latency bench',
        repo: { mode: 'none' },
        runtime: { type: 'local' },
        agents: [{ type: 'claude', version: 'latest' }],
        output: { format: 'text', flavor: 'native', nonInteractive: true },
        labels: { 'agentHarbor.executorId': executor.executorId },
      }),
    });
    ensure(created.ok, `the hub creates the task (${created.status})`, log);
    const parsed = (await created.json()) as { session_ids?: string[] };
    const sessionId = (parsed.session_ids ?? [])[0];
    ensure(sessionId, 'the hub names the session', log);
    await waitFor('the executor to bind the session socket', 240_000, log, async () =>
      fs.existsSync(path.join(executor.socketDir, `${sessionId}.sock`)) ? true : undefined,
    );
    const hold = process.env.TERMINAL_LATENCY_REMOTE_HOLD;
    if (hold) {
      // Remote-probe mode: publish the isolated hub's coordinates and keep it up
      // until `<hold>.stop` appears; `remote_echo_probe.mjs` runs on another machine.
      const port = new URL(hub.restBase).port;
      fs.writeFileSync(hold, JSON.stringify({ port, sessionId, apiKey: hub.apiKey }));
      await waitFor('the remote probe to finish', 1_800_000, log, async () =>
        fs.existsSync(`${hold}.stop`) ? true : undefined,
      );
      return;
    }
    await page.goto(`${hub.restBase}/auth/password`, { waitUntil: 'domcontentloaded' });
    await page.locator('#webui-password').fill(PASSWORD);
    await page.getByRole('button', { name: 'Sign in' }).click();
    await expect(page).toHaveURL(`${hub.restBase}/`, { timeout: 60_000 });
    const run = await profile(page, timings, 'hub', log);
    const result = await run(`${hub.restBase}/tasks/${sessionId}`);
    await rawProbe(
      `${hub.restBase.replace('http', 'ws')}/api/v1/sessions/${sessionId}/terminal?mode=rw`,
      { Authorization: `ApiKey ${hub.apiKey}` },
      timings,
      'hub',
      log,
    );
    if (BUDGET) expect(result.table.toDom.p95).toBeLessThan(Number(BUDGET));
  } finally {
    for (const proc of procs.reverse()) await proc.stop();
    removeRoot(root);
  }
});
