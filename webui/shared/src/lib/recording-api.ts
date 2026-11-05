/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M16: hand-written typed bindings for the M13 follower
 * **recording** RPCs (moment index + seek).
 *
 * These endpoints are deliberately absent from the published OpenAPI schema
 * (`openapi.json`) and therefore from the generated `@agent-harbor/rest-client`
 * — a cross-repo publication boundary the M13 server work intentionally avoided.
 * Rather than regenerate a sibling public-repo artifact just to consume them,
 * the WebUI binds them here with the same fetch/JSON conventions as
 * `ApiClient`, mirroring the Rust contract shapes in
 * `crates/ah-rest-api-contract/src/types.rs` (which serialize `camelCase`).
 *
 * The mirror types include the M16 `fsSnapshotId` correlation field so the
 * read-only viewer can browse/diff the AgentHarborFS filesystem snapshot at a
 * scrubbed moment (see `recording-seek-vm.ts`).
 */

// =============================================================================
// Mirror types (camelCase wire shape of the Rust `Recording*` contract structs)
// =============================================================================

/**
 * A labeled terminal snapshot-moment in a recording (mirror of the Rust
 * `RecordingMoment`). `fsSnapshotId` (M16) correlates the moment with an
 * AgentHarborFS filesystem snapshot when the in-VM recorder captured one at this PTY
 * byte anchor; it is absent for terminal-only moments.
 */
export interface RecordingMoment {
  /** Stable moment id (the AHR snapshot id, as a string). */
  id: string;
  /** Zero-based ordinal within the recording's snapshot list. */
  index: number;
  /** Human-readable label, when the snapshot carried one. */
  label?: string;
  /** Snapshot timestamp in nanoseconds since the UNIX epoch. */
  tsNs: number;
  /** PTY byte offset anchor at snapshot time. */
  anchorByte: number;
  /** Absolute terminal line index (including scrollback) at snapshot time. */
  terminalLine: number;
  /** Cursor column at snapshot time. */
  column: number;
  /**
   * Session-Sharing M16: the correlated AgentHarborFS filesystem-snapshot id, when
   * the recorder captured an AgentHarborFS snapshot at this PTY anchor. Absent for
   * moments without an FS correlation (the follower resolves the nearest).
   */
  fsSnapshotId?: string;
}

/** Response of `GET /api/v1/sessions/{id}/recording/moments`. */
export interface RecordingMomentIndex {
  sessionId: string;
  /** Initial terminal dimensions used to replay the recording. */
  initialCols: number;
  initialRows: number;
  /** Total PTY bytes in the recording. */
  totalBytes: number;
  /** Ordered terminal snapshot-moments. */
  moments: RecordingMoment[];
}

/** A single AHR `data`/`resize` event returned by the history/seek RPCs. */
export interface RecordingHistoryEvent {
  kind: string;
  tsNs: number;
  startByteOff?: number;
  dataBase64?: string;
  cols?: number;
  rows?: number;
}

/** Request body of `POST /api/v1/sessions/{id}/recording/seek`. */
export interface RecordingSeekRequest {
  momentId?: string;
  momentIndex?: number;
  anchorByte?: number;
  tsNs?: number;
  /** Include the rendered plain-text terminal grid (default `true`). */
  includeGrid?: boolean;
  /** Include the minimal AHR event range needed to render locally. */
  includeEvents?: boolean;
}

/** Response of `POST /api/v1/sessions/{id}/recording/seek`. */
export interface RecordingSeekResponse {
  sessionId: string;
  /** The resolved moment, when the seek targeted a recorded snapshot. */
  moment?: RecordingMoment;
  /** PTY byte offset the terminal state was replayed up to. */
  anchorByte: number;
  cols: number;
  rows: number;
  /** Rendered plain-text grid lines (scrollback + screen), when requested. */
  grid?: string[];
  /**
   * Absolute line index (the numbering of `RecordingMoment.terminalLine`) of
   * `grid[0]`: 0 until the replay passes its scrollback cap. Older servers omit
   * it, which reads as 0.
   */
  firstLineIndex?: number;
  /** Minimal AHR event range needed to render the state, when requested. */
  events?: RecordingHistoryEvent[];
}

// =============================================================================
// Client
// =============================================================================

/**
 * The subset of recording RPCs the read-only viewer consumes. Kept as an
 * interface so tests can inject a boundary double without a live server.
 */
export interface RecordingClient {
  /** `GET /sessions/{id}/recording/moments`. */
  fetchMoments(sessionId: string): Promise<RecordingMomentIndex>;
  /** `POST /sessions/{id}/recording/seek`. */
  seek(sessionId: string, request?: RecordingSeekRequest): Promise<RecordingSeekResponse>;
}

/**
 * Build a {@link RecordingClient} bound to an API base URL (e.g. `/api/v1`),
 * using the same fetch/JSON conventions as `ApiClient`. Reuse an existing
 * client's base URL via `apiClient.getBaseUrl()`.
 */
export function createRecordingClient(
  baseUrl: string,
  fetchFn: typeof fetch = (...args: Parameters<typeof fetch>) => fetch(...args),
): RecordingClient {
  const base = baseUrl.replace(/\/$/, '');

  async function request<T>(endpoint: string, init?: RequestInit): Promise<T> {
    const response = await fetchFn(`${base}${endpoint}`, {
      ...init,
      headers: { 'Content-Type': 'application/json', ...(init?.headers ?? {}) },
    });
    if (!response.ok) {
      const body = await response.text().catch(() => '');
      throw new Error(
        `Recording RPC ${endpoint} failed: ${response.status} ${response.statusText}${
          body ? ` — ${body}` : ''
        }`,
      );
    }
    const text = await response.text();
    return (text.length === 0 ? undefined : JSON.parse(text)) as T;
  }

  return {
    fetchMoments(sessionId: string): Promise<RecordingMomentIndex> {
      return request<RecordingMomentIndex>(
        `/sessions/${encodeURIComponent(sessionId)}/recording/moments`,
      );
    },
    seek(sessionId: string, req: RecordingSeekRequest = {}): Promise<RecordingSeekResponse> {
      return request<RecordingSeekResponse>(
        `/sessions/${encodeURIComponent(sessionId)}/recording/seek`,
        { method: 'POST', body: JSON.stringify(req) },
      );
    },
  };
}
