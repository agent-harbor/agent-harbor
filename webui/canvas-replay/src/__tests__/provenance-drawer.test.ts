/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';

import { extractPlainText } from '../codec/ahcf';
import { ChunkLoader } from '../data/chunk-loader';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';
import { GlobalTimelineClock } from '../playback/clock';
import {
  buildDefaultCommitUrl,
  buildProvenanceSnapshot,
  computePlainTextSha256,
  copyProvenanceTerminalText,
  formatDurationMs,
} from '../ui/provenance-drawer';

describe('Verifiable Provenance Inspector Drawer data extraction & integrity', () => {
  it('test_provenance_drawer_metadata_events_and_text_copy: extracts exact metadata, lineage, clock skew, clickable events, plain-text VT grid copy & SHA-256 hash', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 42,
      sessionCount: 6,
      durationMs: 30_000,
      buildAhrc: false,
    });

    const loader = await ChunkLoader.fromMemoryDirectory(fixture.manifest, fixture.files);
    const targetSession = fixture.manifest.sessions[1]!; // sess-001 (coord, parent sess-000, host fleet-02 skew -420ms, anti_halting_recovery event)
    const sampleTs =
      targetSession.started_at_ms +
      Math.floor((targetSession.ended_at_ms - targetSession.started_at_ms) * 0.6);

    const grid = await loader.seekSessionClose(targetSession.session_id, sampleTs);
    expect(grid).not.toBeNull();

    const snapshot = buildProvenanceSnapshot(
      fixture.manifest,
      targetSession.session_id,
      sampleTs,
      grid,
      {
        resolveAhrUrl: s => `/api/v1/sessions/${s.session_id}/recording.ahr`,
        resolveTaskDetailsUrl: s => `/tasks/${s.session_id}`,
      },
    );

    expect(snapshot).not.toBeNull();
    expect(snapshot!.sessionId).toBe('sess-001');
    expect(snapshot!.hostId).toBe('fleet-02');
    expect(snapshot!.hostLabel).toBe('builder-eu-2');
    expect(snapshot!.agent).toBe(targetSession.agent);
    expect(snapshot!.role).toBe('coord');
    expect(snapshot!.milestoneId).toBe('M1');
    expect(snapshot!.milestoneTitle).toBe('Canvas Engine & Lifecycle');
    expect(snapshot!.repo).toBe('github.com/agent-harbor/agent-harbor');

    // Lineage: parent is sess-000, children include sessions with parent_session_id === 'sess-001'
    expect(snapshot!.parent?.sessionId).toBe('sess-000');
    expect(snapshot!.children.length).toBeGreaterThan(0);
    expect(snapshot!.children.every(c => c.sessionId !== 'sess-001')).toBe(true);

    // Synchronized timing + clock-skew disclosure
    expect(snapshot!.timing.clockSkewMs).toBe(-420);
    expect(snapshot!.timing.clockSkewApplied).toBe(true);
    expect(snapshot!.timing.startedAtMs).toBe(targetSession.started_at_ms);
    expect(snapshot!.timing.rawStartedAtMs).toBe(targetSession.raw_started_at_ms);
    expect(snapshot!.timing.durationMs).toBe(
      targetSession.ended_at_ms - targetSession.started_at_ms,
    );

    // Git commits with full SHA, short SHA, and derived commit URL
    expect(snapshot!.commits).toHaveLength(1);
    const commit = snapshot!.commits[0]!;
    expect(commit.sha).toBe(targetSession.commits[0]!.sha);
    expect(commit.shortSha).toBe(targetSession.commits[0]!.short_sha);
    expect(commit.commitUrl).toBe(
      `https://github.com/agent-harbor/agent-harbor/commit/${commit.sha}`,
    );

    // Clickable timeline events sorted chronologically with occurred status
    expect(snapshot!.events.length).toBeGreaterThanOrEqual(2);
    const antiHaltingEv = snapshot!.events.find(e => e.kind === 'anti_halting_recovery');
    expect(antiHaltingEv).toBeDefined();
    expect(antiHaltingEv!.occurred).toBe(true); // at 45% < 60% sampleTs

    const testPassEv = snapshot!.events.find(e => e.kind === 'test_pass');
    expect(testPassEv).toBeDefined();
    expect(testPassEv!.occurred).toBe(false); // at 85% > 60% sampleTs

    // Clicking an event seeks global clock cleanly to event.tsMs
    const clock = GlobalTimelineClock.fromManifest(fixture.manifest);
    clock.seek(antiHaltingEv!.tsMs);
    expect(clock.getTimeMs()).toBe(antiHaltingEv!.tsMs);

    // Exact plain-text match against extractPlainText(grid) + clipboard copy
    const expectedPlainText = extractPlainText(grid!);
    expect(snapshot!.terminalText).toBe(expectedPlainText);
    expect(snapshot!.terminalText).toContain('sess-001');
    expect(snapshot!.terminalLineCount).toBe(grid!.rows);

    const writeTextSpy = vi.fn(async (_text: string) => {});
    const copied = await copyProvenanceTerminalText(grid!, { writeText: writeTextSpy });
    expect(copied).toBe(expectedPlainText);
    expect(writeTextSpy).toHaveBeenCalledWith(expectedPlainText);

    // SHA-256 integrity verification
    const hashA = await computePlainTextSha256(snapshot!.terminalText);
    const hashB = await computePlainTextSha256(expectedPlainText);
    const hashModified = await computePlainTextSha256(`${expectedPlainText}!`);
    expect(hashA).toMatch(/^[0-9a-f]{64}$/);
    expect(hashA).toBe(hashB);
    expect(hashA).not.toBe(hashModified);

    // Source .ahr integrity & links
    expect(snapshot!.integrity.sourceAhrFilename).toBe('sess-001.ahr');
    expect(snapshot!.integrity.sourceAhrSha256).toBe('synthetic-sess-001');
    expect(snapshot!.integrity.downloadUrl).toBe('/api/v1/sessions/sess-001/recording.ahr');
    expect(snapshot!.integrity.taskDetailsUrl).toBe('/tasks/sess-001');
    expect(snapshot!.integrity.redaction.applied).toBe(true);
  });

  it('returns null for unknown sessions and handles URL & duration formatting edge cases', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 1,
      sessionCount: 2,
      buildAhrc: false,
    });
    expect(
      buildProvenanceSnapshot(
        fixture.manifest,
        'non-existent',
        fixture.manifest.time_range.start_ms,
      ),
    ).toBeNull();

    expect(
      buildDefaultCommitUrl('https://gitlab.example.com/team/proj.git', {
        sha: 'deadbeef',
        short_sha: 'deadbee',
        branch: 'main',
        message_summary: 'test',
        ts_ms: 0,
      }),
    ).toBe('https://gitlab.example.com/team/proj/commit/deadbeef');

    expect(
      buildDefaultCommitUrl('local-repo', {
        sha: 'deadbeef',
        short_sha: 'deadbee',
        branch: 'main',
        message_summary: 'test',
        ts_ms: 0,
      }),
    ).toBeNull();

    expect(formatDurationMs(450)).toBe('450ms');
    expect(formatDurationMs(12_500)).toBe('12.5s');
    expect(formatDurationMs(125_000)).toBe('2m 05s');
    expect(formatDurationMs(3_723_000)).toBe('1h 02m 03s');
  });
});
