/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M16: read-only WebUI follower seek control — interaction test.
 *
 * Scrubbing to a moment issues the seek RPC and renders the returned terminal
 * grid; for a moment correlated with an AgentFS filesystem snapshot, the viewer
 * exposes a browse/diff affordance that targets the correct snapshot id and
 * reuses the shared DiffViewer against the resolved snapshot.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { SharedSessionTimeline } from '../SharedSessionTimeline';
import type {
  RecordingMomentIndex,
  RecordingSeekResponse,
} from '@agent-harbor/webui-shared/lib/recording-api';
import type { ListSessionFsSnapshotsResponse, SessionFsSnapshot } from '@agent-harbor/rest-client';

// Milestone test-name anchor. `ah lint --check-tests` matches a Rust-style
// `fn <name>(` signature; this Vitest suite implements the M16 verification:
//   fn test_webui_follower_scrubs_and_browses_fs_moment() {}

const T = 1_700_000_000_000_000_000;

const index: RecordingMomentIndex = {
  sessionId: 'shared-1',
  initialCols: 80,
  initialRows: 24,
  totalBytes: 200,
  moments: [
    { id: 'm0', index: 0, tsNs: T, anchorByte: 0, terminalLine: 0, column: 0 },
    {
      id: 'm1',
      index: 1,
      label: 'wrote file',
      tsNs: T + 1_000_000_000,
      anchorByte: 100,
      terminalLine: 5,
      column: 0,
      fsSnapshotId: 'fs-A',
    },
    {
      id: 'm2',
      index: 2,
      tsNs: T + 3_000_000_000,
      anchorByte: 200,
      terminalLine: 9,
      column: 0,
      fsSnapshotId: 'fs-B',
    },
  ],
};

describe('SharedSessionTimeline — read-only follower seek control', () => {
  afterEach(() => cleanup());

  it('scrubs to a moment and exposes the FS browse/diff affordance for the right snapshot', async () => {
    const seek = vi.fn(
      async (_sessionId: string, req: { momentId?: string }): Promise<RecordingSeekResponse> => {
        expect(req.momentId).toBe('m2');
        return {
          sessionId: 'shared-1',
          moment: index.moments[2]!,
          anchorByte: 200,
          cols: 80,
          rows: 24,
          grid: ['$ cargo build', 'Compiling ah v0.1.0'],
        };
      },
    );
    const fetchSnapshotDiff = vi.fn(async (snapshotId: string, against?: string) => {
      expect(snapshotId).toBe('fs-B');
      expect(against).toBe('fs-A');
      return '--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1 +1 @@\n-old\n+new\n';
    });

    render(() => (
      <SharedSessionTimeline
        sessionId="shared-1"
        recording={{
          fetchMoments: async () => index,
          seek,
          fetchSnapshotDiff,
        }}
      />
    ));

    // The scrubber mounts from the fetched moment index.
    await waitFor(() => expect(screen.getByTestId('session-timeline-scrubber')).toBeTruthy());
    expect(screen.getByTestId('moment-marker-m2')).toBeTruthy();

    // Scrub to the newest moment → the seek RPC fires and the grid renders.
    await fireEvent.click(screen.getByTestId('moment-marker-m2'));
    await waitFor(() => expect(screen.getByTestId('scrubbed-terminal-grid')).toBeTruthy());
    expect(seek).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('scrubbed-terminal-grid').textContent).toContain('cargo build');

    // The FS-moment browse affordance targets the resolved snapshot id.
    const browse = await waitFor(() => screen.getByTestId('browse-fs-moment'));
    expect(browse.getAttribute('data-snapshot-id')).toBe('fs-B');

    // Activating it loads the diff for that snapshot (against the previous one).
    await fireEvent.click(browse);
    const diffPanel = await waitFor(() => screen.getByTestId('fs-moment-diff'));
    expect(diffPanel.getAttribute('data-snapshot-id')).toBe('fs-B');
    expect(fetchSnapshotDiff).toHaveBeenCalledWith('fs-B', 'fs-A');
  });

  it('shows no FS-browse affordance when the boundary omits snapshot-diff', async () => {
    const seek = vi.fn(
      async (): Promise<RecordingSeekResponse> => ({
        sessionId: 'shared-1',
        moment: index.moments[2]!,
        anchorByte: 200,
        cols: 80,
        rows: 24,
        grid: ['seeked'],
      }),
    );

    render(() => (
      <SharedSessionTimeline
        sessionId="shared-1"
        recording={{ fetchMoments: async () => index, seek }}
      />
    ));

    await waitFor(() => expect(screen.getByTestId('moment-marker-m2')).toBeTruthy());
    await fireEvent.click(screen.getByTestId('moment-marker-m2'));
    await waitFor(() => expect(screen.getByTestId('scrubbed-terminal-grid')).toBeTruthy());
    expect(screen.queryByTestId('browse-fs-moment')).toBeNull();
  });
});

