/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index's pure helpers (specs/Workspace-Index.md): the counters'
 * words (WSIX-AREQ1), the browse page's links (WSIX-AREQ3), and its search,
 * status filter, sort and keyboard selection (WSIX-AREQ4), over items drawn
 * from this repository's own generated index.
 */

import { describe, expect, it } from 'vitest';
import type { WorkspaceIndexSummary } from '@agent-harbor/rest-client';

import {
  areqCounter,
  compactCount,
  DEFAULT_AREQ_FILTER,
  DEFAULT_ISSUE_FILTER,
  filterAreqs,
  filterIssues,
  issueCounter,
  issueFilterLanguage,
  moveSelection,
  sortAreqs,
  sortIssues,
  INDEX_FILE_LIMIT,
  ISSUE_STATUS_ORDER,
  truncatedCount,
  truncationNotice,
  workspaceIndexHref,
} from '../workspace-index-vm';
import { AGENT_HARBOR_INDEX } from '../../stand-ins/workspace-index';

const summary = (over: Partial<WorkspaceIndexSummary['issues']> = {}): WorkspaceIndexSummary => ({
  workspaceId: 'ws_1',
  revision: 'r',
  computedAt: '2026-11-23T10:00:00Z',
  issues: {
    live: 0,
    total: 0,
    byStatus: { filed: 0, provisional: 0, open: 0, in_progress: 0, nonconforming: 0 },
    legacyMarkdown: 0,
    ...over,
  },
  areqs: {
    outstanding: 0,
    total: 0,
    byStatus: {
      proposed: 0,
      approved: 0,
      planned: 0,
      implemented: 0,
      rejected: 0,
      superseded: 0,
      withdrawn: 0,
    },
    uncarded: 0,
  },
});

describe('workspace index counters (WSIX-AREQ1, 2)', () => {
  it('wsix_areq1_names_the_counts_and_breaks_them_down_in_the_tooltip', () => {
    const issues = issueCounter(AGENT_HARBOR_INDEX.summary);
    expect(issues.value).toBe(AGENT_HARBOR_INDEX.summary.issues.live);
    expect(issues.label).toBe(`${AGENT_HARBOR_INDEX.summary.issues.live} live issues`);
    expect(issues.title).toContain('open');
    expect(issues.title).toContain('nonconforming, not counted');

    const areqs = areqCounter(AGENT_HARBOR_INDEX.summary);
    expect(areqs.label).toBe(`${AGENT_HARBOR_INDEX.summary.areqs.outstanding} outstanding AREQs`);
    expect(areqs.title).toMatch(/proposed.*approved.*planned/);
  });

  it('wsix_areq2_a_known_zero_is_a_count', () => {
    expect(issueCounter(summary()).label).toBe('0 live issues');
    expect(
      issueCounter(
        summary({
          live: 1,
          byStatus: { filed: 0, provisional: 0, open: 1, in_progress: 0, nonconforming: 0 },
          total: 1,
        }),
      ).label,
    ).toBe('1 live issue');
  });

  it('keeps large counts short', () => {
    expect(compactCount(809)).toBe('809');
    expect(compactCount(1002)).toBe('1k');
    expect(compactCount(1250)).toBe('1.3k');
    expect(compactCount(25_400)).toBe('25k');
  });
});

describe("the index's bound (WSI-13)", () => {
  it('wsi_13_the_truncated_count_and_notice_name_the_bound', () => {
    expect(INDEX_FILE_LIMIT).toBe(5000);
    expect(truncatedCount(809)).toBe('809 of the first 5,000 indexed');
    expect(truncationNotice('issues')).toBe(
      "Only the first 5,000 issue files are indexed; the workspace's other files are not indexed, so no filter can find them.",
    );
    expect(truncationNotice('areqs')).toMatch(/^Only the first 5,000 spec files are indexed;/);
  });
});

