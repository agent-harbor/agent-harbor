/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The in-memory `ChangesApi`: Storybook's stand-in (injected by the stories'
 * setup, WTA-AREQ10), the tests', and the home page's for a route group the
 * server lacks. Mutations (approve, reject, reword, a comment to the Manager)
 * act on the in-memory state, so later reads show them (WTA-AREQ11).
 */

import {
  emptyReviewRecord,
  type Areq,
  type BranchChanges,
  type ChangesApi,
  type ChangesScope,
  type FileChange,
  type ManagerCommentInput,
  type MilestoneReview,
  type NeedsYouItem,
  type ReviewRecord,
} from '../components/changes-sidebar/changes-api.js';
import {
  CATALOG_DIR,
  MILESTONES_PATH,
  OVERVIEW_PATH,
  whiteboardChangedFiles,
  whiteboardHeads,
} from './whiteboard-session.js';
import {
  createStandInUiActions,
  type StandInUiActions,
  type StandInUiActionsOptions,
} from './ui-actions.js';

const DAY = 24 * 3600 * 1000;

function ago(ms: number, now: number): string {
  return new Date(now - ms).toISOString();
}

function file(
  path: string,
  category: FileChange['category'],
  status: FileChange['status'] = 'modified',
  patch?: string,
  wide = false,
): FileChange {
  return {
    path,
    status,
    category,
    wide_blast_radius: wide,
    ...(patch ? { patch } : {}),
  };
}

function record(parts: Partial<ReviewRecord>): ReviewRecord {
  return { ...emptyReviewRecord(), ...parts };
}

const SAMPLE_PATCH = `@@ -10,6 +10,9 @@
 export function sidebarTabs() {
-  return ['spec', 'tests', 'implementation', 'code'];
+  return ['areqs', 'spec', 'tests', 'implementation', 'code'];
 }
`;

const SPEC_PATCH = `@@ -212,8 +212,14 @@ ## The AREQs category
 ### RS-AREQ9: The AREQs category comes first

-The sidebar shows the files a session changed.
+The sidebar opens on the AREQs category: the proposals that need the operator's
+approval, the AREQs this scope adds or changes, and the undelivered inventory.
+
+### RS-AREQ10: The scope follows the page
+
+The Manager conversation groups by every active branch the Manager created; a
+branch session groups per milestone, or per commit.
`;

const VM_PATCH = `@@ -0,0 +1,12 @@
+export type SidebarTabId = 'areqs' | 'spec' | 'tests' | 'implementation' | 'code';
+
+export function splitAreqs(all: readonly Areq[]) {
+  return {
+    needsApproval: all.filter(a => a.stage === 'proposed'),
+    undelivered: all.filter(a => UNDELIVERED_STAGES.has(a.stage)),
+  };
+}
+
+export function stageLabel(stage: AreqStage): string {
+  return stage.replace(/_/g, ' ');
+}
`;

const VM_TEST_PATCH = `@@ -0,0 +1,9 @@
+import { describe, expect, it } from 'vitest';
+import { splitAreqs } from '../changes-vm';
+
+describe('splitAreqs', () => {
+  it('puts proposals under Needs your approval', () => {
+    expect(splitAreqs([proposed]).needsApproval).toHaveLength(1);
+  });
+});
+
`;

const PRD_PATCH = `@@ -40,6 +40,9 @@ ## Home: the Conversation Page
 The default route is the chat-centric home page.
-The right column lists recent tasks.
+The right column is the changes sidebar in the Manager scope: what the
+operator must approve first, then every active branch's changes.
+
 ### WHOME-AREQ2: Initiatives in the left column
`;

const HOME_PATCH = `@@ -1,6 +1,10 @@
 import { HomePageView } from '../pages/home/HomePageView';
+import { createHomePageVM } from '../pages/home/home-page-vm';

 export default function Home() {
-  return <HomePageView />;
+  const vm = createHomePageVM(services());
+  return <HomePageView vm={vm} />;
 }
`;

const E2E_PATCH = `@@ -0,0 +1,8 @@
+import { expect, test } from '@playwright/test';
+
+test('the home page opens on the Manager conversation', async ({ page }) => {
+  await page.goto('/home');
+  await expect(page.getByTestId('home-conversation')).toBeVisible();
+  await expect(page.getByTestId('changes-sidebar')).toHaveAttribute('data-scope', 'manager');
+});
+
`;

const LEDGER_PATCH = `@@ -0,0 +1,10 @@
+//! The AREQ ledger: every AREQ of every workspace repository, level-triggered.
+
+pub struct Ledger {
+    entries: Vec<AreqEntry>,
+    revision: String,
+}
+
+impl Ledger {
+    pub fn rebuild(repos: &[Repo]) -> Result<Self> { todo!() }
+}
`;

