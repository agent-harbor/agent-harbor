/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task details page stories (specs/WebUI-Testing-Architecture.md, WTA-AREQ5).
 *
 * Every story renders the production `TaskDetailsPageView` driven by the
 * production `createTaskDetailsPageVM`, in the production `AppFrame`, over fake
 * services (`task-details-mock-services.ts`). A story declares no component and
 * no layout: a variant is a fixture (what the services answer) or an initial
 * ViewModel state. "StoryBook is supposed to mock only services used by the
 * ViewModels" (operator, 2026-11-05).
 *
 * The cards these stories used to hand-compose (harness, orchestration,
 * context files, the output inspector) have their own component stories
 * (`HarnessActivityCards`, `ContextFilesPanel`, `SessionGraph`, `SubSessionMenu`,
 * `OutputInspectionModal`); the page shows them through the events a fixture
 * replays.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, screen, userEvent, waitFor } from 'storybook/test';

import { richFeedbackRequests } from '../fixtures/feedback';
import { AppFrame } from '../../components/layout/AppFrame';
import { createTaskDetailsPageVM } from '../../pages/task-details/task-details-page-vm';
import type { TaskDetailsPageOptions } from '../../pages/task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
import { StorybookProviders } from '../MockProviders';
import { FakeInboxProvider } from '../fixtures/inbox';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
  type TaskDetailsFixture,
} from './task-details-mock-services';
import {
  defaultStandInAccount,
  withStandInAccount,
  type StandInAccountFixture,
} from './task-details-account';
import { recordedTaskDetailsFixture } from './recorded-task-details';
import { RecordedScenario, scenarioPicker, type ScenarioArgs } from './scenario-picker';
import {
  CLAUDE_CODE_ALL_EVENTS,
  CODEX_ALL_EVENTS,
  DEFAULT_RECORDING,
  WEBUI_FEED_COVERAGE,
  WEBUI_FEED_RUNS,
} from '../fixtures/recorded';

const meta = {
  title: 'Pages/TaskDetails',
  component: TaskDetailsPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof TaskDetailsPageView>;

export default meta;
type Story = StoryObj<typeof meta>;
/** A story over a recording, with the scenario picker. */
type RecordedStory = StoryObj<ScenarioArgs>;

/** The page over a fixture, in the app frame. One place builds it, so every story is the same page. */
function page(fixture: TaskDetailsFixture, options: TaskDetailsPageOptions = {}) {
  return (
    <StorybookProviders>
      {/* The top bar's inbox (‹ Prev, bell, Next ›) and the priority light's level. */}
      <FakeInboxProvider>
        <AppFrame>
          <TaskDetailsPageView
            vm={createTaskDetailsPageVM(createMockTaskDetailsServices(fixture), options)}
          />
        </AppFrame>
      </FakeInboxProvider>
    </StorybookProviders>
  );
}

/**
 * A task with `count` live agents (the live-agents pill): the implementation
 * agent, then a Manager, then reviewers, a researcher and a planner.
 */
function agentsFixture(count: number): TaskDetailsFixture {
  const base = defaultTaskDetailsFixture();
  const session = (id: string, role: string, status: string) => ({
    id,
    role,
    status,
    started_at: '2026-01-26T10:22:00Z',
    prompt: base.session.prompt,
  });
  const all = [
    session(base.session.id, 'implementation', 'running'),
    session('mgr-1', 'manager', 'running'),
    session('rev-sec', 'reviewer', 'running'),
    session('rev-perf', 'reviewer', 'paused'),
    session('research-1', 'research', 'running'),
    session('plan-1', 'planning', 'running'),
  ].slice(0, count);
  return {
    ...base,
    sessions: {
      task_id: base.taskId,
      total: all.length,
      sessions: all,
    } as TaskDetailsFixture['sessions'],
  };
}

/** A Manager, an implementation agent and two reviewers running. */
const manyAgentsFixture = () => agentsFixture(4);

/**
 * The task details page as the operator reviews it: header, left sidebar,
 * activity, files. The GUI, TUI and RAW LLM views serve a recorded run
 * (`codex_all_events` by default; the Scenario control picks another).
 */
export const Default: RecordedStory = {
  ...scenarioPicker(DEFAULT_RECORDING),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={DEFAULT_RECORDING}>
      {recording => page(defaultTaskDetailsFixture({}, recording))}
    </RecordedScenario>
  ),
};

