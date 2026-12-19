/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Pure verifiable provenance data extraction, terminal plain-text extraction,
 * SHA-256 integrity hashing, and clipboard helpers powering the Provenance
 * Inspector side drawer (`ICSR-AREQ9`).
 */

import { extractPlainText, type TerminalCellGrid } from '../codec/ahcf';
import type {
  CommitEntry,
  EventSeverity,
  HostEntry,
  MilestoneEntry,
  RedactionMetadata,
  ReplayManifest,
  SemanticEventKind,
  SessionEntry,
  SessionExitStatus,
  SessionRole,
} from '../codec/manifest';
import { classifyEventPin } from './scrubber-model';

export interface ProvenanceRelatedSession {
  readonly sessionId: string;
  readonly role: SessionRole;
  readonly milestone: string;
  readonly host: string;
  readonly exitStatus: SessionExitStatus;
}

export interface ProvenanceCommitItem {
  readonly sha: string;
  readonly shortSha: string;
  readonly branch: string;
  readonly messageSummary: string;
  readonly tsMs: number;
  readonly commitUrl: string | null;
}

export interface ProvenanceEventItem {
  readonly index: number;
  readonly tsMs: number;
  readonly kind: SemanticEventKind;
  readonly label: string;
  readonly severity: EventSeverity;
  readonly anchorByte: number | null;
  readonly color: string;
  readonly secondaryColor?: string;
  /** True when `event.ts_ms <= globalTimeMs`. */
  readonly occurred: boolean;
}

export interface ProvenanceTimingInfo {
  readonly startedAtMs: number;
  readonly endedAtMs: number;
  readonly durationMs: number;
  readonly rawStartedAtMs: number;
  readonly rawEndedAtMs: number;
  readonly clockSkewMs: number;
  readonly clockSkewApplied: boolean;
}

export interface ProvenanceRedactionAudit {
  readonly applied: boolean;
  readonly rulesSha256: string;
  readonly counts: Readonly<Record<string, number>>;
  readonly totalRedacted: number;
}

export interface ProvenanceIntegrityInfo {
  readonly sourceAhrFilename: string;
  readonly sourceAhrSha256: string;
  readonly downloadUrl: string | null;
  readonly taskDetailsUrl: string | null;
  readonly redaction: ProvenanceRedactionAudit;
}

export interface ProvenanceSnapshot {
  readonly sessionId: string;
  readonly hostId: string;
  readonly hostLabel: string;
  readonly agent: string;
  readonly role: SessionRole;
  readonly milestoneId: string;
  readonly milestoneTitle: string;
  readonly milestoneColor: string;
  readonly repo: string;
  readonly exitStatus: SessionExitStatus;
  readonly initialCols: number;
  readonly initialRows: number;
  readonly parent: ProvenanceRelatedSession | null;
  readonly children: readonly ProvenanceRelatedSession[];
  readonly timing: ProvenanceTimingInfo;
  readonly commits: readonly ProvenanceCommitItem[];
  readonly events: readonly ProvenanceEventItem[];
  readonly terminalText: string;
  readonly terminalGridTsMs: number | null;
  readonly terminalLineCount: number;
  readonly integrity: ProvenanceIntegrityInfo;
}

export interface BuildProvenanceOptions {
  /** Optional base URL or builder for raw `.ahr` inspect/download link when `source_ahr.download_url` is null. */
  readonly resolveAhrUrl?: (session: SessionEntry) => string | null;
  /** Optional WebUI base path or builder for Task Details link (e.g. `/tasks/{session_id}`). */
  readonly resolveTaskDetailsUrl?: (session: SessionEntry) => string | null;
  /** Optional custom commit URL builder. */
  readonly resolveCommitUrl?: (repo: string, commit: CommitEntry) => string | null;
}

export interface ClipboardLike {
  writeText(text: string): Promise<void>;
}

/**
 * Derive an HTTPS commit link for standard repository identifiers like
 * `github.com/org/repo` or `https://github.com/org/repo`.
 */