const LEDGER_TEST_PATCH = `@@ -0,0 +1,6 @@
+#[test]
+fn rebuild_equals_incremental() {
+    let full = Ledger::rebuild(&repos()).unwrap();
+    let step = Ledger::default().apply_all(&events()).unwrap();
+    assert_eq!(full.entries, step.entries);
+}
`;

export interface MockChangesFixture {
  areqs: Areq[];
  branches: BranchChanges[];
  needsYou: NeedsYouItem[];
  /** The milestones the branches change (the Tests and Implementation Details tabs). */
  milestones?: MilestoneReview[];
  /** The operator turns range comments sent to the Manager (`sendToManager`). */
  sentToManager?: (ManagerCommentInput & { conversationId: string })[];
  /**
   * The sessions' workspace files by session id, then path (what the session
   * file route serves; the Specs tab's renderers read them). Absent: `readFile`
   * is not offered and documents show what the patches carry.
   */
  files?: Record<string, Record<string, string>>;
}

export function createMockFixture(now: number = Date.now()): MockChangesFixture {
  const areqs: Areq[] = [
    {
      key: 'agent-harbor:FM-AREQ901@areq/add-fm-areq901',
      id: 'FM-AREQ901',
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'A plan waiting on an approval is raised to the operator',
      text: `A plan that cites an approved AREQ and waits on an approval for more than three
days is raised in the conversation it came from, with the session that waits, the
question it asks and how long it has waited.

The operator answers there; the Manager forwards the answer to the session and
records it in the AREQ's record, so the next plan that needs the same approval does
not ask again.`,
      stage: 'proposed',
      stageSince: ago(2 * 3600 * 1000, now),
      stuck: false,
      sessions: [],
      milestones: [],
      conversationId: 'conv-ledger',
      origin: '"quite often the plan gets stuck in a session somewhere waiting for approval"',
    },
    {
      key: 'agent-harbor:FM-AREQ902@areq/add-fm-areq902',
      id: 'FM-AREQ902',
      repo: 'agent-harbor',
      specPath: 'specs/Task-Details-Review-Sidebar.md',
      title: 'The changes sidebar follows the page scope',
      text: `The sidebar groups changes by every active branch the Manager created on the
Manager conversation, and per milestone (or per commit) on a branch session.`,
      stage: 'proposed',
      stageSince: ago(30 * 60 * 1000, now),
      stuck: false,
      sessions: [],
      milestones: [],
      conversationId: 'conv-home',
    },
    {
      key: 'agent-harbor:FM-AREQ903@areq/add-fm-areq903',
      id: 'FM-AREQ903',
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'Managers are visible and can be talked to',
      text: `Every manager is a session the operator can see and interact with, surfaced on the
main dashboard, never a hidden sub-agent.`,
      stage: 'proposed',
      stageSince: ago(5 * 3600 * 1000, now),
      stuck: false,
      sessions: [],
      milestones: [],
      conversationId: null,
      origin: 'operator, in the fleet review',
    },
    {
      key: 'agent-harbor:FM-AREQ3',
      id: 'FM-AREQ3',
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'Fleet-wide operational problems are solved proactively',
      text: `Problems that affect many sessions — disk space, the aftermath of outages, tooling
upgrades, logged-out or exhausted accounts — are noticed and handled without the
operator having to find them.`,
      stage: 'implemented',
      stageSince: ago(2 * DAY, now),
      stuck: false,
      initiative: 'Fleet operations',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM7' },
      ],
      sessions: ['fleet-ops'],
    },
    {
      key: 'agent-harbor:FM-AREQ41',
      id: 'FM-AREQ41',
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'AREQs are found in every spec file of every workspace repository',
      text: `The ledger reads committed AREQs from the spec files of every workspace
repository at its branch roles, AREQs that exist only on a branch, and proposals
that have no spec file yet.`,
      stage: 'approved',
      stageSince: ago(1 * DAY, now),
      stuck: false,
      initiative: 'Manager UX',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM15' },
      ],
      sessions: ['ux-ledger'],
      conversationId: 'conv-ledger',
    },
    {
      key: 'agent-harbor:FM-AREQ44',
      id: 'FM-AREQ44',
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'The undelivered inventory',
      text: `Every approved AREQ that is not yet shipped is in the inventory, grouped by
stage (default) or by initiative, with how long it has been in its stage and
whether it is stuck.`,
      stage: 'planned',
      stageSince: ago(4 * DAY, now),
      stuck: true,
      initiative: 'Manager UX',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM16' },
      ],
      sessions: ['ux-changes', 'ux-ledger'],
    },
    {
      key: 'agent-harbor:RS-AREQ7',
      id: 'RS-AREQ7',
      repo: 'agent-harbor',
      specPath: 'specs/Task-Details-Review-Sidebar.md',
      title: 'The TUI prints the same record',
      text: 'The TUI changes pane prints the same review record.',
      stage: 'implemented',
      stageSince: ago(5 * 3600 * 1000, now),
      stuck: false,
      initiative: 'Review Sidebar',
      milestones: [{ file: 'milestones/Task-Details-Review-Sidebar.milestones.org', id: 'RS4' }],
      sessions: [],
    },
    {
      key: 'agent-harbor:WHOME-AREQ1',
      id: 'WHOME-AREQ1',
      repo: 'agent-harbor',
      specPath: 'specs/WebUI-PRD.md',
      title: 'The home page is a conversation with the Manager',
      text: 'The default route is the chat-centric home page.',
      stage: 'planned',
      stageSince: ago(DAY, now),
      stuck: false,
      initiative: 'Manager UX',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM18' },
      ],
      sessions: ['ux-home'],
    },
    {
      key: 'agent-harbor:FM-AREQ10',
      id: 'FM-AREQ10',
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'A shipped requirement',
      text: 'Already in a release; never shown as undelivered.',
      stage: 'shipped',
      stageSince: ago(20 * DAY, now),
      stuck: false,
      milestones: [],
      sessions: [],
    },
  ];

  const sidebarSpec = file(
    'specs/Task-Details-Review-Sidebar.md',
    'spec',
    'modified',
    SPEC_PATCH,
    true,
  );
  const branches: BranchChanges[] = [
    {
      repo: 'agent-harbor',
      branch: 'ux-changes',
      sessionAlias: 'ux-changes',
      stage: 'working',
      record: record({
        areq_changes: [
          { id: 'RS-AREQ9', path: 'specs/Task-Details-Review-Sidebar.md', change: 'added' },
          { id: 'RS-AREQ10', path: 'specs/Task-Details-Review-Sidebar.md', change: 'added' },
        ],
        wide_blast_radius: [sidebarSpec],
        spec_files: [sidebarSpec],
        test_files: [
          file(
            'webui/app/src/components/changes-sidebar/__tests__/changes-vm.test.ts',
            'test',
            'added',
            VM_TEST_PATCH,
          ),
        ],
        implementation_files: [
          file(
            'webui/app/src/components/changes-sidebar/changes-vm.ts',
            'implementation',
            'added',
            VM_PATCH,
          ),
        ],
        other_files: [
          file(
            'webui/app/src/components/changes-sidebar/ChangesSidebar.tsx',
            'other',
            'added',
            SAMPLE_PATCH,
          ),
        ],
      }),
      byMilestone: [
        {
          key: 'FM16',
          label: 'The changes sidebar: AREQs category, scopes, approve and reword',
          kind: 'milestone',
          record: record({
            areq_changes: [
              { id: 'RS-AREQ9', path: 'specs/Task-Details-Review-Sidebar.md', change: 'added' },
            ],
            wide_blast_radius: [sidebarSpec],
            spec_files: [sidebarSpec],
            test_files: [
              file(
                'webui/app/src/components/changes-sidebar/__tests__/changes-vm.test.ts',
                'test',
                'added',
                VM_TEST_PATCH,
              ),
            ],
            implementation_files: [
              file(
                'webui/app/src/components/changes-sidebar/changes-vm.ts',
                'implementation',
                'added',
                VM_PATCH,
              ),
            ],
            other_files: [
              file(
                'webui/app/src/components/changes-sidebar/ChangesSidebar.tsx',
                'other',
                'added',
                SAMPLE_PATCH,
              ),
            ],
          }),
        },
      ],
      byCommit: [
        {
          key: 'a1b2c3d4e5f6',
          label: 'feat(webui): changes sidebar view-model',
          kind: 'commit',
          record: record({
            implementation_files: [
              file(
                'webui/app/src/components/changes-sidebar/changes-vm.ts',
                'implementation',
                'added',
              ),
            ],
          }),
        },
        {
          key: '0f9e8d7c6b5a',
          label: 'docs(specs): changes sidebar scopes',
          kind: 'commit',
          record: record({
            areq_changes: [
              { id: 'RS-AREQ9', path: 'specs/Task-Details-Review-Sidebar.md', change: 'added' },
            ],
            spec_files: [sidebarSpec],
          }),
        },
      ],
    },
    {
      repo: 'agent-harbor',
      branch: 'ux-home',
      sessionAlias: 'ux-home',
      stage: 'waiting_for_review',
      record: record({
        areq_changes: [{ id: 'WHOME-AREQ1', path: 'specs/WebUI-PRD.md', change: 'modified' }],
        spec_files: [file('specs/WebUI-PRD.md', 'spec', 'modified', PRD_PATCH)],
        test_files: [
          file('webui/e2e-tests/tests/home-conversation.spec.ts', 'test', 'added', E2E_PATCH),
        ],
        implementation_files: [
          file('webui/app/src/routes/(app)/home.tsx', 'implementation', 'modified', HOME_PATCH),
        ],
      }),
      byMilestone: [],
      byCommit: [],
    },
    {
      repo: 'agent-harbor',
      branch: 'ux-ledger',
      sessionAlias: 'ux-ledger',
      stage: 'landing',
      record: record({
        areq_changes: [{ id: 'FM-AREQ41', path: 'specs/Manager-Agent.md', change: 'modified' }],
        implementation_files: [
          file('crates/ah-areq-ledger/src/lib.rs', 'implementation', 'added', LEDGER_PATCH),
        ],
        test_files: [
          file(
            'crates/ah-areq-ledger/tests/rebuild_equals_incremental.rs',
            'test',
            'added',
            LEDGER_TEST_PATCH,
          ),
        ],
      }),
      byMilestone: [],
      byCommit: [],
    },
  ];

  const needsYou: NeedsYouItem[] = [
    {
      id: 'fb-1',
      kind: 'feedback',
      sessionId: 'ux-ledger',
      sessionAlias: 'ux-ledger',
      title: 'Where should the AREQ record store live?',
      question: '.ah/areqs in the workspace root repository, or per-repository?',
      since: ago(40 * 60 * 1000, now),
    },
  ];

  const milestones: MilestoneReview[] = [
    {
      file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org',
      id: 'FM16',
      title: 'The changes sidebar: AREQs category, scopes, approve and reword',
      status: 'in_progress',
      branch: 'ux-changes',
      verifications: [
        {
          name: 'changes_vm_orders_the_categories',
          description: 'AREQs, Spec Changes, Tests, Implementation Details, Code (RS-AREQ9).',
          status: 'passing',
          file: 'webui/app/src/components/changes-sidebar/__tests__/changes-vm.test.ts',
          added: true,
        },
        {
          name: 'approve_moves_a_proposal_to_undelivered',
          description: 'One click approves; the card leaves Needs your approval (RS-AREQ11).',
          status: 'failing',
          file: 'webui/e2e-tests/tests/review-sidebar-areqs.spec.ts',
        },
        {
          name: 'manager_scope_groups_by_branch',
          description: 'Every active branch the Manager created is a group (RS-AREQ10).',
          status: 'pending',
        },
      ],
      implementationDetails: `The sidebar is one component for every page: the task page passes the
branch scope, the home page the Manager scope. The categories are tabs in the
spec's order; the AREQs tab has three blocks (needs approval, in this scope,
undelivered), and the file categories are the review record's lists.`,
      keySourceFiles: [
        'webui/app/src/components/changes-sidebar/ChangesSidebar.tsx',
        'webui/app/src/components/changes-sidebar/changes-vm.ts',
      ],
    },
    {
      file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org',
      id: 'FM15',
      title: 'The AREQ ledger',
      status: 'completed',
      branch: 'ux-ledger',
      verifications: [
        {
          name: 'rebuild_equals_incremental',
          description: 'A full rebuild and the incremental updates agree.',
          status: 'passing',
          file: 'crates/ah-areq-ledger/tests/rebuild_equals_incremental.rs',
          added: true,
        },
      ],
      implementationDetails: `The ledger reads every spec file of every workspace repository at its
branch roles and keeps one entry per AREQ, level-triggered.`,
      keySourceFiles: ['crates/ah-areq-ledger/src/lib.rs'],
    },
    {
      file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org',
      id: 'FM18',
      title: 'The home page is a conversation with the Manager',
      status: 'in_progress',
      branch: 'ux-home',
      verifications: [
        {
          name: 'the home page opens on the Manager conversation',
          status: 'passing',
          file: 'webui/e2e-tests/tests/home-conversation.spec.ts',
          added: true,
        },
      ],
      implementationDetails: `The home route renders the conversation page: the tree on the left, the
chat in the middle and the changes sidebar in the Manager scope on the right.`,
      keySourceFiles: ['webui/app/src/pages/home/HomePageView.tsx'],
    },
  ];

  return { areqs, branches, needsYou, milestones };
}