/**
 * The top bar pie's popup open under the pie: the [Milestones | Sessions]
 * switch and the branch with its copy button (the stand-in clipboard records
 * the copy; "Copied" shows for a moment).
 */
export const PiePopup: Story = {
  render: () => page(defaultTaskDetailsFixture(), { progressOpen: true }),
};

/**
 * The model dialog open from the instructions card's centre group: the
 * models of the session's agent software, and the other agent programs.
 */
export const ModelDialog: Story = {
  render: () => page(defaultTaskDetailsFixture(), { modelDialog: { initialStep: 'choose' } }),
};

/** Another agent software chosen: the confirmation that the session stops and resumes. */
export const ModelDialogAgentSwitch: Story = {
  render: () =>
    page(defaultTaskDetailsFixture(), {
      modelDialog: {
        initialStep: 'confirm',
        initialChoice: { agentId: 'codex', modelId: 'gpt-5.2-codex' },
      },
    }),
};

/** The switch fails at the server: the dialog stays open and says why (press Switch model). */
export const ModelSwitchFails: Story = {
  render: () =>
    page(
      { ...defaultTaskDetailsFixture(), models: { switchFails: 'the agent refused the model' } },
      {
        modelDialog: {
          initialStep: 'choose',
          initialChoice: { agentId: 'claude-code', modelId: 'claude-sonnet-4-6' },
        },
      },
    ),
};

/** The spend popup with several models: the main session's and the sub-agents'. */
export const MultiModelSpend: Story = {
  render: () =>
    page(
      { ...defaultTaskDetailsFixture(), models: { multiModelSpend: true } },
      { usagePopup: 'cost' },
    ),
};

/**
 * A server that does not list the models (production until that route
 * exists): the model is the session's, as plain text, not a dialog trigger.
 */
export const ModelNotListed: Story = {
  render: () => page({ ...defaultTaskDetailsFixture(), models: { unavailable: true } }),
};

/** The session's feedback requests with the agent's rich content, collapsed at the top of the centre. */
function richFeedbackFixture(fails?: string): TaskDetailsFixture {
  const base = defaultTaskDetailsFixture();
  return {
    ...base,
    feedback: [...(base.feedback ?? []), ...richFeedbackRequests(base.session.id)],
    // The first answer fails; the row's Retry then records it.
    ...(fails ? { feedbackRespondFails: fails, feedbackRespondFailsTimes: 1 } : {}),
  };
}

/**
 * Feedback requests with rich content, collapsed to rows at the very top of
 * the centre column; the agent's own HTML form (a mockup, a table and
 * choices, in the sandboxed iframe) is open over the feed.
 */
export const FeedbackCustomForm: Story = {
  render: () => page(richFeedbackFixture(), { openFeedbackId: 'fb-rotation-policy' }),
};

/** A choice between two mockups; "Full screen" opens them in the lightbox (arrows, Escape). */
export const FeedbackMockups: Story = {
  render: () => page(richFeedbackFixture(), { openFeedbackId: 'fb-signin-mockup' }),
};

/** A question about two screenshots. */
export const FeedbackScreenshots: Story = {
  render: () => page(richFeedbackFixture(), { openFeedbackId: 'fb-dashboard-shots' }),
};

/**
 * Answering fails at the server: the form stays open and says why, and so
 * does the request's row, with Retry (the stand-in records the second try).
 */
export const FeedbackAnswerFails: Story = {
  render: () =>
    page(richFeedbackFixture('the hub is unreachable'), { openFeedbackId: 'fb-rotation-window' }),
};

