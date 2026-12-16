/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Verifiable Provenance Inspector side drawer (`ICSR-AREQ9`):
 * Dark slate slide-over panel displaying exact session metadata, host/agent/role/milestone,
 * clickable parent/child navigation, synchronized timing with clock-skew disclosure,
 * git commits, clickable timeline events, exact plain-text copy from the current VT
 * cell grid (`extractPlainText`), SHA-256 integrity hash, redaction audit, and raw `.ahr`
 * / WebUI Task Details links.
 */

import { For, Show, createEffect, createSignal, type JSX } from 'solid-js';

import type { TerminalCellGrid } from '../codec/ahcf';
import {
  computePlainTextSha256,
  copyProvenanceTerminalText,
  formatDurationMs,
  formatUtcClock,
  type ProvenanceSnapshot,
} from './provenance-drawer';
import { formatReplayTimestamp } from './scrubber-model';

export interface ProvenanceDrawerProps {
  open: boolean;
  snapshot: ProvenanceSnapshot | null;
  manifestStartMs: number;
  cellGrid: TerminalCellGrid | null;
  onClose: () => void;
  onSeek: (tsMs: number) => void;
  onSelectSession: (sessionId: string) => void;
}

const ROLE_COLORS: Record<string, string> = {
  manager: '#A855F7',
  coord: '#38BDF8',
  impl: '#3B82F6',
  review: '#10B981',
  supervisor: '#F59E0B',
};