const OAUTH_SPEC_PATCH = `@@ -18,6 +18,22 @@ ## Requirements
 ### AUTH-AREQ1: Sign-in uses the authorization code flow with PKCE
 
-Access tokens live for an hour.
+Access tokens live for fifteen minutes; the client refreshes them silently.
+
+### AUTH-AREQ3: Refresh tokens rotate on every use
+
+Each refresh returns a new refresh token and revokes the one presented. A
+revoked token presented again revokes the whole family (reuse detection).
+
+### AUTH-AREQ4: Sessions can be revoked from the account page
+
+Revoking a session revokes its refresh-token family at once.
`;

const OAUTH_PLAN_PATCH = `@@ -40,7 +40,9 @@ ** M2: Refresh tokens with rotation
 *** Deliverables
-- [ ] Refresh endpoint
+- [x] Refresh endpoint
+- [x] Rotation on every refresh
+- [ ] Reuse detection revokes the family
`;

const AGENTS_PATCH = `@@ -12,3 +12,6 @@ ## Testing
 Run the unit tests before every commit.
+
+Auth changes run \`tests/auth.test.ts\` and the token-rotation property tests;
+never mock the token store in them.
`;

/**
 * A branch session's stand-in data (the task page's right sidebar in Storybook):
 * the OAuth2 task's branch, its AREQs, spec, test and implementation changes
 * per milestone and per commit, and its plan's milestones with Verification
 * entries passing, failing and pending. `fileDiffs` are the page's own diffs,
 * so the Code category and the other categories agree.
 */
