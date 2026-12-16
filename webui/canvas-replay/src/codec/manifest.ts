/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Parser and strict TypeScript schema for `replay-manifest.json` (schema v1),
 * matching `specs/Infinite-Canvas-Session-Replay.md` §4.3.
 */

export type SessionRole = 'manager' | 'coord' | 'impl' | 'review' | 'supervisor';

export type ContainerMode = 'directory' | 'single-file' | 'single_file' | 'ahrc';

export type CompressionKind = 'none' | 'zstd' | 'gzip' | 'deflate' | 'brotli';

export type EventSeverity = 'info' | 'warning' | 'error' | 'success';

export type SemanticEventKind =
  | 'inbox_decision'
  | 'anti_halting_recovery'
  | 'overload_hold'
  | 'test_pass'
  | 'test_fail'
  | 'commit'
  | 'snapshot'
  | 'error'
  | 'milestone_done'
  | (string & {});

export type SessionExitStatus = 'running' | 'completed' | 'error' | 'cancelled' | (string & {});

export interface TimeRange {
  start_ms: number;
  end_ms: number;
  duration_ms: number;
}

export interface ContainerMetadata {
  mode: ContainerMode;
  compression: CompressionKind;
  chunk_duration_ms: number;
}

export interface RedactionMetadata {
  applied: boolean;
  rules_sha256: string;
  counts: Record<string, number>;
}

export interface HostEntry {
  id: string;
  label: string;
  clock_skew_ms: number;
}

export interface MilestoneEntry {
  id: string;
  title: string;
  color: string;
  start_ms: number;
  end_ms: number;
}

export interface DeadAirSpan {
  start_ms: number;
  end_ms: number;
  suggested_speed: number;
}

export interface BookmarkEntry {
  id: string;
  ts_ms: number;
  session_id: string;
  title: string;
  category: string;
}

export interface SourceAhrReference {
  filename: string;
  sha256: string;
  download_url: string | null;
}

export interface CommitEntry {
  sha: string;
  short_sha: string;
  branch: string;
  message_summary: string;
  ts_ms: number;
}

export interface SessionEventEntry {
  ts_ms: number;
  kind: SemanticEventKind;
  label: string;
  severity: EventSeverity;
  anchor_byte?: number | null;
}

export interface ThroughputSeriesRef {
  bucket_ms: number;
  chunk_ref: string;
  container_offset?: number;
  container_length?: number;
}

export interface FrameChunkDescriptor {
  chunk_id: string;
  path?: string;
  container_offset?: number;
  container_length?: number;
  start_ms: number;
  end_ms: number;
  keyframe_count: number;
  sha256: string;
}

export interface SessionEntry {
  session_id: string;
  parent_session_id: string | null;
  host: string;
  agent: string;
  role: SessionRole;
  milestone: string;
  repo: string;
  started_at_ms: number;
  ended_at_ms: number;
  raw_started_at_ms: number;
  raw_ended_at_ms: number;
  initial_cols: number;
  initial_rows: number;
  exit_status: SessionExitStatus;
  source_ahr: SourceAhrReference;
  commits: CommitEntry[];
  events: SessionEventEntry[];
  throughput_series?: ThroughputSeriesRef;
  frame_chunks: FrameChunkDescriptor[];
}

export interface ReplayManifest {
  schema_version: 1;
  bundle_id: string;
  title: string;
  created_at: string;
  time_range: TimeRange;
  container: ContainerMetadata;
  redaction: RedactionMetadata;
  hosts: HostEntry[];
  milestones: MilestoneEntry[];
  dead_air_spans: DeadAirSpan[];
  bookmarks: BookmarkEntry[];
  sessions: SessionEntry[];
}

export class ManifestParseError extends Error {
  readonly path: string;

  constructor(path: string, message: string) {
    super(`Invalid replay-manifest.json at '${path}': ${message}`);
    this.name = 'ManifestParseError';
    this.path = path;
  }
}

const VALID_ROLES = new Set<string>(['manager', 'coord', 'impl', 'review', 'supervisor']);
const VALID_CONTAINER_MODES = new Set<string>(['directory', 'single-file', 'single_file', 'ahrc']);
const VALID_COMPRESSIONS = new Set<string>(['none', 'zstd', 'gzip', 'deflate', 'brotli']);
const VALID_SEVERITIES = new Set<string>(['info', 'warning', 'error', 'success']);

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function expectObject(value: unknown, path: string): Record<string, unknown> {
  if (!isRecord(value)) {
    throw new ManifestParseError(path, 'expected JSON object');
  }
  return value;
}