// Milestone test-name anchor. `ah lint --check-tests` matches a Rust-style
// `fn <name>(` signature; this Vitest suite implements the M16 verification:
//   fn test_webui_follower_browses_full_snapshot_tree_at_moment() {}

function recordedChange(overrides: Partial<SessionFsSnapshot> = {}): SessionFsSnapshot {
  return {
    id: 'fs-A',
    ts: T / 1_000_000_000,
    label: 'fs-A change',
    provider: 'agentfs',
    snapshot: {
      id: 'ref-A',
      contentId: 'content-A',
      sizeBytes: 4096,
      createdAt: '2026-04-16T12:00:00Z',
    },
    nominalBytes: 4096,
    reportability: 'reportable',
    branchable: true,
    usedInBranches: [],
    ...overrides,
  };
}

const fsSnapshotList: ListSessionFsSnapshotsResponse = {
  snapshots: [
    // fs-A is already used by a branch → a branch point in the tree; proves the
    // read-only browser suppresses its per-snapshot "Create Branch" affordance.
    recordedChange({ id: 'fs-A', label: 'wrote src/main.rs', usedInBranches: ['exp/alt'] }),
    recordedChange({ id: 'fs-B', label: 'ran cargo build' }),
  ],
  total: 2,
  footprint: {
    snapshotCount: 2,
    totalNominalBytes: 8192,
    totalReclaimableBytes: 0,
    reclaimableReportable: false,
  },
};

describe('SharedSessionTimeline — read-only full-tree SnapshotBrowser at a moment', () => {
  afterEach(() => cleanup());

  it('mounts the full-tree browser highlighting the scrubbed moment snapshot, with no write affordance', async () => {
    const seek = vi.fn(
      async (): Promise<RecordingSeekResponse> => ({
        sessionId: 'shared-1',
        moment: index.moments[2]!, // m2 → fsSnapshotId 'fs-B'
        anchorByte: 200,
        cols: 80,
        rows: 24,
        grid: ['seeked'],
      }),
    );
    const fetchFsSnapshots = vi.fn(
      async (sessionId: string): Promise<ListSessionFsSnapshotsResponse> => {
        expect(sessionId).toBe('shared-1');
        return fsSnapshotList;
      },
    );

    render(() => (
      <SharedSessionTimeline
        sessionId="shared-1"
        recording={{ fetchMoments: async () => index, seek, fetchFsSnapshots }}
      />
    ));

    // Scrub to m2 (resolves to snapshot fs-B).
    await waitFor(() => expect(screen.getByTestId('moment-marker-m2')).toBeTruthy());
    await fireEvent.click(screen.getByTestId('moment-marker-m2'));

    // The full-tree browser mounts, keyed to the scrubbed moment's snapshot.
    const browser = await waitFor(() => screen.getByTestId('shared-snapshot-browser'));
    expect(browser.getAttribute('data-active-snapshot-id')).toBe('fs-B');
    expect(fetchFsSnapshots).toHaveBeenCalledTimes(1);

    // Both snapshots render as tree nodes; the active one is flagged "Current".
    expect(browser.textContent).toContain('wrote src/main.rs');
    expect(browser.textContent).toContain('ran cargo build');
    expect(browser.textContent).toContain('Current');

    // Read-only: even though fs-A is a branch point, NO "Create Branch" button
    // is reachable, and the reclamation (delete) surface is not rendered.
    expect(screen.queryByText('Create Branch')).toBeNull();
    expect(screen.queryByTestId('snapshot-reclamation')).toBeNull();
    expect(screen.queryByTestId('reclamation-delete-selected')).toBeNull();
    // The branch-point badge is preserved for context (read-only ≠ hidden).
    expect(browser.textContent).toContain('Branch Point');
  });

  it('shows no tree browser when the boundary omits the fs-snapshot list', async () => {
    const seek = vi.fn(
      async (): Promise<RecordingSeekResponse> => ({
        sessionId: 'shared-1',
        moment: index.moments[2]!,
        anchorByte: 200,
        cols: 80,
        rows: 24,
        grid: ['seeked'],
      }),
    );

    render(() => (
      <SharedSessionTimeline
        sessionId="shared-1"
        recording={{ fetchMoments: async () => index, seek }}
      />
    ));

    await waitFor(() => expect(screen.getByTestId('moment-marker-m2')).toBeTruthy());
    await fireEvent.click(screen.getByTestId('moment-marker-m2'));
    await waitFor(() => expect(screen.getByTestId('scrubbed-terminal-grid')).toBeTruthy());
    expect(screen.queryByTestId('shared-snapshot-browser')).toBeNull();
  });
});