export function buildDefaultCommitUrl(repo: string, commit: CommitEntry): string | null {
  const trimmed = repo.trim().replace(/\.git$/, '');
  if (trimmed.length === 0 || commit.sha.length === 0) return null;
  if (trimmed.startsWith('https://') || trimmed.startsWith('http://')) {
    return `${trimmed.replace(/\/+$/, '')}/commit/${commit.sha}`;
  }
  if (/^[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}\/[^/\s]+\/[^/\s]+/.test(trimmed)) {
    return `https://${trimmed.replace(/\/+$/, '')}/commit/${commit.sha}`;
  }
  return null;
}

function summarizeRedaction(redaction: RedactionMetadata): ProvenanceRedactionAudit {
  let totalRedacted = 0;
  for (const val of Object.values(redaction.counts)) {
    totalRedacted += val;
  }
  return {
    applied: redaction.applied,
    rulesSha256: redaction.rules_sha256,
    counts: { ...redaction.counts },
    totalRedacted,
  };
}

function toRelatedSession(s: SessionEntry): ProvenanceRelatedSession {
  return {
    sessionId: s.session_id,
    role: s.role,
    milestone: s.milestone,
    host: s.host,
    exitStatus: s.exit_status,
  };
}

/**
 * Build a complete, deterministic `ProvenanceSnapshot` for `sessionId` at
 * `globalTimeMs`, extracting exact visible plain text from `cellGrid` via
 * `extractPlainText`. Returns `null` if `sessionId` is not in `manifest`.
 */
export function buildProvenanceSnapshot(
  manifest: ReplayManifest,
  sessionId: string,
  globalTimeMs: number,
  cellGrid: TerminalCellGrid | null = null,
  options: BuildProvenanceOptions = {},
): ProvenanceSnapshot | null {
  const session = manifest.sessions.find(s => s.session_id === sessionId);
  if (!session) return null;

  const hostEntry: HostEntry | undefined = manifest.hosts.find(h => h.id === session.host);
  const milestoneEntry: MilestoneEntry | undefined = manifest.milestones.find(
    m => m.id === session.milestone,
  );

  const parentSession = session.parent_session_id
    ? (manifest.sessions.find(s => s.session_id === session.parent_session_id) ?? null)
    : null;

  const children = manifest.sessions
    .filter(s => s.parent_session_id === session.session_id)
    .sort((a, b) => a.started_at_ms - b.started_at_ms || a.session_id.localeCompare(b.session_id))
    .map(toRelatedSession);

  const inferredSkew = session.started_at_ms - session.raw_started_at_ms;
  const clockSkewMs = hostEntry ? hostEntry.clock_skew_ms : inferredSkew;

  const resolveCommit = options.resolveCommitUrl ?? buildDefaultCommitUrl;
  const commits: ProvenanceCommitItem[] = session.commits
    .slice()
    .sort((a, b) => a.ts_ms - b.ts_ms || a.sha.localeCompare(b.sha))
    .map(c => ({
      sha: c.sha,
      shortSha: c.short_sha || c.sha.slice(0, 7),
      branch: c.branch,
      messageSummary: c.message_summary,
      tsMs: c.ts_ms,
      commitUrl: resolveCommit(session.repo, c),
    }));

  const events: ProvenanceEventItem[] = session.events
    .slice()
    .sort((a, b) => a.ts_ms - b.ts_ms)
    .map((ev, index) => {
      const classified = classifyEventPin(ev.kind);
      return {
        index,
        tsMs: ev.ts_ms,
        kind: ev.kind,
        label: ev.label,
        severity: ev.severity,
        anchorByte: ev.anchor_byte ?? null,
        color: classified.color,
        ...(classified.secondaryColor ? { secondaryColor: classified.secondaryColor } : {}),
        occurred: ev.ts_ms <= globalTimeMs,
      };
    });

  const terminalText = cellGrid ? extractPlainText(cellGrid) : '';
  const terminalLineCount = cellGrid ? cellGrid.rows : 0;

  const downloadUrl = session.source_ahr.download_url ?? options.resolveAhrUrl?.(session) ?? null;
  const taskDetailsUrl = options.resolveTaskDetailsUrl?.(session) ?? null;

  return {
    sessionId: session.session_id,
    hostId: session.host,
    hostLabel: hostEntry?.label ?? session.host,
    agent: session.agent,
    role: session.role,
    milestoneId: session.milestone,
    milestoneTitle: milestoneEntry?.title ?? session.milestone,
    milestoneColor: milestoneEntry?.color ?? '#3B82F6',
    repo: session.repo,
    exitStatus: session.exit_status,
    initialCols: session.initial_cols,
    initialRows: session.initial_rows,
    parent: parentSession ? toRelatedSession(parentSession) : null,
    children,
    timing: {
      startedAtMs: session.started_at_ms,
      endedAtMs: session.ended_at_ms,
      durationMs: Math.max(0, session.ended_at_ms - session.started_at_ms),
      rawStartedAtMs: session.raw_started_at_ms,
      rawEndedAtMs: session.raw_ended_at_ms,
      clockSkewMs,
      clockSkewApplied: clockSkewMs !== 0,
    },
    commits,
    events,
    terminalText,
    terminalGridTsMs: cellGrid ? cellGrid.tsMs : null,
    terminalLineCount,
    integrity: {
      sourceAhrFilename: session.source_ahr.filename,
      sourceAhrSha256: session.source_ahr.sha256,
      downloadUrl,
      taskDetailsUrl,
      redaction: summarizeRedaction(manifest.redaction),
    },
  };
}