function expectArray(value: unknown, path: string): unknown[] {
  if (!Array.isArray(value)) {
    throw new ManifestParseError(path, 'expected array');
  }
  return value;
}

function expectString(value: unknown, path: string): string {
  if (typeof value !== 'string') {
    throw new ManifestParseError(path, 'expected string');
  }
  return value;
}

function expectNullableString(value: unknown, path: string): string | null {
  if (value === null || value === undefined) {
    return null;
  }
  if (typeof value !== 'string') {
    throw new ManifestParseError(path, 'expected string or null');
  }
  return value;
}

function expectFiniteNumber(value: unknown, path: string): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) {
    throw new ManifestParseError(path, 'expected finite number');
  }
  return value;
}

function expectBoolean(value: unknown, path: string): boolean {
  if (typeof value !== 'boolean') {
    throw new ManifestParseError(path, 'expected boolean');
  }
  return value;
}

function parseFrameChunk(raw: unknown, path: string): FrameChunkDescriptor {
  const obj = expectObject(raw, path);
  const chunk_id = expectString(obj['chunk_id'], `${path}.chunk_id`);
  const chunkPath =
    obj['path'] !== undefined ? expectString(obj['path'], `${path}.path`) : undefined;
  const container_offset =
    obj['container_offset'] !== undefined
      ? expectFiniteNumber(obj['container_offset'], `${path}.container_offset`)
      : undefined;
  const container_length =
    obj['container_length'] !== undefined
      ? expectFiniteNumber(obj['container_length'], `${path}.container_length`)
      : undefined;

  if (
    chunkPath === undefined &&
    (container_offset === undefined || container_length === undefined)
  ) {
    throw new ManifestParseError(
      path,
      'frame chunk must specify either path or container_offset + container_length',
    );
  }
  if (container_offset !== undefined && container_offset < 0) {
    throw new ManifestParseError(`${path}.container_offset`, 'must be >= 0');
  }
  if (container_length !== undefined && container_length < 0) {
    throw new ManifestParseError(`${path}.container_length`, 'must be >= 0');
  }

  const start_ms = expectFiniteNumber(obj['start_ms'], `${path}.start_ms`);
  const end_ms = expectFiniteNumber(obj['end_ms'], `${path}.end_ms`);
  if (end_ms < start_ms) {
    throw new ManifestParseError(`${path}.end_ms`, 'must be >= start_ms');
  }
  const keyframe_count = expectFiniteNumber(obj['keyframe_count'], `${path}.keyframe_count`);
  if (!Number.isInteger(keyframe_count) || keyframe_count < 0) {
    throw new ManifestParseError(`${path}.keyframe_count`, 'must be a non-negative integer');
  }
  const sha256 = expectString(obj['sha256'], `${path}.sha256`);

  return {
    chunk_id,
    ...(chunkPath !== undefined ? { path: chunkPath } : {}),
    ...(container_offset !== undefined ? { container_offset } : {}),
    ...(container_length !== undefined ? { container_length } : {}),
    start_ms,
    end_ms,
    keyframe_count,
    sha256,
  };
}