/** The pie's popup when the clipboard refuses: the copy button says "Copy failed". */
export const PiePopupClipboardRefuses: Story = {
  render: () =>
    page({ ...defaultTaskDetailsFixture(), clipboardRefuses: true }, { progressOpen: true }),
};

/**
 * The agent keeps working: the stand-in streams a thinking event every 0.8 s.
 * The feed follows while it is at the bottom; scroll up (wheel, keys, touch,
 * the scrollbar) and it stays where you are; scroll back to the very bottom
 * and it follows again.
 */
export const StreamingFeed: Story = {
  render: () => page({ ...defaultTaskDetailsFixture(), streamMs: 800 }),
};

/**
 * The Terminal view: the instructions card collapses to its bottom row (the
 * view switch with Watch only, the spend and the context indicators) and the
 * focus goes to the terminal, whose own input box takes the typing (the
 * operator, 2026-11-19).
 */
export const TerminalView: RecordedStory = {
  ...scenarioPicker(DEFAULT_RECORDING),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={DEFAULT_RECORDING}>
      {recording => page(defaultTaskDetailsFixture({ centerView: 'terminal' }, recording))}
    </RecordedScenario>
  ),
};

/** The left sidebar collapsed (the left sidebar toggle). */
export const LeftCollapsed: Story = {
  render: () => page(defaultTaskDetailsFixture(), { taskListVisible: false }),
};

/**
 * The left sidebar maximized (a double click, or Shift+Enter, on its top-bar
 * toggle; the same sidebar as the home page's): the groups reflow into cards.
 * The toggle's double click restores it; a click hides it.
 */
export const LeftWide: Story = {
  render: () => page(defaultTaskDetailsFixture(), { expanded: 'left' }),
};

/** The files panel collapsed (the right sidebar toggle). */
export const RightCollapsed: Story = {
  render: () => page(defaultTaskDetailsFixture(), { filesVisible: false }),
};

/** Both sidebars collapsed: the activity column alone. */
export const CenterOnly: Story = {
  render: () => page(defaultTaskDetailsFixture(), { taskListVisible: false, filesVisible: false }),
};

/** Several agents live: the pill, the Manager chevron and the session graph in the header. */
export const ManyAgents: Story = { render: () => page(manyAgentsFixture()) };

/** One live agent: the pill's single avatar. */
export const OneAgent: Story = { render: () => page(agentsFixture(1)) };

/** Two live agents: the implementation agent and the Manager with its chevron. */
export const TwoAgents: Story = { render: () => page(agentsFixture(2)) };

/** Three live agents: the avatars overlap slightly. */
export const ThreeAgents: Story = { render: () => page(agentsFixture(3)) };

/** Six live agents: three leaf avatars, then "+2" (a click shows the rest), and the Manager. */
export const SixAgents: Story = { render: () => page(agentsFixture(6)) };

/** The same page at phone width: the header's two rows and the single-column layout. */
export const Narrow: Story = {
  render: () => page(manyAgentsFixture()),
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  globals: { viewport: { value: 'mobile1' } },
};

/**
 * The right sidebar's Code category maximized (a double click, or Shift+Enter,
 * on the right sidebar toggle): the session's continuous diff with the file
 * list pinned beside it.
 */
export const CodeWide: Story = {
  render: () =>
    page(defaultTaskDetailsFixture(), {
      expanded: 'right',
      filesListPinned: true,
      reviewTab: 'code',
    }),
};

/** The Code category at the full width with the list unpinned: the diffs alone, side by side. */
export const CodeWideDiffOnly: Story = {
  render: () => page(defaultTaskDetailsFixture(), { expanded: 'right', reviewTab: 'code' }),
};

/**
 * The right sidebar opened on its AREQs category (RS-AREQ9): the proposals that
 * need the operator (approve, reword, reject work over the stand-in), the
 * branch's AREQ changes, and the undelivered inventory.
 */
export const ReviewAreqs: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'areqs' }),
};