export function createBranchSessionFixture(input: {
  sessionId: string;
  fileDiffs: Record<string, string>;
  now?: number;
}): MockChangesFixture {
  const now = input.now ?? Date.now();
  const base = createMockFixture(now);
  const diff = (path: string) => input.fileDiffs[path];
  const spec = file('specs/OAuth2.md', 'spec', 'modified', OAUTH_SPEC_PATCH);
  const plan = file('specs/OAuth2.milestones.org', 'spec', 'modified', OAUTH_PLAN_PATCH);
  const agents = file('AGENTS.md', 'other', 'modified', AGENTS_PATCH, true);
  spec.summary =
    'Shorter access tokens; refresh tokens rotate with reuse detection; sessions are revocable.';
  plan.summary = 'M2 deliverables: the refresh endpoint and rotation are done.';
  const tests = file('tests/auth.test.ts', 'test', 'added', diff('tests/auth.test.ts'));
  const oauth = file(
    'src/auth/oauth2.ts',
    'implementation',
    'modified',
    diff('src/auth/oauth2.ts'),
  );
  const config = file('src/config.ts', 'implementation', 'modified', diff('src/config.ts'));
  const areqChanges = [
    { id: 'AUTH-AREQ1', path: 'specs/OAuth2.md', change: 'modified' as const },
    { id: 'AUTH-AREQ3', path: 'specs/OAuth2.md', change: 'added' as const },
    { id: 'AUTH-AREQ4', path: 'specs/OAuth2.md', change: 'added' as const },
  ];
  const branch: BranchChanges = {
    repo: 'agent-harbor',
    branch: 'feature/oauth2',
    sessionId: input.sessionId,
    sessionAlias: 'oauth2',
    stage: 'working',
    record: record({
      areq_changes: areqChanges,
      wide_blast_radius: [agents],
      spec_files: [spec, plan],
      test_files: [tests],
      implementation_files: [oauth, config],
      other_files: [agents],
    }),
    byMilestone: [
      {
        key: 'M1',
        label: 'OAuth2 client and token exchange',
        kind: 'milestone',
        record: record({
          areq_changes: [areqChanges[0]!],
          spec_files: [spec],
          implementation_files: [oauth],
        }),
      },
      {
        key: 'M2',
        label: 'Refresh tokens with rotation',
        kind: 'milestone',
        record: record({
          areq_changes: areqChanges.slice(1),
          wide_blast_radius: [agents],
          spec_files: [spec, plan],
          test_files: [tests],
          implementation_files: [config],
          other_files: [agents],
        }),
      },
    ],
    byCommit: [
      {
        key: '3f2a9c1d7e5b',
        label: 'feat(auth): token exchange with PKCE',
        kind: 'commit',
        record: record({
          areq_changes: [areqChanges[0]!],
          spec_files: [spec],
          implementation_files: [oauth],
        }),
      },
      {
        key: '8b6e4d2c0a19',
        label: 'feat(auth): rotate refresh tokens',
        kind: 'commit',
        record: record({
          areq_changes: areqChanges.slice(1),
          spec_files: [spec, plan],
          implementation_files: [config],
        }),
      },
      {
        key: 'c47d1e90b2f3',
        label: 'test(auth): rotation and reuse detection',
        kind: 'commit',
        record: record({ test_files: [tests], wide_blast_radius: [agents], other_files: [agents] }),
      },
    ],
  };
  const areqs: Areq[] = [
    {
      key: 'agent-harbor:OA-AREQ904@areq/add-oa-areq904',
      id: 'OA-AREQ904',
      repo: 'agent-harbor',
      specPath: 'specs/OAuth2.md',
      title: 'A reused refresh token revokes its whole family',
      text: `When a refresh token that was already rotated is presented again, the server
revokes every token descended from the same sign-in and the client must sign in
again. The event is logged with the client's address.`,
      stage: 'proposed',
      stageSince: ago(25 * 60 * 1000, now),
      stuck: false,
      sessions: [input.sessionId],
      milestones: [{ file: 'specs/OAuth2.milestones.org', id: 'M2' }],
      conversationId: 'conv-oauth',
      origin: 'the implementation agent, while writing the rotation tests',
    },
    {
      key: 'agent-harbor:AUTH-AREQ3',
      id: 'AUTH-AREQ3',
      repo: 'agent-harbor',
      specPath: 'specs/OAuth2.md',
      title: 'Refresh tokens rotate on every use',
      text: 'Each refresh returns a new refresh token and revokes the one presented.',
      stage: 'implemented',
      stageSince: ago(3 * 3600 * 1000, now),
      stuck: false,
      initiative: 'OAuth2',
      sessions: [input.sessionId],
      milestones: [{ file: 'specs/OAuth2.milestones.org', id: 'M2' }],
    },
    {
      key: 'agent-harbor:AUTH-AREQ4',
      id: 'AUTH-AREQ4',
      repo: 'agent-harbor',
      specPath: 'specs/OAuth2.md',
      title: 'Sessions can be revoked from the account page',
      text: 'Revoking a session revokes its refresh-token family at once.',
      stage: 'approved',
      stageSince: ago(DAY, now),
      stuck: false,
      initiative: 'OAuth2',
      sessions: [],
      milestones: [{ file: 'specs/OAuth2.milestones.org', id: 'M3' }],
    },
    {
      key: 'agent-harbor:AUTH-AREQ1',
      id: 'AUTH-AREQ1',
      repo: 'agent-harbor',
      specPath: 'specs/OAuth2.md',
      title: 'Sign-in uses the authorization code flow with PKCE',
      text: 'Access tokens live for fifteen minutes; the client refreshes them silently.',
      stage: 'reviewed',
      stageSince: ago(2 * DAY, now),
      stuck: false,
      initiative: 'OAuth2',
      sessions: [input.sessionId],
      milestones: [{ file: 'specs/OAuth2.milestones.org', id: 'M1' }],
    },
    // The global proposals (RS-AREQ9 block 1: approvable from every session).
    ...base.areqs.filter(a => a.stage === 'proposed'),
  ];
  const planFile = 'specs/OAuth2.milestones.org';
  const m = (
    id: string,
    title: string,
    status: string,
    verifications: MilestoneReview['verifications'],
    implementationDetails: string,
    keySourceFiles: string[],
  ): MilestoneReview => ({
    file: planFile,
    id,
    title,
    status,
    branch: 'feature/oauth2',
    verifications,
    implementationDetails,
    keySourceFiles,
  });
  const milestones: MilestoneReview[] = [
    m(
      'M0',
      'Environment setup',
      'completed',
      [
        { name: 'dev shell builds', status: 'passing' },
        { name: 'test database migrates', status: 'passing' },
      ],
      'The dev shell pins the OAuth provider mock and the test database.',
      ['flake.nix'],
    ),
    m(
      'M1',
      'OAuth2 client and token exchange',
      'completed',
      [
        { name: 'pkce_challenge_is_s256', status: 'passing', file: 'tests/auth.test.ts' },
        { name: 'code_exchange_returns_tokens', status: 'passing', file: 'tests/auth.test.ts' },
        { name: 'state_mismatch_is_rejected', status: 'passing', file: 'tests/auth.test.ts' },
      ],
      `The client builds the authorization URL with an S256 PKCE challenge and a
random state, and exchanges the code at the token endpoint. Tokens are kept in
the server-side session, never in the browser.`,
      ['src/auth/oauth2.ts', 'src/auth/token.ts'],
    ),
    m(
      'M2',
      'Refresh tokens with rotation',
      'in_progress',
      [
        {
          name: 'refresh_rotates_the_token',
          description: 'A refresh returns a new refresh token and revokes the old one.',
          status: 'passing',
          file: 'tests/auth.test.ts',
          added: true,
        },
        {
          name: 'reused_token_revokes_the_family',
          description: 'Presenting a rotated token again revokes every descendant.',
          status: 'failing',
          file: 'tests/auth.test.ts',
          added: true,
        },
        {
          name: 'refresh_is_silent_before_expiry',
          description: 'The client refreshes a minute before the access token expires.',
          status: 'pending',
        },
        { name: 'concurrent_refreshes_share_one_rotation', status: 'pending' },
      ],
      `Refresh tokens are opaque, stored hashed with their family id and parent.
A refresh marks the presented token used and issues a child; presenting a used
token revokes the family (reuse detection). The access-token lifetime moves to
the config (fifteen minutes by default).`,
      ['src/auth/oauth2.ts', 'src/config.ts', 'src/auth/refresh-store.ts'],
    ),
    m(
      'M3',
      'Session revocation',
      'planned',
      [
        { name: 'revoking_a_session_revokes_its_family', status: 'pending' },
        { name: 'account_page_lists_sessions', status: 'pending' },
      ],
      'The account page lists the signed-in sessions; revoking one revokes its family.',
      ['src/routes/account.tsx'],
    ),
    m(
      'M4',
      'Security review',
      'planned',
      [{ name: 'threat model reviewed', status: 'pending' }],
      '',
      [],
    ),
  ];
  return {
    areqs,
    branches: [branch, ...base.branches],
    needsYou: [
      {
        id: 'fb-oauth',
        kind: 'feedback',
        sessionId: input.sessionId,
        sessionAlias: 'oauth2',
        title: 'Should a reused token also sign out the other devices?',
        question: 'Revoke only the family, or every session of the account?',
        since: ago(15 * 60 * 1000, now),
      },
    ],
    milestones: [...milestones, ...(base.milestones ?? [])],
  };
}