function parseSession(raw: unknown, path: string): SessionEntry {
  const obj = expectObject(raw, path);
  const session_id = expectString(obj['session_id'], `${path}.session_id`);
  if (session_id.length === 0) {
    throw new ManifestParseError(`${path}.session_id`, 'must be non-empty');
  }
  const parent_session_id = expectNullableString(
    obj['parent_session_id'],
    `${path}.parent_session_id`,
  );
  const host = expectString(obj['host'], `${path}.host`);
  const agent = expectString(obj['agent'], `${path}.agent`);
  const roleRaw = expectString(obj['role'], `${path}.role`);
  if (!VALID_ROLES.has(roleRaw)) {
    throw new ManifestParseError(
      `${path}.role`,
      `expected one of ${Array.from(VALID_ROLES).join(', ')}, got '${roleRaw}'`,
    );
  }
  const role = roleRaw as SessionRole;
  const milestone = expectString(obj['milestone'], `${path}.milestone`);
  const repo = expectString(obj['repo'], `${path}.repo`);

  const started_at_ms = expectFiniteNumber(obj['started_at_ms'], `${path}.started_at_ms`);
  const ended_at_ms = expectFiniteNumber(obj['ended_at_ms'], `${path}.ended_at_ms`);
  if (ended_at_ms < started_at_ms) {
    throw new ManifestParseError(`${path}.ended_at_ms`, 'must be >= started_at_ms');
  }
  const raw_started_at_ms =
    obj['raw_started_at_ms'] !== undefined
      ? expectFiniteNumber(obj['raw_started_at_ms'], `${path}.raw_started_at_ms`)
      : started_at_ms;
  const raw_ended_at_ms =
    obj['raw_ended_at_ms'] !== undefined
      ? expectFiniteNumber(obj['raw_ended_at_ms'], `${path}.raw_ended_at_ms`)
      : ended_at_ms;

  const initial_cols = expectFiniteNumber(obj['initial_cols'], `${path}.initial_cols`);
  const initial_rows = expectFiniteNumber(obj['initial_rows'], `${path}.initial_rows`);
  if (!Number.isInteger(initial_cols) || initial_cols <= 0) {
    throw new ManifestParseError(`${path}.initial_cols`, 'must be a positive integer');
  }
  if (!Number.isInteger(initial_rows) || initial_rows <= 0) {
    throw new ManifestParseError(`${path}.initial_rows`, 'must be a positive integer');
  }

  const exit_status =
    obj['exit_status'] !== undefined
      ? expectString(obj['exit_status'], `${path}.exit_status`)
      : 'completed';

  const sourceAhrObj = expectObject(obj['source_ahr'], `${path}.source_ahr`);
  const source_ahr: SourceAhrReference = {
    filename: expectString(sourceAhrObj['filename'], `${path}.source_ahr.filename`),
    sha256: expectString(sourceAhrObj['sha256'], `${path}.source_ahr.sha256`),
    download_url: expectNullableString(
      sourceAhrObj['download_url'],
      `${path}.source_ahr.download_url`,
    ),
  };

  const commits = expectArray(obj['commits'] ?? [], `${path}.commits`).map((item, idx) => {
    const c = expectObject(item, `${path}.commits[${idx}]`);
    return {
      sha: expectString(c['sha'], `${path}.commits[${idx}].sha`),
      short_sha: expectString(c['short_sha'], `${path}.commits[${idx}].short_sha`),
      branch: expectString(c['branch'], `${path}.commits[${idx}].branch`),
      message_summary: expectString(
        c['message_summary'],
        `${path}.commits[${idx}].message_summary`,
      ),
      ts_ms: expectFiniteNumber(c['ts_ms'], `${path}.commits[${idx}].ts_ms`),
    };
  });

  const events = expectArray(obj['events'] ?? [], `${path}.events`).map((item, idx) => {
    const e = expectObject(item, `${path}.events[${idx}]`);
    const sevRaw = expectString(e['severity'], `${path}.events[${idx}].severity`);
    if (!VALID_SEVERITIES.has(sevRaw)) {
      throw new ManifestParseError(
        `${path}.events[${idx}].severity`,
        `expected one of info|warning|error|success, got '${sevRaw}'`,
      );
    }
    const anchorByteRaw = e['anchor_byte'];
    const anchor_byte =
      anchorByteRaw === undefined || anchorByteRaw === null
        ? null
        : expectFiniteNumber(anchorByteRaw, `${path}.events[${idx}].anchor_byte`);
    return {
      ts_ms: expectFiniteNumber(e['ts_ms'], `${path}.events[${idx}].ts_ms`),
      kind: expectString(e['kind'], `${path}.events[${idx}].kind`) as SemanticEventKind,
      label: expectString(e['label'], `${path}.events[${idx}].label`),
      severity: sevRaw as EventSeverity,
      ...(anchor_byte !== null ? { anchor_byte } : {}),
    };
  });

  let throughput_series: ThroughputSeriesRef | undefined;
  if (obj['throughput_series'] !== undefined && obj['throughput_series'] !== null) {
    const tsObj = expectObject(obj['throughput_series'], `${path}.throughput_series`);
    const bucket_ms = expectFiniteNumber(tsObj['bucket_ms'], `${path}.throughput_series.bucket_ms`);
    if (bucket_ms <= 0) {
      throw new ManifestParseError(`${path}.throughput_series.bucket_ms`, 'must be > 0');
    }
    const chunk_ref = expectString(tsObj['chunk_ref'], `${path}.throughput_series.chunk_ref`);
    const container_offset =
      tsObj['container_offset'] !== undefined
        ? expectFiniteNumber(
            tsObj['container_offset'],
            `${path}.throughput_series.container_offset`,
          )
        : undefined;
    const container_length =
      tsObj['container_length'] !== undefined
        ? expectFiniteNumber(
            tsObj['container_length'],
            `${path}.throughput_series.container_length`,
          )
        : undefined;
    throughput_series = {
      bucket_ms,
      chunk_ref,
      ...(container_offset !== undefined ? { container_offset } : {}),
      ...(container_length !== undefined ? { container_length } : {}),
    };
  }

  const frame_chunks = expectArray(obj['frame_chunks'], `${path}.frame_chunks`).map((item, idx) =>
    parseFrameChunk(item, `${path}.frame_chunks[${idx}]`),
  );

  return {
    session_id,
    parent_session_id,
    host,
    agent,
    role,
    milestone,
    repo,
    started_at_ms,
    ended_at_ms,
    raw_started_at_ms,
    raw_ended_at_ms,
    initial_cols,
    initial_rows,
    exit_status,
    source_ahr,
    commits,
    events,
    ...(throughput_series !== undefined ? { throughput_series } : {}),
    frame_chunks,
  };
}