/**
 * Compute lowercase hexadecimal SHA-256 integrity hash of UTF-8 plain text
 * (uses WebCrypto `crypto.subtle.digest('SHA-256', ...)`).
 */
export async function computePlainTextSha256(text: string): Promise<string> {
  const bytes = new TextEncoder().encode(text);
  const digest = await crypto.subtle.digest('SHA-256', bytes as Uint8Array<ArrayBuffer>);
  const arr = new Uint8Array(digest);
  let hex = '';
  for (let i = 0; i < arr.length; i++) {
    hex += arr[i]!.toString(16).padStart(2, '0');
  }
  return hex;
}

/**
 * Extract exact plain text from the decoded VT `TerminalCellGrid` via
 * `extractPlainText` and write it to `clipboard` (defaulting to
 * `navigator.clipboard`). Returns the copied string.
 */
export async function copyProvenanceTerminalText(
  cellGrid: TerminalCellGrid,
  clipboard?: ClipboardLike,
): Promise<string> {
  const plainText = extractPlainText(cellGrid);
  const target = clipboard ?? (typeof navigator !== 'undefined' ? navigator.clipboard : undefined);
  if (target && typeof target.writeText === 'function') {
    await target.writeText(plainText);
  }
  return plainText;
}

/** Format a duration in milliseconds into compact human-readable form (e.g. `1m 03s`, `420ms`). */
export function formatDurationMs(durationMs: number): string {
  const clamped = Math.max(0, Math.round(durationMs));
  if (clamped < 1000) return `${clamped}ms`;
  const totalSec = Math.floor(clamped / 1000);
  const hours = Math.floor(totalSec / 3600);
  const mins = Math.floor((totalSec % 3600) / 60);
  const secs = totalSec % 60;
  if (hours > 0)
    return `${hours}h ${String(mins).padStart(2, '0')}m ${String(secs).padStart(2, '0')}s`;
  if (mins > 0) return `${mins}m ${String(secs).padStart(2, '0')}s`;
  return `${(clamped / 1000).toFixed(1)}s`;
}

/** Format a Unix epoch millisecond timestamp as ISO-8601 UTC string (`HH:MM:SS.mmmZ`). */
export function formatUtcClock(epochMs: number): string {
  if (!Number.isFinite(epochMs)) return '—';
  const d = new Date(epochMs);
  return d.toISOString().replace('T', ' ').replace('Z', ' UTC');
}