describe('workspace index browse page helpers (WSIX-AREQ3, 4)', () => {
  it('wsix_areq3_links_each_tab_and_item', () => {
    expect(workspaceIndexHref('ws_01J', 'issues')).toBe('/workspaces/ws_01J/issues');
    expect(workspaceIndexHref('ws_01J', 'areqs', 'WSIX-AREQ1')).toBe(
      '/workspaces/ws_01J/areqs?item=WSIX-AREQ1',
    );
  });

  it('wsix_areq4_the_filter_box_filters_by_the_fields_the_items_carry', () => {
    const issues = AGENT_HARBOR_INDEX.issues;
    const live = filterIssues(issues, DEFAULT_ISSUE_FILTER);
    expect(live.length).toBeGreaterThan(0);
    expect(live.every(i => i.status !== 'nonconforming')).toBe(true);
    const nonconforming = filterIssues(issues, '!nonconforming');
    expect(nonconforming.length + live.length).toBe(issues.length);
    const area = issues.find(i => i.area?.includes('crates/'))!.area!.split(/[ ;,]/)[0]!;
    expect(filterIssues(issues, `area:${area}`).every(i => i.area?.includes(area))).toBe(true);
    expect(filterIssues(issues, `-area:${area}`).some(i => i.area?.includes(area))).toBe(false);

    const areqs = AGENT_HARBOR_INDEX.areqs;
    expect(filterAreqs(areqs, DEFAULT_AREQ_FILTER).every(a => a.outstanding)).toBe(true);
    const own = filterAreqs(areqs, 'spec:Workspace-Index !proposed');
    expect(own.length).toBeGreaterThan(0);
    expect(
      own.every(a => a.specPath === 'specs/Workspace-Index.md' && a.status === 'proposed'),
    ).toBe(true);
    const cited = areqs.find(a => a.milestones.length > 0)!;
    expect(filterAreqs(areqs, `milestone:${cited.milestones[0]!.id}`)).toContainEqual(cited);
  });

  it('wsix_areq4_completes_only_keys_and_values_the_data_has', () => {
    const language = issueFilterLanguage(AGENT_HARBOR_INDEX.issues);
    expect([...language.keys]).toEqual(['status', 'area', 'recorded', 'observed']);
    const statuses = language.candidates('status', '').map(c => c.value);
    expect(statuses).toContain('open');
    expect(
      statuses.every(v =>
        ['filed', 'provisional', 'open', 'in_progress', 'nonconforming'].includes(v),
      ),
    ).toBe(true);
  });

  it('wsix_areq4_sorts_issues_newest_first_and_areqs_by_number', () => {
    const recorded = sortIssues(AGENT_HARBOR_INDEX.issues, 'recorded').map(i => i.recorded ?? '');
    expect(recorded).toEqual([...recorded].sort().reverse());
    const byStatus = sortIssues(AGENT_HARBOR_INDEX.issues, 'status').map(i =>
      ISSUE_STATUS_ORDER.indexOf(i.status),
    );
    expect(byStatus).toEqual([...byStatus].sort((a, b) => a - b));

    const wsix = sortAreqs(
      AGENT_HARBOR_INDEX.areqs.filter(a => a.id.startsWith('WSIX-')),
      'id',
    ).map(a => Number(a.id.split('-AREQ')[1]));
    expect(wsix).toEqual([...wsix].sort((a, b) => a - b));
    expect(wsix[0]).toBe(1);
  });

  it('wsix_areq4_moves_the_selection_within_the_list', () => {
    const keys = ['a', 'b', 'c'];
    expect(moveSelection(keys, undefined, 1)).toBe('a');
    expect(moveSelection(keys, 'a', 1)).toBe('b');
    expect(moveSelection(keys, 'c', 1)).toBe('c');
    expect(moveSelection(keys, 'a', -1)).toBe('a');
    expect(moveSelection(keys, 'gone', 1)).toBe('a');
    expect(moveSelection([], 'a', 1)).toBeUndefined();
  });
});

describe('the generated stand-in obeys the status rules (WSIX-AREQ5, 6)', () => {
  it('wsix_areq5_live_is_the_vocabulary', () => {
    const { live, byStatus, total } = AGENT_HARBOR_INDEX.summary.issues;
    expect(live).toBe(byStatus.filed + byStatus.provisional + byStatus.open + byStatus.in_progress);
    expect(total).toBe(live + byStatus.nonconforming);
    for (const issue of AGENT_HARBOR_INDEX.issues) {
      const token = (issue.statusText ?? '')
        .split(/\s+/)[0]!
        .toLowerCase()
        .replace(/[:;,.]+$/, '');
      const expected = token === 'in-progress' ? 'in_progress' : token;
      if (issue.status !== 'nonconforming') expect(issue.status).toBe(expected);
      else
        expect(['filed', 'provisional', 'open', 'in_progress', 'in-progress']).not.toContain(token);
    }
  });

  it('wsix_areq6_outstanding_is_proposed_approved_or_planned', () => {
    const { outstanding, byStatus } = AGENT_HARBOR_INDEX.summary.areqs;
    expect(outstanding).toBe(byStatus.proposed + byStatus.approved + byStatus.planned);
    for (const areq of AGENT_HARBOR_INDEX.areqs) {
      expect(areq.outstanding).toBe(['proposed', 'approved', 'planned'].includes(areq.status));
      if (areq.status === 'implemented') {
        expect(areq.milestones.length).toBeGreaterThan(0);
        expect(areq.milestones.every(m => m.status === 'completed')).toBe(true);
      }
      if (areq.status === 'planned') {
        expect(areq.milestones.some(m => m.status !== 'completed')).toBe(true);
      }
    }
  });
});
