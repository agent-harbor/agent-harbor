/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Electron tray icon.
 *
 * The pure SVG renderer lives in the Electron app (`electron-app/src/main/
 * tray-activity.ts`) but has no Electron dependencies, so we can mount it
 * here for live design review. Stories cover:
 *   - Each ActivityState as a static gallery row.
 *   - An interactive Playground with controls for every input.
 *   - A State Transitions demo with buttons (experience how each pulse looks).
 *   - An Idle Decay Timeline that simulates time passing rapidly so the
 *     idleFresh → idleSettling → idleCalm progression is visible in seconds.
 *   - A Sparkline streaming demo that appends new samples ~once a second.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { For, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import {
  ACTIVITY_COLORS,
  ACTIVITY_PERIOD_MS,
  IDLE_CALM_MS,
  IDLE_FRESH_MS,
  type ActivityState,
  type TrayActivity,
} from '@agent-harbor/tray-activity';
import { TrayIcon, TrayIconPair, TrayIconStateLabel } from './TrayIcon';

// A fixed wall-clock used by the static gallery stories so idle buckets are
// reproducible. Live stories use Date.now() instead.
const FIXED_NOW = 1_700_000_000_000;

// Reusable rate trajectories for the sparkline.
const STEADY_HISTORY = [98, 100, 102, 99, 101, 100, 103, 99, 101, 100, 98, 102, 100, 101, 99, 100];
const OSCILLATING_HISTORY = [
  92, 95, 98, 102, 105, 107, 106, 103, 100, 97, 96, 99, 102, 105, 104, 101,
];
const CLIMBING_HISTORY = [70, 73, 76, 80, 84, 89, 94, 100, 106, 112, 118, 122, 126, 128, 129, 130];

// Activity fixtures keyed by the state they classify into at FIXED_NOW.
const STATE_FIXTURES: Record<ActivityState, TrayActivity> = {
  idleFresh: {
    activeAgents: 0,
    tokensPerSec: 0,
    targetTokensPerSec: 100,
    idleSinceMs: FIXED_NOW - 30_000,
  },
  idleSettling: {
    activeAgents: 0,
    tokensPerSec: 0,
    targetTokensPerSec: 100,
    idleSinceMs: FIXED_NOW - (IDLE_FRESH_MS + 60_000),
  },
  idleCalm: {
    activeAgents: 0,
    tokensPerSec: 0,
    targetTokensPerSec: 100,
    idleSinceMs: FIXED_NOW - (IDLE_CALM_MS + 60_000),
  },
  stalled: { activeAgents: 2, tokensPerSec: 0, targetTokensPerSec: 100 },
  low: { activeAgents: 1, tokensPerSec: 15, targetTokensPerSec: 100 },
  belowTarget: { activeAgents: 3, tokensPerSec: 50, targetTokensPerSec: 100 },
  nearTarget: {
    activeAgents: 4,
    tokensPerSec: 100,
    targetTokensPerSec: 100,
    rateHistory: OSCILLATING_HISTORY,
  },
  aboveTarget: { activeAgents: 5, tokensPerSec: 160, targetTokensPerSec: 100 },
};

// ---------------------------------------------------------------------------
// Layout helpers
// ---------------------------------------------------------------------------

function StateRow(props: {
  state: ActivityState;
  activity: TrayActivity;
  nowMs?: number;
  animated?: boolean;
  monochromeColor?: string;
}) {
  return (
    <div
      style={{
        display: 'grid',
        'grid-template-columns': '160px 1fr',
        'align-items': 'center',
        gap: '24px',
        padding: '12px 16px',
        'border-bottom': '1px solid var(--border-default)',
      }}
    >
      <div>
        <div style={{ 'font-weight': 600, 'font-size': '13px', color: 'var(--text-primary)' }}>
          {props.state}
        </div>
        <div style={{ display: 'flex', 'align-items': 'center', gap: '6px', 'margin-top': '4px' }}>
          <span
            style={{
              display: 'inline-block',
              width: '10px',
              height: '10px',
              'border-radius': '50%',
              background: ACTIVITY_COLORS[props.state],
              border: '1px solid var(--border-interactive)',
            }}
          />
          <span style={{ 'font-size': '11px', color: 'var(--text-secondary)' }}>
            {ACTIVITY_PERIOD_MS[props.state] === null
              ? 'static (calm)'
              : `${ACTIVITY_PERIOD_MS[props.state]}ms pulse`}
          </span>
        </div>
        <div
          style={{
            'margin-top': '6px',
            'font-size': '10px',
            color: 'var(--text-muted)',
            'max-width': '160px',
          }}
        >
          <TrayIconStateLabel activity={props.activity} nowMs={props.nowMs} />
        </div>
      </div>
      <TrayIconPair
        activity={props.activity}
        nowMs={props.nowMs}
        animated={props.animated}
        monochromeColor={props.monochromeColor}
      />
    </div>
  );
}

function SplitBackground(props: { children: any }) {
  // Two-tone background so we see the icons against light and dark menu-bar
  // contexts simultaneously.
  return (
    <div
      style={{
        background: 'linear-gradient(to right, #f8fafc 50%, #0f172a 50%)',
        padding: '8px 0',
        'border-radius': '6px',
      }}
    >
      {props.children}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Meta
// ---------------------------------------------------------------------------

const meta: Meta = {
  title: 'Electron/Tray Icon',
  parameters: {
    layout: 'padded',
    docs: {
      description: {
        component:
          'Animated system-tray indicator. Conveys the number of running agents (badge) and how the current LLM token-consumption rate compares to a user-configured target (color + breathing animation). On-target is intentionally calm — pulses only appear when off-target, with the most pronounced pulse reserved for `stalled` and `idleFresh`. See `specs/Agent-Harbor-GUI.md` for the full design spec.',
      },
    },
  },
};
export default meta;

type Story = StoryObj;

// ---------------------------------------------------------------------------
// Story: full gallery (one row per state)
// ---------------------------------------------------------------------------

export const AllStates: Story = {
  name: 'Gallery — all states',
  render: () => (
    <SplitBackground>
      <For each={Object.keys(STATE_FIXTURES) as ActivityState[]}>
        {state => <StateRow state={state} activity={STATE_FIXTURES[state]} nowMs={FIXED_NOW} />}
      </For>
    </SplitBackground>
  ),
  parameters: {
    docs: {
      description: {
        story:
          'Static snapshot of every ActivityState at phase 0 (full brightness). Native 22px and 4× zoom shown side-by-side.',
      },
    },
  },
};

export const AllStatesAnimated: Story = {
  name: 'Gallery — animated',
  render: () => (
    <SplitBackground>
      <For each={Object.keys(STATE_FIXTURES) as ActivityState[]}>
        {state => (
          <StateRow state={state} activity={STATE_FIXTURES[state]} nowMs={FIXED_NOW} animated />
        )}
      </For>
    </SplitBackground>
  ),
  parameters: {
    docs: {
      description: {
        story:
          'Same gallery as above, but with the pulse animations running live. Watch how stalled and idleFresh draw attention while nearTarget and idleCalm stay perfectly steady.',
      },
    },
  },
};

// ---------------------------------------------------------------------------
// Story: macOS gallery (grayscale convention)
// ---------------------------------------------------------------------------
//
// On macOS the tray module renders the constellation in monochrome (black on
// light appearance, white on dark) to follow Apple's menu-bar convention. The
// state info is conveyed by fill level (closeness to target) + pulse cadence
// (urgency) + the colored agent-count badge, with no per-state hue.

export const MacOSLight: Story = {
  name: 'macOS — light appearance',
  render: () => (
    <div style={{ background: '#f8fafc', padding: '8px 0', 'border-radius': '6px' }}>
      <For each={Object.keys(STATE_FIXTURES) as ActivityState[]}>
        {state => (
          <StateRow
            state={state}
            activity={STATE_FIXTURES[state]}
            nowMs={FIXED_NOW}
            animated
            monochromeColor="#000000"
          />
        )}
      </For>
    </div>
  ),
  parameters: {
    docs: {
      description: {
        story:
          'macOS rendering against a light menu bar. All constellation dots are black (`#000000`); the colored agent-count badge is the only retained hue — same Bartender/Dropbox pattern Apple-friendly menu bar tools use. State now reads from fill level + animation cadence + badge presence, not from constellation color.',
      },
    },
  },
};

export const MacOSDark: Story = {
  name: 'macOS — dark appearance',
  render: () => (
    <div style={{ background: '#0f172a', padding: '8px 0', 'border-radius': '6px' }}>
      <For each={Object.keys(STATE_FIXTURES) as ActivityState[]}>
        {state => (
          <StateRow
            state={state}
            activity={STATE_FIXTURES[state]}
            nowMs={FIXED_NOW}
            animated
            monochromeColor="#ffffff"
          />
        )}
      </For>
    </div>
  ),
  parameters: {
    docs: {
      description: {
        story:
          'macOS rendering against a dark menu bar. All constellation dots flip to white (`#ffffff`). In production this happens automatically: the Electron main process listens for `nativeTheme.updated` and repaints when the user toggles dark mode.',
      },
    },
  },
};

// ---------------------------------------------------------------------------
// Story: Interactive playground
// ---------------------------------------------------------------------------

interface PlaygroundArgs {
  activeAgents: number;
  tokensPerSec: number;
  targetTokensPerSec: number;
  idleSinceSec: number;
  rateHistoryShape: 'none' | 'steady' | 'oscillating' | 'climbing';
  size: number;
  animated: boolean;
  /** 'state' = per-state hue (Linux/Windows path); 'mac-light' / 'mac-dark' = macOS grayscale. */
  appearance: 'state' | 'mac-light' | 'mac-dark';
}

const HISTORY_PRESETS: Record<PlaygroundArgs['rateHistoryShape'], number[] | undefined> = {
  none: undefined,
  steady: STEADY_HISTORY,
  oscillating: OSCILLATING_HISTORY,
  climbing: CLIMBING_HISTORY,
};

export const Playground: StoryObj<PlaygroundArgs> = {
  argTypes: {
    activeAgents: { control: { type: 'range', min: 0, max: 12, step: 1 } },
    tokensPerSec: { control: { type: 'range', min: 0, max: 300, step: 1 } },
    targetTokensPerSec: { control: { type: 'range', min: 0, max: 300, step: 1 } },
    idleSinceSec: {
      control: { type: 'range', min: 0, max: 1200, step: 5 },
      description:
        'Seconds since the user went idle. Only used when activeAgents=0. 0–120s → idleFresh, 120–600s → idleSettling, 600s+ → idleCalm.',
    },
    rateHistoryShape: {
      control: { type: 'select' },
      options: ['none', 'steady', 'oscillating', 'climbing'],
      description:
        'Recent rate trajectory (drives the fill level for the implicit plot). Try 4 agents, target 100.',
    },
    size: { control: { type: 'range', min: 16, max: 256, step: 2 } },
    animated: { control: 'boolean' },
    appearance: {
      control: { type: 'select' },
      options: ['state', 'mac-light', 'mac-dark'],
      description:
        'Rendering mode. `state` keeps per-state colors (Linux/Windows). `mac-light`/`mac-dark` follow the macOS grayscale convention (black/white dots) with the colored badge as the only retained hue.',
    },
  },
  args: {
    activeAgents: 4,
    tokensPerSec: 100,
    targetTokensPerSec: 100,
    idleSinceSec: 30,
    rateHistoryShape: 'oscillating',
    size: 88,
    animated: true,
    appearance: 'state',
  },
  render: args => {
    // The "now" used for classification is fixed per render so the idle slider
    // maps directly to the resulting bucket.
    const referenceNow = 1_700_000_000_000;
    const activity = (): TrayActivity => {
      const history = HISTORY_PRESETS[args.rateHistoryShape];
      const base: TrayActivity = {
        activeAgents: args.activeAgents,
        tokensPerSec: args.tokensPerSec,
        targetTokensPerSec: args.targetTokensPerSec,
        idleSinceMs: args.activeAgents === 0 ? referenceNow - args.idleSinceSec * 1000 : null,
      };
      // Only include rateHistory when present — `exactOptionalPropertyTypes`
      // rejects an explicit `undefined` for optional fields.
      return history ? { ...base, rateHistory: history } : base;
    };

    // Map the appearance arg to a monochromeColor + a backdrop. Single-color
    // backdrops here so the macOS appearances render against the right
    // menu-bar context; the default state appearance keeps the split bg.
    const monochromeColor =
      args.appearance === 'mac-light'
        ? '#000000'
        : args.appearance === 'mac-dark'
          ? '#ffffff'
          : undefined;
    const backdropStyle: JSX.CSSProperties =
      args.appearance === 'mac-light'
        ? { background: '#f8fafc', 'border-radius': '6px', padding: '8px 0' }
        : args.appearance === 'mac-dark'
          ? { background: '#0f172a', 'border-radius': '6px', padding: '8px 0' }
          : {
              background: 'linear-gradient(to right, #f8fafc 50%, #0f172a 50%)',
              'border-radius': '6px',
              padding: '8px 0',
            };

    return (
      <div style={{ padding: '24px' }}>
        <div style={backdropStyle}>
          <div
            style={{
              display: 'flex',
              'align-items': 'center',
              'justify-content': 'center',
              gap: '64px',
              padding: '32px 16px',
            }}
          >
            <TrayIcon
              activity={activity()}
              nowMs={referenceNow}
              size={22}
              animated={args.animated}
              monochromeColor={monochromeColor}
            />
            <TrayIcon
              activity={activity()}
              nowMs={referenceNow}
              size={args.size}
              animated={args.animated}
              monochromeColor={monochromeColor}
            />
          </div>
        </div>
        <div
          style={{
            'margin-top': '16px',
            'font-family': 'system-ui, sans-serif',
            'font-size': '12px',
          }}
        >
          <TrayIconStateLabel activity={activity()} nowMs={referenceNow} />
        </div>
      </div>
    );
  },
  parameters: {
    docs: {
      description: {
        story:
          'Drive every input and watch the icon respond. Sparkline only renders at `nearTarget` — try 4 agents, 100 tok/s, target 100, with an oscillating history.',
      },
    },
  },
};

// ---------------------------------------------------------------------------
// Story: state transitions (manual buttons)
// ---------------------------------------------------------------------------

export const StateTransitions: Story = {
  name: 'State transitions',
  render: () => {
    const [state, setState] = createSignal<ActivityState>('nearTarget');
    const states: ActivityState[] = [
      'idleFresh',
      'idleSettling',
      'idleCalm',
      'stalled',
      'low',
      'belowTarget',
      'nearTarget',
      'aboveTarget',
    ];

    const referenceNow = 1_700_000_000_000;
    const activity = (): TrayActivity => {
      const fixture = STATE_FIXTURES[state()];
      // Re-anchor idleSinceMs to referenceNow so classification is stable.
      if (fixture.idleSinceMs != null) {
        const offset = FIXED_NOW - fixture.idleSinceMs;
        return { ...fixture, idleSinceMs: referenceNow - offset };
      }
      return fixture;
    };

    return (
      <div style={{ padding: '24px' }}>
        <SplitBackground>
          <div
            style={{
              display: 'flex',
              'align-items': 'center',
              'justify-content': 'center',
              gap: '64px',
              padding: '32px 16px',
            }}
          >
            <TrayIcon activity={activity()} nowMs={referenceNow} size={22} animated />
            <TrayIcon activity={activity()} nowMs={referenceNow} size={88} animated />
          </div>
        </SplitBackground>
        <div style={{ 'margin-top': '16px', display: 'flex', 'flex-wrap': 'wrap', gap: '8px' }}>
          <For each={states}>
            {s => (
              <button
                onClick={() => setState(s)}
                style={{
                  padding: '6px 12px',
                  'border-radius': '4px',
                  border:
                    state() === s
                      ? '2px solid var(--text-primary)'
                      : '1px solid var(--border-interactive)',
                  background: state() === s ? ACTIVITY_COLORS[s] : 'var(--surface-card)',
                  color: state() === s ? 'var(--overlay-heading)' : 'var(--text-primary)',
                  'font-size': '12px',
                  'font-weight': 600,
                  cursor: 'pointer',
                }}
              >
                {s}
              </button>
            )}
          </For>
        </div>
        <div style={{ 'margin-top': '12px', 'font-size': '12px', color: 'var(--text-secondary)' }}>
          <TrayIconStateLabel activity={activity()} nowMs={referenceNow} />
        </div>
      </div>
    );
  },
  parameters: {
    docs: {
      description: {
        story:
          'Click any state button to jump there and watch the pulse change. Compare the urgency cadence of stalled (1.3s) vs aboveTarget (3.5s gentle), or how nearTarget freezes into a calm static circle.',
      },
    },
  },
};

// ---------------------------------------------------------------------------
// Story: idle decay timeline (fast-forward simulation)
// ---------------------------------------------------------------------------

export const IdleDecayTimeline: Story = {
  name: 'Idle decay timeline',
  render: () => {
    // Fast-forward: 1 real second = 60 simulated seconds. The full 10-minute
    // decay (idleFresh → idleSettling → idleCalm) plays out in ~10 seconds.
    const SIM_SPEED = 60;
    const [running, setRunning] = createSignal(true);
    const [simElapsedMs, setSimElapsedMs] = createSignal(0);

    let rafId: number | null = null;
    let lastReal = 0;

    const tick = () => {
      const now = performance.now();
      if (running()) {
        const deltaReal = now - lastReal;
        setSimElapsedMs(simElapsedMs() + deltaReal * SIM_SPEED);
      }
      lastReal = now;
      rafId = requestAnimationFrame(tick);
    };

    onMount(() => {
      lastReal = performance.now();
      rafId = requestAnimationFrame(tick);
    });
    onCleanup(() => {
      if (rafId !== null) cancelAnimationFrame(rafId);
    });

    const referenceNow = 1_700_000_000_000;
    const idleStartMs = referenceNow;
    const activity = (): TrayActivity => ({
      activeAgents: 0,
      tokensPerSec: 0,
      targetTokensPerSec: 100,
      idleSinceMs: idleStartMs,
    });
    const simulatedNow = () => idleStartMs + simElapsedMs();

    const minutesIdle = () => Math.floor(simElapsedMs() / 60_000);
    const secondsIdle = () => Math.floor((simElapsedMs() / 1000) % 60);

    return (
      <div style={{ padding: '24px' }}>
        <SplitBackground>
          <div
            style={{
              display: 'flex',
              'align-items': 'center',
              'justify-content': 'center',
              gap: '64px',
              padding: '32px 16px',
            }}
          >
            <TrayIcon activity={activity()} nowMs={simulatedNow()} size={22} animated />
            <TrayIcon activity={activity()} nowMs={simulatedNow()} size={88} animated />
          </div>
        </SplitBackground>

        <div
          style={{
            'margin-top': '16px',
            display: 'flex',
            'align-items': 'center',
            gap: '16px',
            'font-family': 'system-ui, sans-serif',
            'font-size': '12px',
          }}
        >
          <button
            onClick={() => setRunning(!running())}
            style={{
              padding: '6px 12px',
              'border-radius': '4px',
              border: '1px solid var(--border-interactive)',
              background: 'var(--surface-card)',
              cursor: 'pointer',
              'font-weight': 600,
            }}
          >
            {running() ? 'Pause' : 'Resume'}
          </button>
          <button
            onClick={() => setSimElapsedMs(0)}
            style={{
              padding: '6px 12px',
              'border-radius': '4px',
              border: '1px solid var(--border-interactive)',
              background: 'var(--surface-card)',
              cursor: 'pointer',
            }}
          >
            Reset
          </button>
          <span style={{ color: 'var(--text-secondary)' }}>
            Simulated idle:{' '}
            <strong>
              {minutesIdle()}m {secondsIdle()}s
            </strong>{' '}
            (1 real sec = {SIM_SPEED} sim sec)
          </span>
        </div>

        <div style={{ 'margin-top': '12px', 'font-size': '12px' }}>
          <TrayIconStateLabel activity={activity()} nowMs={simulatedNow()} />
        </div>

        <div style={{ 'margin-top': '12px', 'font-size': '11px', color: 'var(--text-muted)' }}>
          Watch the icon transition <code>idleFresh → idleSettling → idleCalm</code> automatically.
          Thresholds: {IDLE_FRESH_MS / 60_000}min, {IDLE_CALM_MS / 60_000}min.
        </div>
      </div>
    );
  },
  parameters: {
    docs: {
      description: {
        story:
          'A fast-forward simulation of an idle session. Time runs at 60× so the full 10-minute decay plays out in ~10 seconds. Shows how the urgent red-orange relaxes through amber and finally to a calm gray as the user clearly walks away.',
      },
    },
  },
};

// ---------------------------------------------------------------------------
// Story: streaming sparkline
// ---------------------------------------------------------------------------

export const SparklineStreaming: Story = {
  name: 'Sparkline streaming',
  render: () => {
    const [history, setHistory] = createSignal<number[]>([...OSCILLATING_HISTORY.slice(-10)]);
    const [running, setRunning] = createSignal(true);

    let intervalId: ReturnType<typeof setInterval> | null = null;

    const sample = () => {
      // Generate plausible values: random walk around target with mean
      // reversion, kept inside the nearTarget bounds [75, 125].
      const last = history()[history().length - 1] ?? 100;
      const target = 100;
      const drift = (target - last) * 0.15;
      const noise = (Math.random() - 0.5) * 18;
      const next = Math.max(75, Math.min(125, last + drift + noise));
      const trimmed = [...history(), next].slice(-16);
      setHistory(trimmed);
    };

    onMount(() => {
      intervalId = setInterval(() => {
        if (running()) sample();
      }, 1000);
    });
    onCleanup(() => {
      if (intervalId !== null) clearInterval(intervalId);
    });

    const activity = (): TrayActivity => ({
      activeAgents: 4,
      tokensPerSec: history()[history().length - 1] ?? 100,
      targetTokensPerSec: 100,
      rateHistory: history(),
    });

    return (
      <div style={{ padding: '24px' }}>
        <SplitBackground>
          <div
            style={{
              display: 'flex',
              'align-items': 'center',
              'justify-content': 'center',
              gap: '64px',
              padding: '32px 16px',
            }}
          >
            <TrayIcon activity={activity()} size={22} animated />
            <TrayIcon activity={activity()} size={128} animated />
          </div>
        </SplitBackground>

        <div
          style={{ 'margin-top': '16px', display: 'flex', gap: '12px', 'align-items': 'center' }}
        >
          <button
            onClick={() => setRunning(!running())}
            style={{
              padding: '6px 12px',
              'border-radius': '4px',
              border: '1px solid var(--border-interactive)',
              background: 'var(--surface-card)',
              cursor: 'pointer',
              'font-weight': 600,
            }}
          >
            {running() ? 'Pause stream' : 'Resume stream'}
          </button>
          <button
            onClick={() => setHistory(OSCILLATING_HISTORY)}
            style={{
              padding: '6px 12px',
              'border-radius': '4px',
              border: '1px solid var(--border-interactive)',
              background: 'var(--surface-card)',
              cursor: 'pointer',
            }}
          >
            Reset
          </button>
          <span style={{ 'font-size': '12px', color: 'var(--text-secondary)' }}>
            Latest sample:{' '}
            <strong>{(history()[history().length - 1] ?? 0).toFixed(1)} tok/s</strong>
          </span>
        </div>

        <div style={{ 'margin-top': '12px', 'font-size': '11px', color: 'var(--text-muted)' }}>
          One new rate sample appended each second. The sparkline always shows the 16 most recent
          samples; older ones drop off the left.
        </div>
      </div>
    );
  },
  parameters: {
    docs: {
      description: {
        story:
          'A live demo of the nearTarget sparkline as new samples stream in. Watch the line shift left as fresh data arrives — exactly how the production icon will behave when wired to the SSE feed.',
      },
    },
  },
};

// ---------------------------------------------------------------------------
// Story: per-state focused views (deep links into Storybook for each one)
// ---------------------------------------------------------------------------

function makeFocusedStory(state: ActivityState, description: string): Story {
  return {
    name: state,
    render: () => (
      <div style={{ padding: '24px' }}>
        <SplitBackground>
          <div
            style={{
              display: 'flex',
              'align-items': 'center',
              'justify-content': 'center',
              gap: '64px',
              padding: '32px 16px',
            }}
          >
            <TrayIcon activity={STATE_FIXTURES[state]} nowMs={FIXED_NOW} size={22} animated />
            <TrayIcon activity={STATE_FIXTURES[state]} nowMs={FIXED_NOW} size={128} animated />
          </div>
        </SplitBackground>
        <div style={{ 'margin-top': '16px', 'font-size': '12px', color: 'var(--text-secondary)' }}>
          <TrayIconStateLabel activity={STATE_FIXTURES[state]} nowMs={FIXED_NOW} />
        </div>
      </div>
    ),
    parameters: { docs: { description: { story: description } } },
  };
}

export const State_idleFresh = makeFocusedStory(
  'idleFresh',
  'Just went idle (<2 min). Red-orange + 1500ms pulse — urgent enough to make the user notice they may have stopped without intending to.',
);
export const State_idleSettling = makeFocusedStory(
  'idleSettling',
  'Idle for 2–10 min. Amber + 2500ms pulse — relaxing toward calm but still visible.',
);
export const State_idleCalm = makeFocusedStory(
  'idleCalm',
  'Idle for 10+ min. Quiet gray, static — the user clearly walked away. We do not nag.',
);
export const State_stalled = makeFocusedStory(
  'stalled',
  'Active agents producing no tokens. Pure red + 1300ms pulse (most pronounced animation in the system).',
);
export const State_low = makeFocusedStory('low', '<25% of target. Orange + 1700ms pulse.');
export const State_belowTarget = makeFocusedStory(
  'belowTarget',
  '25–75% of target. Yellow + 2200ms pulse.',
);
export const State_nearTarget = makeFocusedStory(
  'nearTarget',
  '75–125% of target. Green, **static (calm)**, with a sparkline of recent rate history. The reward state.',
);
export const State_aboveTarget = makeFocusedStory(
  'aboveTarget',
  '>125% of target. Blue + 3500ms gentle celebratory breathing.',
);
