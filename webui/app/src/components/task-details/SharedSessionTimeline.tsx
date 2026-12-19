/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M16: follower **seek control** for the read-only WebUI viewer.
 *
 * Brings the native follower viewer's timeline-scrubber + moment↔AgentHarborFS-snapshot
 * browse/diff to the read-only shared session (`SharedSessionView`). It:
 *
 *   1. fetches the M13 moment index (`GET .../recording/moments`) and draws it
 *      on the task page's activity strip (`ActivityStrip`, TDP-AREQ7), a tick
 *      per moment;
 *   2. on a click on the strip (a time, or a moment's "See the agent's screen
 *      then"), raises the seek RPC (`POST .../recording/seek`) for the moment
 *      at that time and renders the returned terminal grid;
 *   3. when the scrubbed moment carries (or resolves to the nearest) AgentHarborFS
 *      filesystem-snapshot correlation, exposes a browse/diff affordance that
 *      reuses the existing `/snapshots/{id}` + `/diff` consumption via the
 *      injected `fetchSnapshotDiff` boundary and the shared `DiffViewer`; and
 *   4. mounts the full-tree `SnapshotBrowser` (fed by the session-wide
 *      `GET .../fs-snapshots` list via the injected `fetchFsSnapshots`
 *      boundary), highlighting the scrubbed moment's resolved snapshot as the
 *      "Current" node so a follower can browse the whole snapshot tree at that
 *      moment — complementing, not replacing, the single-moment diff.
 *
 * Read-only: no branch-creation or reclamation is wired. The strip's ticks
 * carry no snapshot and no `onCreateBranch` handler is passed; the
 * full-tree browser is mounted `readOnly` (its per-snapshot "Create fork"
 * button is suppressed) with no `onReclaim`/`onFootprintChange`/`recordedChanges`
 * data, so the shared viewer gains no write action.
 */

import { Present } from '@agent-harbor/webui-shared/components/common/Present';
import { For, Show, createResource, createSignal } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { ActivityStrip } from '@agent-harbor/webui-shared/components/task-details/ActivityStrip';
import { DiffViewer } from '@agent-harbor/webui-shared/components/task-details/DiffViewer';
import { SnapshotBrowser } from '@agent-harbor/webui-shared/components/task-details/SnapshotBrowser';
import {
  applySeekResponse,
  momentAt,
  momentIndexToStrip,
  tsNsToMs,
  type SeekResult,
} from '@agent-harbor/webui-shared/viewmodel/recording-seek-vm';
import {
  sessionFsSnapshotsToBrowserSnapshots,
  sessionFsSnapshotsToProviderStatus,
  agentHarborFsBranchesToBrowserBranches,
} from '@agent-harbor/webui-shared/viewmodel/snapshot-vm';
import type {
  RecordingMomentIndex,
  RecordingSeekRequest,
  RecordingSeekResponse,
} from '@agent-harbor/webui-shared/lib/recording-api';
import type {
  ListSessionFsSnapshotsResponse,
  ListAgentHarborFsBranchesResponse,
} from '@agent-harbor/rest-client';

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
   * Resolve the unified diff text for the AgentHarborFS snapshot at a scrubbed
   * moment, optionally against the previous correlated snapshot. Wired to
   * `GET /snapshots/{id}/diff`. When omitted, the FS-browse affordance is not
   * shown.
   */
  fetchSnapshotDiff?: (snapshotId: string, against?: string) => Promise<string>;
  /**
   * Fetch the session-wide AgentHarborFS filesystem-snapshot list (Session-Analytics
   * M2/M4 shape, `GET /sessions/{id}/fs-snapshots`) backing the read-only
   * full-tree `SnapshotBrowser`. When omitted, the tree browser is not shown
   * (the scrubber + single-moment diff still work).
   */
  fetchFsSnapshots?: (sessionId: string) => Promise<ListSessionFsSnapshotsResponse>;
  /**
   * Fetch the session's AgentHarborFS branches (`GET /branches?sessionId={id}`,
   * `apiClient.listAgentHarborFsBranches`) backing the read-only `SnapshotBrowser`
   * branch side-panel. When omitted, the side-panel is not shown. Supplying the
   * list is purely informational: the browser stays mounted `readOnly`, so no
   * create/delete-branch affordance is unlocked.
   */
  fetchBranches?: (sessionId: string) => Promise<ListAgentHarborFsBranchesResponse>;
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

  // Session-wide AgentHarborFS filesystem-snapshot list backing the read-only
  // full-tree browser. Fetched once per session; only when the boundary wires
  // `fetchFsSnapshots`. A 404 (session without recorded changes) is swallowed so
  // the viewer renders no browser rather than crashing.
  const [fsSnapshots] = createResource(
    () => (props.recording.fetchFsSnapshots ? props.sessionId : undefined),
    id => props.recording.fetchFsSnapshots!(id),
  );

  const browserSnapshots = () => {
    if (fsSnapshots.error) return [];
    const resp = fsSnapshots();
    if (!resp) return [];
    return sessionFsSnapshotsToBrowserSnapshots(resp.snapshots, props.sessionId);
  };

  const browserProviderStatus = () => {
    const resp = fsSnapshots();
    return sessionFsSnapshotsToProviderStatus(resp?.snapshots ?? [], resp?.footprint.snapshotCount);
  };

  // Session's AgentHarborFS branches backing the read-only branch side-panel. Fetched
  // once per session; only when the boundary wires `fetchBranches`. A 404
  // (session without branches) is swallowed so the browser degrades to an empty
  // branch list rather than crashing — exactly as the snapshot fetch does.
  const [branches] = createResource(
    () => (props.recording.fetchBranches ? props.sessionId : undefined),
    id => props.recording.fetchBranches!(id),
  );

  const browserBranches = () => {
    if (branches.error) return [];
    const resp = branches();
    if (!resp) return [];
    return agentHarborFsBranchesToBrowserBranches(resp.branches);
  };

  const strip = () => {
    // A session without a recording 404s on `/recording/moments`; swallow the
    // error so the read-only viewer simply renders no strip (not a crash).
    if (index.error) return undefined;
    const idx = index();
    return idx ? (momentIndexToStrip(idx) ?? undefined) : undefined;
  };
  /** The scrubbed moment's time: the strip's viewing marker. */
  const viewingMs = () => {
    const id = currentMomentId();
    const moment = id === undefined ? undefined : index()?.moments.find(m => m.id === id);
    return moment ? tsNsToMs(moment.tsNs) : undefined;
  };

  const handleMomentClick = async (momentId: string) => {
    const idx = index();
    if (!idx || seeking()) return;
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
    <Present when={strip()}>
      {bar => (
        <section
          class="border-t border-bdr bg-surface-muted px-4 py-3"
          data-testid="shared-session-timeline"
          aria-label={format(t`Session recording timeline`)}
          aria-busy={seeking()}
        >
          {/* The task page's activity strip (TDP-AREQ7), over the recording's moments. */}
          <ActivityStrip
            startMs={bar().startMs}
            endMs={bar().endMs}
            idleSpans={bar().idleSpans}
            events={bar().events}
            nowMs={Date.now()}
            placement="above"
            {...(viewingMs() !== undefined ? { viewingMs: viewingMs()! } : {})}
            onScrub={(ms, phase) => {
              const moment = ms === undefined ? undefined : momentAt(index()?.moments ?? [], ms);
              if (phase === 'commit' && moment) void handleMomentClick(moment.id);
            }}
            onLink={link => {
              if (link.kind === 'seek') void handleMomentClick(link.momentId);
            }}
          />

          <Present when={seekState()}>
            {st => (
              <div class="mt-3" data-testid="scrubbed-moment">
                <pre
                  class="max-h-64 overflow-auto rounded border border-bdr bg-surface-page p-2 font-mono text-[11px] leading-tight text-secondary"
                  dir="ltr"
                  data-testid="scrubbed-terminal-grid"
                  data-anchor-byte={st().anchorByte}
                >
                  <For each={st().grid}>{line => <div>{line}</div>}</For>
                </pre>

                {/* FS-moment browse/diff affordance — only when the scrubbed
                    moment resolves to an AgentHarborFS filesystem snapshot. */}
                <Show when={st().fsSnapshotId && props.recording.fetchSnapshotDiff}>
                  <div class="mt-2 flex items-center gap-2">
                    <button
                      type="button"
                      onClick={handleBrowseFs}
                      disabled={diffLoading()}
                      class="rounded border border-brand/40 bg-brand-primary/10 px-2 py-1 text-[11px] font-medium text-brand transition-colors hover:bg-brand-primary/20 disabled:cursor-not-allowed disabled:opacity-50"
                      data-testid="browse-fs-moment"
                      data-snapshot-id={st().fsSnapshotId}
                    >
                      {diffLoading()
                        ? format(t`Loading filesystem…`)
                        : format(t`Browse filesystem at this moment`)}
                    </button>
                    <span class="text-[10px] text-muted tabular-nums" aria-hidden="true">
                      {(() => {
                        const snapshotId = st().fsSnapshotId ?? '';
                        return format(
                          t({
                            comment: 'snapshotId is the identifier of a filesystem snapshot.',
                          })`snapshot ${snapshotId}`,
                        );
                      })()}
                    </span>
                  </div>
                </Show>

                <Present when={diff()}>
                  {d => (
                    <div
                      class="mt-2 rounded border border-bdr"
                      dir="ltr"
                      data-testid="fs-moment-diff"
                      data-snapshot-id={d().snapshotId}
                    >
                      <DiffViewer content={d().content} filePath="" />
                    </div>
                  )}
                </Present>

                {/* Full-tree AgentHarborFS SnapshotBrowser (Session-Sharing M16).
                    Renders the whole session snapshot tree at the scrubbed
                    moment, highlighting the moment's resolved snapshot as the
                    "Current" node. Strictly read-only: no branch-creation and
                    no reclamation callbacks are wired, so the browser exposes no
                    write actions (see `readOnly`). Complements — does not
                    replace — the single-moment diff above. */}
                <Show when={browserSnapshots().length > 0}>
                  <div
                    class="mt-3"
                    data-testid="shared-snapshot-browser"
                    data-active-snapshot-id={st().fsSnapshotId ?? ''}
                  >
                    <SnapshotBrowser
                      snapshots={browserSnapshots()}
                      branches={browserBranches()}
                      providerStatus={browserProviderStatus()}
                      readOnly
                      {...(st().fsSnapshotId !== undefined
                        ? { currentSnapshotId: st().fsSnapshotId }
                        : {})}
                    />
                  </div>
                </Show>
              </div>
            )}
          </Present>
        </section>
      )}
    </Present>
  );
}

export default SharedSessionTimeline;