/** Spec Changes: each spec file's summary and AREQs, the wide-blast-radius file, the diffs. */
export const ReviewSpecChanges: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'spec' }),
};

/** Tests: the plan's Verification entries per milestone, failing first, the added ones marked. */
export const ReviewTests: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'tests' }),
};

/** Implementation Details: each milestone's text as written and its Key Source Files. */
export const ReviewImplementationDetails: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'implementation' }),
};

/** Code: the session's diff (Load Full File, the pinned list) and the context files. */
export const ReviewCode: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'code' }),
};

/** The review sidebar at the full width on Tests: the milestones reflow into columns of cards. */
export const ReviewTestsWide: Story = {
  render: () => page(defaultTaskDetailsFixture(), { expanded: 'right', reviewTab: 'tests' }),
};

// Recorded sessions (stories/fixtures/recorded/README.md): a real scenario run,
// its wire events replayed through the stand-in event bus.

/** GUI over the recorded Codex run: commands, edits, sub-agents, LLM requests. */
export const RecordedCodexGui: RecordedStory = {
  ...scenarioPicker(CODEX_ALL_EVENTS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={CODEX_ALL_EVENTS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'activity'))}
    </RecordedScenario>
  ),
};

/** GUI over the recorded Claude Code run: a read, a write, an edit, failed tools. */
export const RecordedClaudeCodeGui: RecordedStory = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'activity'))}
    </RecordedScenario>
  ),
};

/** GUI over the feed-coverage run: a new file, an edit, a pipeline, a failing command. */
export const RecordedFeedCoverageGui: RecordedStory = {
  ...scenarioPicker(WEBUI_FEED_COVERAGE),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={WEBUI_FEED_COVERAGE}>
      {recording => page(recordedTaskDetailsFixture(recording, 'activity'))}
    </RecordedScenario>
  ),
};

/** GUI over the feed-runs run: a long run of reads, a failure inside a run of commands. */
export const RecordedFeedRunsGui: RecordedStory = {
  ...scenarioPicker(WEBUI_FEED_RUNS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={WEBUI_FEED_RUNS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'activity'))}
    </RecordedScenario>
  ),
};

/** TUI over the recorded Codex run, replayed from `/pty` at its own pace (capped). */
export const RecordedCodexTui: RecordedStory = {
  ...scenarioPicker(CODEX_ALL_EVENTS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={CODEX_ALL_EVENTS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'terminal'))}
    </RecordedScenario>
  ),
};

/** TUI over the recorded Claude Code run (`claude -p` prints only its answer). */
export const RecordedClaudeCodeTui: RecordedStory = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'terminal'))}
    </RecordedScenario>
  ),
};

/** TUI over the feed-coverage run. */
export const RecordedFeedCoverageTui: RecordedStory = {
  ...scenarioPicker(WEBUI_FEED_COVERAGE),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={WEBUI_FEED_COVERAGE}>
      {recording => page(recordedTaskDetailsFixture(recording, 'terminal'))}
    </RecordedScenario>
  ),
};

/** TUI over the feed-runs run. */
export const RecordedFeedRunsTui: RecordedStory = {
  ...scenarioPicker(WEBUI_FEED_RUNS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={WEBUI_FEED_RUNS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'terminal'))}
    </RecordedScenario>
  ),
};

/** RAW LLM over the recorded Codex run: its 19 exchanges, the newest selected. */
export const RecordedCodexRawLlm: RecordedStory = {
  ...scenarioPicker(CODEX_ALL_EVENTS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={CODEX_ALL_EVENTS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'raw-llm'))}
    </RecordedScenario>
  ),
};

/** RAW LLM over the recorded Claude Code run. */
export const RecordedClaudeCodeRawLlm: RecordedStory = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'raw-llm'))}
    </RecordedScenario>
  ),
};