export function ProvenanceDrawer(props: ProvenanceDrawerProps): JSX.Element {
  const [copiedText, setCopiedText] = createSignal(false);
  const [copiedSha, setCopiedSha] = createSignal<string | null>(null);
  const [gridTextSha256, setGridTextSha256] = createSignal<string | null>(null);

  createEffect(() => {
    const snap = props.snapshot;
    if (!snap || snap.terminalText.length === 0) {
      setGridTextSha256(null);
      return;
    }
    let cancelled = false;
    void computePlainTextSha256(snap.terminalText)
      .then(hash => {
        if (!cancelled) setGridTextSha256(hash);
      })
      .catch(() => {
        if (!cancelled) setGridTextSha256(null);
      });
    return () => {
      cancelled = true;
    };
  });

  const handleCopyTerminal = async (): Promise<void> => {
    const grid = props.cellGrid;
    if (grid) {
      await copyProvenanceTerminalText(grid);
    } else if (props.snapshot && typeof navigator !== 'undefined' && navigator.clipboard) {
      await navigator.clipboard.writeText(props.snapshot.terminalText);
    }
    setCopiedText(true);
    setTimeout(() => setCopiedText(false), 1800);
  };

  const handleCopyCommitSha = async (sha: string): Promise<void> => {
    if (typeof navigator !== 'undefined' && navigator.clipboard) {
      await navigator.clipboard.writeText(sha);
    }
    setCopiedSha(sha);
    setTimeout(() => setCopiedSha(prev => (prev === sha ? null : prev)), 1500);
  };

  return (
    <Show when={props.open && props.snapshot}>
      {snap => (
        <aside
          data-testid="ah-provenance-drawer"
          aria-label="Session Provenance Inspector"
          style={{
            position: 'fixed',
            top: '16px',
            right: '16px',
            bottom: '112px',
            width: '390px',
            'max-width': 'calc(100vw - 32px)',
            background: 'rgba(15, 23, 42, 0.96)',
            'backdrop-filter': 'blur(14px)',
            border: '1px solid #334155',
            'border-radius': '12px',
            color: '#E2E8F0',
            'font-family': '"JetBrains Mono", "Geist Mono", ui-monospace, monospace',
            'font-size': '12px',
            display: 'flex',
            'flex-direction': 'column',
            overflow: 'hidden',
            'box-shadow': '0 16px 40px rgba(2, 6, 23, 0.72)',
            'z-index': '40',
          }}
        >
          {/* Header */}
          <div
            style={{
              display: 'flex',
              'align-items': 'center',
              'justify-content': 'space-between',
              padding: '12px 14px',
              background: '#1E293B',
              'border-bottom': '1px solid #334155',
            }}
          >
            <div style={{ display: 'flex', 'align-items': 'center', gap: '8px', 'min-width': '0' }}>
              <span
                style={{
                  background: ROLE_COLORS[snap().role] ?? '#3B82F6',
                  color: '#090D16',
                  'font-weight': '700',
                  'font-size': '10px',
                  'text-transform': 'uppercase',
                  padding: '2px 6px',
                  'border-radius': '4px',
                }}
              >
                {snap().role}
              </span>
              <span
                data-testid="ah-provenance-session-id"
                style={{
                  'font-weight': '700',
                  color: '#F8FAFC',
                  overflow: 'hidden',
                  'text-overflow': 'ellipsis',
                  'white-space': 'nowrap',
                }}
              >
                {snap().sessionId}
              </span>
            </div>
            <button
              type="button"
              data-testid="ah-provenance-close"
              onClick={() => props.onClose()}
              title="Close inspector (Esc)"
              style={{
                background: 'transparent',
                border: '1px solid #475569',
                color: '#CBD5E1',
                'border-radius': '6px',
                padding: '2px 8px',
                cursor: 'pointer',
                'font-family': 'inherit',
                'font-size': '11px',
              }}
            >
              Esc
            </button>
          </div>

          {/* Scrollable Body */}
          <div
            style={{
              flex: '1',
              'overflow-y': 'auto',
              padding: '12px 14px',
              display: 'flex',
              'flex-direction': 'column',
              gap: '14px',
            }}
          >
            {/* Identity metadata */}
            <section style={sectionCardStyle}>
              <div style={sectionTitleStyle}>SESSION IDENTITY</div>
              <div style={kvGridStyle}>
                <span style={kvLabelStyle}>Host</span>
                <span>
                  {snap().hostLabel} <span style={{ color: '#64748B' }}>({snap().hostId})</span>
                </span>

                <span style={kvLabelStyle}>Agent</span>
                <span>{snap().agent}</span>

                <span style={kvLabelStyle}>Milestone</span>
                <span style={{ color: snap().milestoneColor, 'font-weight': '600' }}>
                  {snap().milestoneId} · {snap().milestoneTitle}
                </span>

                <span style={kvLabelStyle}>Repo</span>
                <span style={{ 'word-break': 'break-all' }}>{snap().repo}</span>

                <span style={kvLabelStyle}>Terminal</span>
                <span>
                  {snap().initialCols}×{snap().initialRows} · status: {snap().exitStatus}
                </span>
              </div>

              {/* Parent / Child lineage pills */}
              <Show when={snap().parent || snap().children.length > 0}>
                <div
                  style={{ 'margin-top': '8px', display: 'flex', 'flex-wrap': 'wrap', gap: '5px' }}
                >
                  <Show when={snap().parent}>
                    {parent => (
                      <button
                        type="button"
                        onClick={() => props.onSelectSession(parent().sessionId)}
                        style={lineagePillStyle}
                      >
                        ↑ parent: {parent().sessionId}
                      </button>
                    )}
                  </Show>
                  <For each={snap().children}>
                    {child => (
                      <button
                        type="button"
                        onClick={() => props.onSelectSession(child.sessionId)}
                        style={lineagePillStyle}
                      >
                        ↓ {child.sessionId} ({child.role})
                      </button>
                    )}
                  </For>
                </div>
              </Show>
            </section>

            {/* Synchronized Timing */}
            <section style={sectionCardStyle}>
              <div style={sectionTitleStyle}>SYNCHRONIZED TIMING</div>
              <div style={kvGridStyle}>
                <span style={kvLabelStyle}>Window</span>
                <span>
                  {formatReplayTimestamp(snap().timing.startedAtMs, props.manifestStartMs)} →{' '}
                  {formatReplayTimestamp(snap().timing.endedAtMs, props.manifestStartMs)} (
                  {formatDurationMs(snap().timing.durationMs)})
                </span>

                <span style={kvLabelStyle}>UTC Start</span>
                <span>{formatUtcClock(snap().timing.startedAtMs)}</span>

                <span style={kvLabelStyle}>Clock Skew</span>
                <span
                  title={`Raw start: ${formatUtcClock(snap().timing.rawStartedAtMs)}`}
                  style={{ color: snap().timing.clockSkewApplied ? '#FBBF24' : '#94A3B8' }}
                >
                  {snap().timing.clockSkewMs >= 0 ? '+' : ''}
                  {snap().timing.clockSkewMs} ms
                  {snap().timing.clockSkewApplied ? ' (normalized)' : ' (anchor)'}
                </span>
              </div>
            </section>

            {/* Git Commits */}
            <section style={sectionCardStyle}>
              <div style={sectionTitleStyle}>GIT COMMITS ({snap().commits.length})</div>
              <Show
                when={snap().commits.length > 0}
                fallback={<div style={{ color: '#64748B' }}>No attributed commits</div>}
              >
                <div style={{ display: 'flex', 'flex-direction': 'column', gap: '6px' }}>
                  <For each={snap().commits}>
                    {commit => (
                      <div
                        style={{
                          background: '#090D16',
                          border: '1px solid #1E293B',
                          'border-radius': '6px',
                          padding: '7px 8px',
                        }}
                      >
                        <div
                          style={{
                            display: 'flex',
                            'align-items': 'center',
                            'justify-content': 'space-between',
                            gap: '6px',
                          }}
                        >
                          <button
                            type="button"
                            onClick={() => props.onSeek(commit.tsMs)}
                            title="Seek timeline to commit timestamp"
                            style={{
                              background: 'transparent',
                              border: 'none',
                              padding: '0',
                              color: '#C084FC',
                              'font-weight': '700',
                              cursor: 'pointer',
                              'font-family': 'inherit',
                            }}
                          >
                            {commit.shortSha}
                          </button>
                          <div style={{ display: 'flex', gap: '6px', 'align-items': 'center' }}>
                            <button
                              type="button"
                              onClick={() => void handleCopyCommitSha(commit.sha)}
                              style={tinyActionStyle}
                            >
                              {copiedSha() === commit.sha ? 'Copied' : 'SHA'}
                            </button>
                            <Show when={commit.commitUrl}>
                              {url => (
                                <a
                                  href={url()}
                                  target="_blank"
                                  rel="noopener noreferrer"
                                  style={{
                                    color: '#38BDF8',
                                    'text-decoration': 'none',
                                    'font-size': '11px',
                                  }}
                                >
                                  Diff ↗
                                </a>
                              )}
                            </Show>
                          </div>
                        </div>
                        <div style={{ color: '#CBD5E1', 'margin-top': '3px' }}>
                          {commit.messageSummary}
                        </div>
                        <div style={{ color: '#64748B', 'font-size': '10px', 'margin-top': '2px' }}>
                          {commit.branch} ·{' '}
                          {formatReplayTimestamp(commit.tsMs, props.manifestStartMs)}
                        </div>
                      </div>
                    )}
                  </For>
                </div>
              </Show>
            </section>

            {/* Clickable Timeline Events */}
            <section style={sectionCardStyle}>
              <div style={sectionTitleStyle}>TIMELINE EVENTS ({snap().events.length})</div>
              <Show
                when={snap().events.length > 0}
                fallback={<div style={{ color: '#64748B' }}>No recorded events</div>}
              >
                <div style={{ display: 'flex', 'flex-direction': 'column', gap: '4px' }}>
                  <For each={snap().events}>
                    {ev => (
                      <button
                        type="button"
                        data-testid={`ah-provenance-event-${ev.index}`}
                        onClick={() => props.onSeek(ev.tsMs)}
                        style={{
                          display: 'flex',
                          'align-items': 'flex-start',
                          gap: '8px',
                          width: '100%',
                          'text-align': 'left',
                          background: ev.occurred ? '#0F172A' : '#090D16',
                          border: `1px solid ${ev.occurred ? '#334155' : '#1E293B'}`,
                          'border-radius': '6px',
                          padding: '6px 8px',
                          color: '#E2E8F0',
                          cursor: 'pointer',
                          'font-family': 'inherit',
                          'font-size': '11px',
                        }}
                      >
                        <span
                          style={{
                            width: '8px',
                            height: '8px',
                            'border-radius': '9999px',
                            'margin-top': '4px',
                            'flex-shrink': '0',
                            background: ev.secondaryColor
                              ? `linear-gradient(135deg, ${ev.color} 50%, ${ev.secondaryColor} 50%)`
                              : ev.color,
                          }}
                        />
                        <div style={{ flex: '1', 'min-width': '0' }}>
                          <div style={{ color: '#F1F5F9' }}>{ev.label}</div>
                          <div style={{ color: '#64748B', 'font-size': '10px' }}>
                            {ev.kind} · {formatReplayTimestamp(ev.tsMs, props.manifestStartMs)}
                          </div>
                        </div>
                      </button>
                    )}
                  </For>
                </div>
              </Show>
            </section>

            {/* Terminal Plain-Text Copy & Verifiable Integrity */}
            <section style={sectionCardStyle}>
              <div
                style={{
                  display: 'flex',
                  'align-items': 'center',
                  'justify-content': 'space-between',
                  'margin-bottom': '8px',
                }}
              >
                <span style={sectionTitleStyle}>VT SNAPSHOT &amp; INTEGRITY</span>
                <button
                  type="button"
                  data-testid="ah-copy-terminal-text"
                  onClick={() => void handleCopyTerminal()}
                  style={{
                    background: copiedText() ? '#059669' : '#2563EB',
                    color: '#FFFFFF',
                    border: 'none',
                    'border-radius': '5px',
                    padding: '4px 9px',
                    cursor: 'pointer',
                    'font-family': 'inherit',
                    'font-size': '11px',
                    'font-weight': '600',
                  }}
                >
                  {copiedText() ? 'Copied VT Text' : 'Copy Terminal Text'}
                </button>
              </div>

              <pre
                data-testid="ah-provenance-terminal-preview"
                style={{
                  background: '#090D16',
                  border: '1px solid #1E293B',
                  'border-radius': '6px',
                  padding: '8px',
                  margin: '0 0 8px 0',
                  'max-height': '120px',
                  overflow: 'auto',
                  'font-size': '10px',
                  'line-height': '1.35',
                  color: '#CBD5E1',
                  'white-space': 'pre',
                }}
              >
                {snap().terminalText || '(No Close-LOD VT frame loaded at current timestamp)'}
              </pre>

              <div style={kvGridStyle}>
                <span style={kvLabelStyle}>.ahr File</span>
                <span>{snap().integrity.sourceAhrFilename}</span>

                <span style={kvLabelStyle}>SHA-256</span>
                <span
                  data-testid="ah-provenance-sha256"
                  style={{ 'word-break': 'break-all', color: '#34D399' }}
                >
                  {snap().integrity.sourceAhrSha256}
                </span>

                <Show when={gridTextSha256()}>
                  {hash => (
                    <>
                      <span style={kvLabelStyle}>Grid Hash</span>
                      <span
                        style={{ 'word-break': 'break-all', color: '#94A3B8', 'font-size': '10px' }}
                      >
                        {hash()}
                      </span>
                    </>
                  )}
                </Show>

                <span style={kvLabelStyle}>Redaction</span>
                <span>
                  {snap().integrity.redaction.applied
                    ? `Applied (${snap().integrity.redaction.totalRedacted} items)`
                    : 'Not applied'}
                </span>
              </div>

              {/* Raw .ahr download / WebUI task details links */}
              <div
                style={{ display: 'flex', gap: '8px', 'margin-top': '10px', 'flex-wrap': 'wrap' }}
              >
                <Show when={snap().integrity.downloadUrl}>
                  {url => (
                    <a
                      href={url()}
                      download={snap().integrity.sourceAhrFilename}
                      data-testid="ah-download-ahr-link"
                      style={linkBtnStyle}
                    >
                      Inspect / Download .ahr ↗
                    </a>
                  )}
                </Show>
                <Show when={snap().integrity.taskDetailsUrl}>
                  {url => (
                    <a
                      href={url()}
                      data-testid="ah-task-details-link"
                      style={{ ...linkBtnStyle, background: '#1D4ED8', 'border-color': '#3B82F6' }}
                    >
                      Open Task Details ↗
                    </a>
                  )}
                </Show>
              </div>
            </section>
          </div>
        </aside>
      )}
    </Show>
  );
}

