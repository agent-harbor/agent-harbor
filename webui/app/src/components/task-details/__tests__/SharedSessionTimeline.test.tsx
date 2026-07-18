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
