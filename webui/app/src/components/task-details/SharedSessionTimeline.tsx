/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M16: follower **seek control** for the read-only WebUI viewer.
 *
 * Brings the native follower viewer's timeline-scrubber + moment↔AgentFS-snapshot
 * browse/diff to the read-only shared session (`SharedSessionView`). It:
 *
 *   1. fetches the M13 moment index (`GET .../recording/moments`) and feeds it to
 *      the reused generic `SessionTimelineScrubber`;
 *   2. on a moment click, raises the seek RPC (`POST .../recording/seek`) and
 *      renders the returned terminal grid (scrub to that moment);
 *   3. when the scrubbed moment carries (or resolves to the nearest) AgentFS
 *      filesystem-snapshot correlation, exposes a browse/diff affordance that
 *      reuses the existing `/snapshots/{id}` + `/diff` consumption via the
 *      injected `fetchSnapshotDiff` boundary and the shared `DiffViewer`.
 *
 * Read-only: no branch-creation is wired (the scrubber renders no "Create
 * Branch" menu because its moments are not flagged branch points, and no
 * `onCreateBranch` handler is passed).
 */

import { For, Show, createResource, createSignal } from 'solid-js';

import { SessionTimelineScrubber } from './SessionTimelineScrubber';
import { DiffViewer } from './DiffViewer';
import {
  applySeekResponse,
  momentIndexToTimeline,
  type SeekResult,
} from '@agent-harbor/webui-shared/viewmodel/recording-seek-vm';
import type {
  RecordingMomentIndex,
  RecordingSeekRequest,
  RecordingSeekResponse,
} from '@agent-harbor/webui-shared/lib/recording-api';

/**
 * The recording boundary the read-only viewer consumes. Kept as a prop so the
 * `/shared/{id}` route wires it to the live client and tests inject a double.
 */
export interface SharedSessionRecordingBoundary {
  /** `GET /sessions/{id}/recording/moments`. */
  fetchMoments: (sessionId: string) => Promise<RecordingMomentIndex>;
  /** `POST /sessions/{id}/recording/seek`. */
  seek: (sessionId: string, request: RecordingSeekRequest) => Promise<RecordingSeekResponse>;
  /**
   * Resolve the unified diff text for the AgentFS snapshot at a scrubbed
   * moment, optionally against the previous correlated snapshot. Wired to
   * `GET /snapshots/{id}/diff`. When omitted, the FS-browse affordance is not
   * shown.
   */
  fetchSnapshotDiff?: (snapshotId: string, against?: string) => Promise<string>;
}

export interface SharedSessionTimelineProps {
  /** The shared session being viewed. */
  sessionId: string;
  /** The recording RPC + snapshot-diff boundary. */
  recording: SharedSessionRecordingBoundary;
}

export function SharedSessionTimeline(props: SharedSessionTimelineProps) {
  const [index] = createResource(
    () => props.sessionId,
    id => props.recording.fetchMoments(id),
  );

  const [currentMomentId, setCurrentMomentId] = createSignal<string | undefined>(undefined);
  const [seekState, setSeekState] = createSignal<SeekResult | undefined>(undefined);
  const [seeking, setSeeking] = createSignal(false);
  const [diff, setDiff] = createSignal<{ snapshotId: string; content: string } | undefined>(
    undefined,
  );
  const [diffLoading, setDiffLoading] = createSignal(false);

  const timeline = () => {
    // A session without a recording 404s on `/recording/moments`; swallow the
    // error so the read-only viewer simply renders no scrubber (not a crash).
    if (index.error) return undefined;
    const idx = index();
    if (!idx || idx.moments.length === 0) return undefined;
    return momentIndexToTimeline(idx, currentMomentId());
  };

  const handleMomentClick = async (momentId: string) => {
    const idx = index();
    if (!idx) return;
    setSeeking(true);
    try {
      const response = await props.recording.seek(props.sessionId, {
        momentId,
        includeGrid: true,
      });
      const state = applySeekResponse(response, idx.moments);
      setSeekState(state);
      setCurrentMomentId(state.currentMomentId ?? momentId);
      // Moving to a different moment invalidates any open filesystem diff.
      setDiff(undefined);
    } finally {
      setSeeking(false);
    }
  };

  const handleBrowseFs = async () => {
    const state = seekState();
    const fetchSnapshotDiff = props.recording.fetchSnapshotDiff;
    if (!state?.fsSnapshotId || !fetchSnapshotDiff) return;
    setDiffLoading(true);
    try {
      const content = await fetchSnapshotDiff(state.fsSnapshotId, state.fsDiffBase);
      setDiff({ snapshotId: state.fsSnapshotId, content });
    } finally {
      setDiffLoading(false);
    }
  };

  return (
    <Show when={timeline()}>
      {tl => (
        <section
          class="border-t border-bdr bg-surface-muted px-4 py-3"
          data-testid="shared-session-timeline"
          aria-label="Session recording timeline"
        >
          <SessionTimelineScrubber
            timeline={tl()}
            onMomentClick={handleMomentClick}
            disabled={seeking()}
          />

          <Show when={seekState()}>
            {st => (
              <div class="mt-3" data-testid="scrubbed-moment">
                <pre
                  class="max-h-64 overflow-auto rounded border border-bdr bg-surface-page p-2 font-mono text-[11px] leading-tight text-secondary"
                  data-testid="scrubbed-terminal-grid"
                  data-anchor-byte={st().anchorByte}
                >
                  <For each={st().grid}>{line => <div>{line}</div>}</For>
                </pre>

                {/* FS-moment browse/diff affordance — only when the scrubbed
                    moment resolves to an AgentFS filesystem snapshot. */}
                <Show when={st().fsSnapshotId && props.recording.fetchSnapshotDiff}>
                  <div class="mt-2 flex items-center gap-2">
                    <button
                      type="button"
                      onClick={handleBrowseFs}
                      disabled={diffLoading()}
                      class="rounded border border-cyan-500/40 bg-cyan-500/10 px-2 py-1 text-[11px] font-medium text-cyan-300 transition-colors hover:bg-cyan-500/20 disabled:cursor-not-allowed disabled:opacity-50"
                      data-testid="browse-fs-moment"
                      data-snapshot-id={st().fsSnapshotId}
                    >
                      {diffLoading() ? 'Loading filesystem…' : 'Browse filesystem at this moment'}
                    </button>
                    <span class="text-[10px] text-muted tabular-nums" aria-hidden="true">
                      snapshot {st().fsSnapshotId}
                    </span>
                  </div>
                </Show>

                <Show when={diff()}>
                  {d => (
                    <div
                      class="mt-2 rounded border border-bdr"
                      data-testid="fs-moment-diff"
                      data-snapshot-id={d().snapshotId}
                    >
                      <DiffViewer content={d().content} filePath="" />
                    </div>
                  )}
                </Show>
              </div>
            )}
          </Show>
        </section>
      )}
    </Show>
  );
}

export default SharedSessionTimeline;