/**
 * A branch session's changes from its recorded diffs alone (unified diffs by
 * path): each file classified by its path (tests, specs, the rest is
 * implementation) and by its diff (a new file is added, a removed one
 * deleted). No AREQs, milestones or requests: a recording has none.
 */
export function createRecordedBranchFixture(input: {
  sessionId: string;
  branch: string;
  fileDiffs: Record<string, string>;
}): MockChangesFixture {
  const status = (patch: string): FileChange['status'] =>
    /^new file mode /m.test(patch)
      ? 'added'
      : /^deleted file mode /m.test(patch)
        ? 'deleted'
        : 'modified';
  const category = (path: string): FileChange['category'] =>
    /(^|\/)tests?\/|\.test\.|_test\./.test(path)
      ? 'test'
      : /^specs\/|\.md$/.test(path)
        ? 'spec'
        : 'implementation';
  const files = Object.entries(input.fileDiffs).map(([path, patch]) =>
    file(path, category(path), status(patch), patch),
  );
  const of = (kind: FileChange['category']) => files.filter(f => f.category === kind);
  return {
    areqs: [],
    needsYou: [],
    milestones: [],
    branches: [
      {
        repo: 'workspace',
        branch: input.branch,
        sessionId: input.sessionId,
        sessionAlias: null,
        stage: 'working',
        record: record({
          spec_files: of('spec'),
          test_files: of('test'),
          implementation_files: of('implementation'),
        }),
        byMilestone: [],
        byCommit: [],
      },
    ],
  };
}