/** RAW LLM over the feed-coverage run. */
export const RecordedFeedCoverageRawLlm: RecordedStory = {
  ...scenarioPicker(WEBUI_FEED_COVERAGE),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={WEBUI_FEED_COVERAGE}>
      {recording => page(recordedTaskDetailsFixture(recording, 'raw-llm'))}
    </RecordedScenario>
  ),
};

/** RAW LLM over the feed-runs run. */
export const RecordedFeedRunsRawLlm: RecordedStory = {
  ...scenarioPicker(WEBUI_FEED_RUNS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={WEBUI_FEED_RUNS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'raw-llm'))}
    </RecordedScenario>
  ),
};

/**
 * A task whose session has an account (its `llm_usage` record names it): the account
 * services answer the runway chip, the popup and Switch Account (WPAR-AREQ3, WPAR-AREQ4).
 */
const accountPage = (account: StandInAccountFixture = defaultStandInAccount()) =>
  page(withStandInAccount(defaultTaskDetailsFixture(), account));

/** Waits for the runway chip, then opens the account popup from it. */
async function openAccountPopup() {
  await userEvent.click(await screen.findByTestId('status-chip-runway'));
  await expect(await screen.findByTestId('account-popup')).toBeVisible();
}

/** Opens the account popup's picker and chooses the option `id` (`account:<name>` or `strategy:<name>`). */
async function openPickerAndChoose(id: string) {
  await openAccountPopup();
  await userEvent.click(await screen.findByTestId('account-switch-button'));
  const option = await waitFor(() => {
    const found = document.querySelector(
      `[data-testid="account-picker-option"][data-option-id="${id}"]`,
    );
    if (!found) throw new Error(`no picker option ${id}`);
    return found as HTMLElement;
  });
  await userEvent.click(option);
}

/**
 * The runway chip in the centre group of the instructions card, naming the time until the
 * session's account rotates (SVSB-AREQ7). The chip is drawn from the account limits the
 * stand-in serves, and nothing else.
 */
export const RunwayChip: Story = {
  tags: ['account'],
  render: () => accountPage(),
  play: async () => {
    await expect(await screen.findByTestId('status-chip-runway')).toBeVisible();
  },
};

/** The account popup open from the runway chip: the account's windows, runway and alternates. */
export const AccountPopup: Story = {
  tags: ['account'],
  render: () => accountPage(),
  play: openAccountPopup,
};

/**
 * Switch Account chosen in the popup, then an alternate account picked: the confirmation
 * names the target and the cost of the switch, and nothing is sent until Confirm.
 */
export const AccountSwitchConfirm: Story = {
  tags: ['account'],
  render: () => accountPage(),
  play: async () => {
    await openPickerAndChoose('account:backup');
    await expect(await screen.findByTestId('account-picker-confirm')).toBeVisible();
    await expect(await screen.findByTestId('account-picker-confirm-item')).toHaveTextContent(
      'backup',
    );
  },
};

/**
 * A session launched with a named account: Switch Account is disabled and says why
 * (`pinned`); the popup lists no alternate.
 */
export const AccountPinned: Story = {
  tags: ['account'],
  render: () =>
    accountPage(
      defaultStandInAccount({ picker: { ...defaultStandInAccount().picker, pinned: true } }),
    ),
  play: async () => {
    await openAccountPopup();
    const button = await screen.findByTestId('account-switch-button');
    await expect(button).toHaveAttribute('aria-disabled', 'true');
    await expect(await screen.findByTestId('account-switch-reason')).toHaveTextContent('pinned');
  },
};

/**
 * A switch the hub refuses (`no_alternate`): the popup says so in words and the session
 * stays on its account.
 */
export const AccountSwitchRefused: Story = {
  tags: ['account'],
  render: () => accountPage(defaultStandInAccount({ refuse: 'no_alternate' })),
  play: async () => {
    await openPickerAndChoose('account:backup');
    await userEvent.click(await screen.findByTestId('account-picker-confirm-accept'));
    await expect(await screen.findByTestId('account-switch-notes')).toHaveTextContent(
      'Not switched',
    );
  },
};