const sectionCardStyle: JSX.CSSProperties = {
  background: 'rgba(30, 41, 59, 0.55)',
  border: '1px solid #334155',
  'border-radius': '8px',
  padding: '10px',
};

const sectionTitleStyle: JSX.CSSProperties = {
  'font-size': '10px',
  'font-weight': '700',
  'letter-spacing': '0.08em',
  color: '#94A3B8',
  'margin-bottom': '6px',
};

const kvGridStyle: JSX.CSSProperties = {
  display: 'grid',
  'grid-template-columns': '84px 1fr',
  gap: '4px 8px',
  'align-items': 'baseline',
};

const kvLabelStyle: JSX.CSSProperties = {
  color: '#64748B',
  'font-size': '11px',
};

const lineagePillStyle: JSX.CSSProperties = {
  background: '#0F172A',
  color: '#93C5FD',
  border: '1px solid #334155',
  'border-radius': '9999px',
  padding: '2px 8px',
  cursor: 'pointer',
  'font-family': 'inherit',
  'font-size': '11px',
};

const tinyActionStyle: JSX.CSSProperties = {
  background: '#1E293B',
  color: '#CBD5E1',
  border: '1px solid #334155',
  'border-radius': '4px',
  padding: '1px 6px',
  cursor: 'pointer',
  'font-family': 'inherit',
  'font-size': '10px',
};

const linkBtnStyle: JSX.CSSProperties = {
  display: 'inline-block',
  background: '#1E293B',
  color: '#F8FAFC',
  border: '1px solid #475569',
  'border-radius': '6px',
  padding: '5px 10px',
  'text-decoration': 'none',
  'font-size': '11px',
  'font-weight': '600',
};
