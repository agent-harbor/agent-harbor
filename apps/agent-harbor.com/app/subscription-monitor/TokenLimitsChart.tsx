/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

const subscriptions = [
  { name: 'Claude Pro', color: '#8ff5ff' },
  { name: 'Claude Max', color: '#00deec' },
  { name: 'Codex Go', color: '#ac89ff' },
  { name: 'Codex Plus', color: '#874cff' },
  { name: 'Codex Pro', color: '#7000ff' },
  { name: 'Cursor Pro', color: '#65afff' },
  { name: 'Cursor Ultra', color: '#4aa2f9' },
  { name: 'Copilot Pro', color: '#ff716c' },
  { name: 'Gemini Pro', color: '#00eefc' },
];

const timeLabels = ["Dec '25", 'Jan', 'Feb', 'Mar', 'Apr', 'May'];

// Token limits (raw token counts). Log scale, max 10M.
// Stochastic patterns: some decline, some V-shape, some spike then settle.
const data: Record<string, number[]> = {
  'Claude Pro': [500_000, 400_000, 350_000, 450_000, 600_000, 550_000],
  'Claude Max': [2_000_000, 3_500_000, 3_000_000, 4_000_000, 5_000_000, 7_000_000],
  'Codex Go': [100_000, 120_000, 80_000, 90_000, 110_000, 100_000],
  'Codex Plus': [800_000, 600_000, 500_000, 450_000, 700_000, 900_000],
  'Codex Pro': [3_000_000, 2_500_000, 2_000_000, 1_500_000, 1_800_000, 2_200_000],
  'Cursor Pro': [200_000, 250_000, 400_000, 350_000, 300_000, 280_000],
  'Cursor Ultra': [5_000_000, 6_000_000, 4_500_000, 7_000_000, 8_000_000, 10_000_000],
  'Copilot Pro': [1_000_000, 1_200_000, 800_000, 600_000, 900_000, 1_100_000],
  'Gemini Pro': [1_500_000, 2_000_000, 2_500_000, 2_200_000, 1_800_000, 3_000_000],
};

const minLog = Math.log10(50_000); // ~4.7
const maxLog = Math.log10(10_000_000); // 7

const yTicks = [100_000, 500_000, 1_000_000, 5_000_000, 10_000_000];

function formatTokens(n: number) {
  if (n >= 1_000_000) return `${n / 1_000_000}M`;
  if (n >= 1_000) return `${n / 1_000}K`;
  return String(n);
}

const chartWidth = 700;
const chartHeight = 280;

function toY(val: number) {
  const logVal = Math.log10(Math.max(val, 50_000));
  const pct = (logVal - minLog) / (maxLog - minLog);
  return chartHeight - pct * chartHeight;
}

function buildPath(points: number[]) {
  const stepX = chartWidth / (points.length - 1);
  return points.map((val, i) => `${i === 0 ? 'M' : 'L'}${i * stepX},${toY(val)}`).join(' ');
}

export default function TokenLimitsChart() {
  return (
    <section className="mb-12 bg-surface-container-low rounded-xl overflow-hidden border border-outline-variant/10 shadow-[0px_20px_40px_rgba(0,0,0,0.2)]">
      <div className="p-6 border-b border-outline-variant/10 flex items-center gap-3 bg-surface-container">
        <span className="material-symbols-outlined text-secondary">toll</span>
        <h3 className="font-headline text-xl font-semibold">Token Limits Over Time</h3>
      </div>
      <div className="p-8">
        {/* Legend */}
        <div className="flex flex-wrap gap-4 mb-6">
          {subscriptions.map(sub => (
            <div key={sub.name} className="flex items-center gap-2">
              <div className="w-3 h-[2px] rounded-full" style={{ backgroundColor: sub.color }} />
              <span className="font-label text-xs text-on-surface-variant">{sub.name}</span>
            </div>
          ))}
        </div>
        {/* Chart */}
        <div className="overflow-x-auto">
          <div className="min-w-[750px]">
            <svg
              viewBox={`-60 -10 ${chartWidth + 80} ${chartHeight + 50}`}
              className="w-full h-auto"
              preserveAspectRatio="xMidYMid meet"
            >
              {/* Y-axis grid lines and labels (log scale) */}
              {yTicks.map(tick => {
                const y = toY(tick);
                return (
                  <g key={tick}>
                    <line
                      x1={0}
                      y1={y}
                      x2={chartWidth}
                      y2={y}
                      stroke="var(--color-outline-variant)"
                      strokeOpacity={0.15}
                    />
                    <text
                      x={-10}
                      y={y + 4}
                      textAnchor="end"
                      className="fill-on-surface-variant font-label"
                      fontSize={11}
                    >
                      {formatTokens(tick)}
                    </text>
                  </g>
                );
              })}
              {/* X-axis labels */}
              {timeLabels.map((label, i) => {
                const x = (i / (timeLabels.length - 1)) * chartWidth;
                return (
                  <g key={label}>
                    <text
                      x={x}
                      y={chartHeight + 20}
                      textAnchor="middle"
                      className="fill-on-surface-variant font-label"
                      fontSize={11}
                    >
                      {label}
                    </text>
                    {i === 0 && (
                      <text
                        x={x}
                        y={chartHeight + 34}
                        textAnchor="middle"
                        className="fill-on-surface-variant font-label"
                        fontSize={10}
                      >
                        2025
                      </text>
                    )}
                    {i === 1 && (
                      <text
                        x={x}
                        y={chartHeight + 34}
                        textAnchor="middle"
                        className="fill-on-surface-variant font-label"
                        fontSize={10}
                      >
                        2026
                      </text>
                    )}
                  </g>
                );
              })}
              {/* Lines */}
              {subscriptions.map(sub => (
                <path
                  key={sub.name}
                  d={buildPath(data[sub.name])}
                  fill="none"
                  stroke={sub.color}
                  strokeWidth={2}
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  opacity={0.85}
                />
              ))}
            </svg>
          </div>
        </div>
      </div>
    </section>
  );
}
