/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for milestone/status-file snapshot helpers.
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';

import {
  readStatusFileSnapshotContent,
  recordStatusFileSnapshotFromPath,
} from '../src/status-file-snapshot.js';

describe('status file snapshots', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'status-file-snapshot-test-'));
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('reads regular milestone files verbatim', async () => {
    const filePath = path.join(tmpDir, 'plan.milestones.org');
    const content = '#+TITLE: Plan\n\n* Document\n';
    await writeFile(filePath, content, 'utf-8');

    await expect(readStatusFileSnapshotContent(filePath)).resolves.toBe(content);
  });

  it('normalizes split milestone directories into snapshot content', async () => {
    await writeSplitPage('M000-first.milestones.org', 'M0', 1, 'First', 'in_progress');
    await writeSplitPage('M001-second.milestones.org', 'M1', 2, 'Second', 'planned');

    const content = await readStatusFileSnapshotContent(tmpDir);

    expect(content).toContain('* Milestones');
    expect(content).toContain('** M0: First');
    expect(content).toContain('** M1: Second');
    expect(content).toContain(':current_milestone: M0');
  });

  it('records directory snapshots through the recorder interface', async () => {
    await writeSplitPage('M000-first.milestones.org', 'M0', 1, 'First', 'in_progress');
    const snapshots: Array<{ content: string; label: string }> = [];

    const result = await recordStatusFileSnapshotFromPath(
      {
        async recordStatusFileSnapshot(content: string, label: string): Promise<string> {
          snapshots.push({ content, label });
          return `snapshot:${label}`;
        },
      },
      tmpDir,
      'initial',
    );

    expect(result).toBe('snapshot:initial');
    expect(snapshots).toHaveLength(1);
    expect(snapshots[0]?.label).toBe('initial');
    expect(snapshots[0]?.content).toContain('** M0: First');
  });

  async function writeSplitPage(
    filename: string,
    id: string,
    order: number,
    title: string,
    status: string,
  ): Promise<void> {
    await writeFile(
      path.join(tmpDir, filename),
      `#+TITLE: ${id}: ${title}

* Split Milestone Page
  :PROPERTIES:
  :milestone_id: ${id}
  :milestone_order: ${order}
  :END:

* Milestone Content
** ${id}: ${title}
   :PROPERTIES:
   :status: ${status}
   :END:

*** Deliverables
    - [ ] Build ${title}

*** Verification
    - test_name: ${id.toLowerCase()}_test
      description: Check ${title}
      status: pending
`,
      'utf-8',
    );
  }
});