/**
 * Parse and strictly validate a `replay-manifest.json` (v1) payload from a
 * JSON string or already-parsed object.
 */
export function parseReplayManifest(input: string | unknown): ReplayManifest {
  let raw: unknown;
  if (typeof input === 'string') {
    try {
      raw = JSON.parse(input) as unknown;
    } catch (err) {
      throw new ManifestParseError(
        '$',
        `invalid JSON: ${err instanceof Error ? err.message : String(err)}`,
      );
    }
  } else {
    raw = input;
  }

  const root = expectObject(raw, '$');
  const schemaVersion = expectFiniteNumber(root['schema_version'], '$.schema_version');
  if (schemaVersion !== 1) {
    throw new ManifestParseError(
      '$.schema_version',
      `unsupported schema_version ${schemaVersion}; expected 1`,
    );
  }

  const bundle_id = expectString(root['bundle_id'], '$.bundle_id');
  const title = expectString(root['title'], '$.title');
  const created_at = expectString(root['created_at'], '$.created_at');

  const timeRangeObj = expectObject(root['time_range'], '$.time_range');
  const start_ms = expectFiniteNumber(timeRangeObj['start_ms'], '$.time_range.start_ms');
  const end_ms = expectFiniteNumber(timeRangeObj['end_ms'], '$.time_range.end_ms');
  if (end_ms < start_ms) {
    throw new ManifestParseError('$.time_range.end_ms', 'must be >= start_ms');
  }
  const duration_ms =
    timeRangeObj['duration_ms'] !== undefined
      ? expectFiniteNumber(timeRangeObj['duration_ms'], '$.time_range.duration_ms')
      : end_ms - start_ms;

  const containerObj = expectObject(root['container'], '$.container');
  const modeRaw = expectString(containerObj['mode'], '$.container.mode');
  if (!VALID_CONTAINER_MODES.has(modeRaw)) {
    throw new ManifestParseError(
      '$.container.mode',
      `expected directory|single-file|single_file|ahrc, got '${modeRaw}'`,
    );
  }
  const compRaw = expectString(containerObj['compression'], '$.container.compression');
  if (!VALID_COMPRESSIONS.has(compRaw)) {
    throw new ManifestParseError(
      '$.container.compression',
      `expected none|zstd|gzip|deflate|brotli, got '${compRaw}'`,
    );
  }
  const chunk_duration_ms = expectFiniteNumber(
    containerObj['chunk_duration_ms'],
    '$.container.chunk_duration_ms',
  );
  if (chunk_duration_ms <= 0) {
    throw new ManifestParseError('$.container.chunk_duration_ms', 'must be > 0');
  }

  const redactionObj = expectObject(root['redaction'], '$.redaction');
  const applied = expectBoolean(redactionObj['applied'], '$.redaction.applied');
  const rules_sha256 = expectString(redactionObj['rules_sha256'], '$.redaction.rules_sha256');
  const countsRaw = expectObject(redactionObj['counts'] ?? {}, '$.redaction.counts');
  const counts: Record<string, number> = {};
  for (const [k, v] of Object.entries(countsRaw)) {
    counts[k] = expectFiniteNumber(v, `$.redaction.counts.${k}`);
  }

  const hosts = expectArray(root['hosts'] ?? [], '$.hosts').map((item, idx) => {
    const h = expectObject(item, `$.hosts[${idx}]`);
    return {
      id: expectString(h['id'], `$.hosts[${idx}].id`),
      label: expectString(h['label'], `$.hosts[${idx}].label`),
      clock_skew_ms: expectFiniteNumber(h['clock_skew_ms'], `$.hosts[${idx}].clock_skew_ms`),
    };
  });

  const milestones = expectArray(root['milestones'] ?? [], '$.milestones').map((item, idx) => {
    const m = expectObject(item, `$.milestones[${idx}]`);
    const mStart = expectFiniteNumber(m['start_ms'], `$.milestones[${idx}].start_ms`);
    const mEnd = expectFiniteNumber(m['end_ms'], `$.milestones[${idx}].end_ms`);
    if (mEnd < mStart) {
      throw new ManifestParseError(`$.milestones[${idx}].end_ms`, 'must be >= start_ms');
    }
    return {
      id: expectString(m['id'], `$.milestones[${idx}].id`),
      title: expectString(m['title'], `$.milestones[${idx}].title`),
      color: expectString(m['color'], `$.milestones[${idx}].color`),
      start_ms: mStart,
      end_ms: mEnd,
    };
  });

  const dead_air_spans = expectArray(root['dead_air_spans'] ?? [], '$.dead_air_spans').map(
    (item, idx) => {
      const d = expectObject(item, `$.dead_air_spans[${idx}]`);
      const dStart = expectFiniteNumber(d['start_ms'], `$.dead_air_spans[${idx}].start_ms`);
      const dEnd = expectFiniteNumber(d['end_ms'], `$.dead_air_spans[${idx}].end_ms`);
      const suggested_speed = expectFiniteNumber(
        d['suggested_speed'],
        `$.dead_air_spans[${idx}].suggested_speed`,
      );
      if (dEnd < dStart) {
        throw new ManifestParseError(`$.dead_air_spans[${idx}].end_ms`, 'must be >= start_ms');
      }
      if (suggested_speed <= 0) {
        throw new ManifestParseError(`$.dead_air_spans[${idx}].suggested_speed`, 'must be > 0');
      }
      return { start_ms: dStart, end_ms: dEnd, suggested_speed };
    },
  );

  const bookmarks = expectArray(root['bookmarks'] ?? [], '$.bookmarks').map((item, idx) => {
    const b = expectObject(item, `$.bookmarks[${idx}]`);
    return {
      id: expectString(b['id'], `$.bookmarks[${idx}].id`),
      ts_ms: expectFiniteNumber(b['ts_ms'], `$.bookmarks[${idx}].ts_ms`),
      session_id: expectString(b['session_id'], `$.bookmarks[${idx}].session_id`),
      title: expectString(b['title'], `$.bookmarks[${idx}].title`),
      category: expectString(b['category'], `$.bookmarks[${idx}].category`),
    };
  });

  const sessions = expectArray(root['sessions'], '$.sessions').map((item, idx) =>
    parseSession(item, `$.sessions[${idx}]`),
  );

  const seenSessionIds = new Set<string>();
  for (const s of sessions) {
    if (seenSessionIds.has(s.session_id)) {
      throw new ManifestParseError('$.sessions', `duplicate session_id '${s.session_id}'`);
    }
    seenSessionIds.add(s.session_id);
  }

  return {
    schema_version: 1,
    bundle_id,
    title,
    created_at,
    time_range: { start_ms, end_ms, duration_ms },
    container: {
      mode: modeRaw as ContainerMode,
      compression: compRaw as CompressionKind,
      chunk_duration_ms,
    },
    redaction: { applied, rules_sha256, counts },
    hosts,
    milestones,
    dead_air_spans,
    bookmarks,
    sessions,
  };
}