/**
 * A research session that produced a feature catalog
 * (specs/Specialized-Spec-Renderers.md SSR-AREQ8): `specs/Whiteboard/features/`
 * in the real file format with three features added, two changed, one
 * removed and the index rebuilt; the milestones file advanced; an overview
 * added. Its workspace files are served by `readFile`.
 */
export function createFeatureCatalogSessionFixture(
  input: { sessionId?: string; now?: number } = {},
): MockChangesFixture {
  const sessionId = input.sessionId ?? 'wb-research';
  const base = createMockFixture(input.now ?? Date.now());
  const changed = whiteboardChangedFiles().map(f => file(f.path, 'spec', f.status, f.patch));
  const catalog = changed.filter(f => f.path.startsWith(`${CATALOG_DIR}/`));
  const plan = changed.filter(f => f.path === MILESTONES_PATH);
  const overview = changed.filter(f => f.path === OVERVIEW_PATH);
  const branch: BranchChanges = {
    repo: 'whiteboard',
    branch: 'research/whiteboard-catalog',
    sessionId,
    sessionAlias: 'wb-research',
    stage: 'waiting_for_review',
    record: record({ spec_files: changed }),
    byMilestone: [
      {
        key: 'M1',
        label: 'Accounts and the canvas',
        kind: 'milestone',
        record: record({ spec_files: [...plan, ...overview] }),
      },
      {
        key: 'M2',
        label: 'Drawing tools',
        kind: 'milestone',
        record: record({ spec_files: catalog }),
      },
    ],
    byCommit: [
      {
        key: '4be1c0d9a2f3',
        label: 'research: discovery sweep over the whiteboard catalog',
        kind: 'commit',
        record: record({ spec_files: [...catalog, ...overview] }),
      },
      {
        key: '91aa07c3d4e5',
        label: 'plan: advance M1, add M4',
        kind: 'commit',
        record: record({ spec_files: plan }),
      },
    ],
  };
  return {
    areqs: base.areqs.filter(a => a.stage !== 'proposed'),
    branches: [branch],
    needsYou: [],
    milestones: [],
    files: { [sessionId]: whiteboardHeads() },
  };
}

export interface MockChangesOptions {
  fixture?: MockChangesFixture;
  /** Simulated latency per call, in ms (default 0). */
  latencyMs?: number;
  /** The ledger and change reads never answer (the sidebar's loading state). */
  pending?: boolean;
  /**
   * The UI action service's stand-in over this fixture's files and ledger
   * (its races and an unreachable executor), or `false` for a client without
   * one (catalog fields read-only, AREQ cards on the AREQ methods).
   */
  actions?: Omit<StandInUiActionsOptions, 'files' | 'areqs'> | false;
}

export function createMockChangesApi(options?: MockChangesOptions): ChangesApi & {
  /** Test hook: the current in-memory ledger. */
  readonly state: MockChangesFixture;
  /** Test hook: the UI action stand-in (absent with `actions: false`). */
  readonly actions?: StandInUiActions;
} {
  const state = structuredClone(options?.fixture ?? createMockFixture());
  const actions =
    options?.actions === false
      ? undefined
      : createStandInUiActions({
          ...(options?.actions ?? {}),
          ...(state.files ? { files: state.files } : {}),
          areqs: state.areqs,
          ...(options?.latencyMs ? { latencyMs: options.latencyMs } : {}),
        });
  state.sentToManager ??= [];
  const sent = state.sentToManager;
  let conversations = 0;
  let revision = 1;
  const delay = <T>(value: T): Promise<T> =>
    options?.pending
      ? new Promise<T>(() => undefined)
      : options?.latencyMs
        ? new Promise(resolve => setTimeout(() => resolve(value), options.latencyMs))
        : Promise.resolve(value);

  const find = (key: string): Areq => {
    const found = state.areqs.find(a => a.key === key);
    if (!found) throw new Error(`unknown AREQ ${key}`);
    return found;
  };
  const requireProposed = (areq: Areq): Areq => {
    if (areq.stage !== 'proposed') throw new Error(`AREQ ${areq.key} is not proposed`);
    return areq;
  };

  return {
    state,
    ...(actions ? { actions } : {}),
    listAreqs: () =>
      delay({
        revision: `mock-${revision}`,
        items: structuredClone(state.areqs),
      }),
    approveAreq: (key, reworded) => {
      const areq = requireProposed(find(key));
      if (reworded?.title) areq.title = reworded.title;
      if (reworded?.text) areq.text = reworded.text;
      areq.stage = 'approved';
      areq.stageSince = new Date().toISOString();
      areq.approval = {
        at: areq.stageSince,
        landing: {
          state: 'queued',
          repo: areq.repo,
          branch: 'areq/approve-' + key.replace(/[^a-z0-9]+/gi, '-').toLowerCase(),
          via: 'land_queue',
        },
      };
      revision += 1;
      return delay(structuredClone(areq));
    },
    rejectAreq: (key, reason) => {
      const areq = requireProposed(find(key));
      areq.stage = 'rejected';
      areq.stageSince = new Date().toISOString();
      areq.rejection = { at: areq.stageSince, ...(reason ? { reason } : {}) };
      revision += 1;
      return delay(structuredClone(areq));
    },
    rewordAreq: (key, patch) => {
      const areq = requireProposed(find(key));
      if (patch.title !== undefined) areq.title = patch.title;
      if (patch.text !== undefined) areq.text = patch.text;
      revision += 1;
      return delay(structuredClone(areq));
    },
    // The mock does not model per-conversation branches: the filter is accepted and ignored.
    managerChanges: () => delay(structuredClone(state.branches)),
    sessionChanges: sessionId => {
      const found =
        state.branches.find(b => b.sessionId === sessionId || b.sessionAlias === sessionId) ??
        state.branches[0];
      if (!found) return Promise.reject(new Error(`no branch for ${sessionId}`));
      return delay(structuredClone(found));
    },
    needsYou: (_scope: ChangesScope) => delay(structuredClone(state.needsYou)),
    milestoneReviews: branches => {
      const names = new Set(branches.map(b => b.branch));
      return delay(
        structuredClone((state.milestones ?? []).filter(m => !m.branch || names.has(m.branch))),
      );
    },
    reviewRecord: taskId => {
      const found = state.branches.find(b => b.sessionId === taskId || b.sessionAlias === taskId);
      return found
        ? delay(structuredClone(found.record))
        : Promise.reject(new Error(`no record for ${taskId}`));
    },
    ...(state.files
      ? {
          readFile: (sessionId: string, path: string) => {
            const text = state.files?.[sessionId]?.[path];
            return text === undefined ? Promise.reject(new Error(`404: ${path}`)) : delay(text);
          },
        }
      : {}),
    sendToManager: input => {
      const conversationId = input.conversationId || `conv-mock-${++conversations}`;
      sent.push({ ...input, conversationId });
      return delay({ conversationId, seq: sent.length });
    },
  };
}
