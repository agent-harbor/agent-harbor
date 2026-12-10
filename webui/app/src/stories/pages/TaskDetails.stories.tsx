/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task details page stories (specs/WebUI-Testing-Architecture.md, WTA-AREQ5).
 *
 * Every story renders the production `TaskDetailsPageView` driven by the
 * production `createTaskDetailsPageVM`, in the production `AppFrame`, over fake
 * services (`stand-ins/task-details.ts`). A story declares no component and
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
import { expect, screen, userEvent, waitFor, within } from 'storybook/test';

import { richFeedbackRequests } from '../fixtures/feedback';
import {
  ANSWERED_FEEDBACK_OPERATOR,
  ANSWERED_FEEDBACK_VIEWER,
  answeredFeedbackRequests,
} from '../fixtures/answered-feedback';
import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
import { planSessionSummary } from '@agent-harbor/webui-shared/viewmodel/__fixtures__/usage-summary';
import {
  agentsTaskDetailsFixture,
  defaultTaskDetailsFixture,
  haltsPopupTaskDetailsFixture,
  type TaskDetailsFixture,
} from '../../stand-ins/task-details';
import {
  createFakeWorkspaceSwitcher,
  EMPTY_INDEX_SUMMARY,
  LONG_NAME_WORKSPACE,
  pendingIndexSummary,
  STORY_WORKSPACES,
} from '../../stand-ins/workspaces';
import { standInIndexSummary } from '../../stand-ins/workspace-index';
import {
  defaultStandInAccount,
  withStandInAccount,
  type StandInAccountFixture,
} from '../../stand-ins/task-details-account';
import { page } from './task-details-page';
import {
  createStandInCall,
  createStandInCalls,
  STORY_CALL_REQUEST_RING,
  STORY_URGENT_RING,
  type StandInCallsOptions,
} from '../../stand-ins/calls';
import { recordedTaskDetailsFixture } from '../../stand-ins/recorded-task-details';
import { RecordedScenario, scenarioPicker, type ScenarioArgs } from './scenario-picker';
import { phoneStory, withKeyboardUp } from '../phone-frame';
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

/** A Manager, an implementation agent and two reviewers running. */
const manyAgentsFixture = () => agentsTaskDetailsFixture(4);

/**
 * The task details page as the operator reviews it: header, left sidebar,
 * activity, files. The GUI, TUI and LLM views serve a recorded run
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

/** Types into the task page's composer and waits for its completion menu. */
const typeInTaskComposer =
  (text: string) =>
  async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const input = await canvas.findByTestId('instructions-input', {}, { timeout: 10_000 });
    await userEvent.click(input);
    await userEvent.type(input, text);
    await expect(await canvas.findByTestId('autocomplete-list')).toBeVisible();
  };

/**
 * The task page's composer completing in the running session
 * (WAC-AREQ2): `@` lists the session workspace's files, the agent's
 * additions marked "added in this session".
 */
export const ComposerAutocompleteFiles: RecordedStory = {
  ...scenarioPicker(DEFAULT_RECORDING),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={DEFAULT_RECORDING}>
      {recording => page(defaultTaskDetailsFixture({}, recording))}
    </RecordedScenario>
  ),
  play: typeInTaskComposer('Check @compl'),
};

/** `/` in the running session: the agent's commands, then the workflows. */
export const ComposerAutocompleteCommands: RecordedStory = {
  ...scenarioPicker(DEFAULT_RECORDING),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={DEFAULT_RECORDING}>
      {recording => page(defaultTaskDetailsFixture({}, recording))}
    </RecordedScenario>
  ),
  play: typeInTaskComposer('/'),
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
 * The halts popup (SVSB-AREQ19, instruction-card.md CARD-15) open over the
 * instructions card's "N halts prevented" chip, anchored to it: the session's
 * published leaves by name, from the leaf table the server serves (generated
 * from the Rust table, `stand-ins/halts-popup.ts`), the same rows as the TUI
 * popup for this level; `Open analytics` last. The stream ends with the
 * cross-surface fixture's publication.
 */
export const HaltsPopup: Story = {
  render: () => page(haltsPopupTaskDetailsFixture()),
  play: async () => {
    await userEvent.click(await screen.findByTestId('task-health-chip-halts-prevented'));
    await expect(await screen.findByTestId('halts-popup')).toBeVisible();
  },
};

/**
 * The page of `HaltsPopup` with the popup still closed: no play step. The
 * browser check `webui_halts_chip_opens_popup`
 * (`e2e-tests/tests/task-details/`) clicks the chip itself here, so the chip
 * starts closed, and a play step that throws (Storybook then shows its error
 * display in place of the story) cannot hide the page it drives.
 */
export const HaltsChip: Story = {
  render: () => page(haltsPopupTaskDetailsFixture()),
};

/** The pie's popup switched to its Sessions view (TOP-15): the session tree. */
export const PiePopupSessions: Story = {
  render: () => page(defaultTaskDetailsFixture(), { progressOpen: true }),
  play: async () => {
    await userEvent.click(await screen.findByRole('button', { name: 'Sessions' }));
  },
};

/**
 * The model dialog open from the instructions card's centre group: the
 * models of the session's agent software, and the other agent programs.
 */
export const ModelDialog: Story = {
  render: () => page(defaultTaskDetailsFixture(), { modelDialog: { initialStep: 'choose' } }),
};

/**
 * Another agent software chosen (the recorded session runs Codex; Claude Code
 * is chosen): the confirmation that the session stops and resumes.
 */
export const ModelDialogAgentSwitch: Story = {
  render: () =>
    page(defaultTaskDetailsFixture(), {
      modelDialog: {
        initialStep: 'confirm',
        initialChoice: { agentId: 'claude-code', modelId: 'claude-sonnet-4-6' },
      },
    }),
};

/**
 * A model switch within the session's agent software (Codex) fails at the
 * server: the dialog stays open on the model list and says why.
 */
export const ModelSwitchFails: Story = {
  render: () =>
    page(
      { ...defaultTaskDetailsFixture(), models: { switchFails: 'the agent refused the model' } },
      {
        modelDialog: {
          initialStep: 'choose',
          initialChoice: { agentId: 'codex', modelId: 'gpt-5.2' },
        },
      },
    ), // Presses Switch model (and confirms an agent change) to reach the failure.
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const screen = within(canvasElement.ownerDocument.body);
    await userEvent.click(await screen.findByTestId('model-switch-apply'));
    const dialog = await screen.findByTestId('model-switch-dialog');
    if (dialog.getAttribute('data-step') === 'confirm') {
      await userEvent.click(await screen.findByTestId('model-switch-apply'));
    }
    await expect(await screen.findByTestId('model-switch-error')).toBeVisible();
  },
};

/**
 * A forked session (operator, 2026-11-21: "Fork name is part of the title. No
 * separate slot."): its record carries its parent's prompt, and the name
 * given at the fork is its AgentHarborFS branch's, so the header reads
 * `<title> · <fork name>`. The original session's title has no suffix.
 */
export const ForkedSession: Story = {
  render: () => {
    const base = defaultTaskDetailsFixture();
    const snapshot = {
      kind: 'snapshot' as const,
      id: 'snap-fork-point',
      contentId: 'ah1s:b3:fork',
    };
    return page({
      ...base,
      session: {
        ...base.session,
        forkedFrom: { parentSessionId: 'sess-parent', snapshot, branchId: 'ahfs-fork' },
        agentharborfsBranchId: 'ahfs-fork',
      } as typeof base.session,
      branches: [
        {
          id: 'ahfs-fork',
          name: 'try PKCE without the state cookie',
          workspacePath: '/workspaces/core-fork',
          sessionId: base.session.id,
          baseSnapshot: snapshot,
          headSnapshot: snapshot,
          createdAt: '2026-11-20T10:00:00Z',
          updatedAt: '2026-11-20T10:30:00Z',
        },
      ],
    });
  },
};

/**
 * A session holding a handle (SH-AREQ6; operator, 2026-11-30): the header's
 * title is the full `host:name`, with the prompt's title in its tooltip; the
 * sidebar's rows are titled by their handles' name part (the stand-in tree's
 * `oauth2`), never truncated, with the host in the tooltip. `Default` is the
 * same page for a session without one, which keeps its prompt's title.
 */
export const NamedSession: Story = {
  render: () => {
    const base = defaultTaskDetailsFixture();
    return page({
      ...base,
      session: {
        ...base.session,
        handle: {
          scope: 'host',
          qualifier: 'nixos-ci-bare-003',
          name: 'session-handles@agent-upgrades',
          display: 'nixos-ci-bare-003:session-handles@agent-upgrades',
        },
      } as typeof base.session,
    });
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const screen = within(canvasElement.ownerDocument.body);
    const crumbs = await screen.findByTestId('session-breadcrumbs');
    await expect(crumbs).toHaveTextContent('nixos-ci-bare-003:session-handles@agent-upgrades');
  },
};

/**
 * A session whose handle moved to another session (`--replace`): it is not
 * the session's name any more, so the header keeps the prompt's title and the
 * status bar's chip shows the handle struck through.
 */
export const SupersededHandle: Story = {
  render: () => {
    const base = defaultTaskDetailsFixture();
    return page({
      ...base,
      session: {
        ...base.session,
        handle: {
          scope: 'host',
          qualifier: 'nixos-ci-bare-003',
          name: 'session-handles@agent-upgrades',
          display: 'nixos-ci-bare-003:session-handles@agent-upgrades',
          superseded: true,
        },
      } as typeof base.session,
    });
  },
};

/**
 * The usage summary's spend split over the session's own model and `others`
 * (70/20/10 % of the total; all of it for the session's alone): the cost
 * popup's "By model".
 */
function withSpendByModel(fixture: TaskDetailsFixture, others: string[]): TaskDetailsFixture {
  const summary = planSessionSummary();
  const own = fixture.session.agent?.settings?.['model'];
  const models = [typeof own === 'string' && own ? own : 'gpt-5.1-codex', ...others];
  const shares = models.length === 1 ? [1] : [0.7, 0.2, 0.1].slice(0, models.length);
  const total = summary.cost.apiEquivalentMicroUsd;
  return {
    ...fixture,
    usageSummaries: [
      {
        ...summary,
        cost: {
          ...summary.cost,
          byModel: models.map((key, i) => ({
            key,
            apiEquivalentMicroUsd: Math.round(total * shares[i]!),
            realMicroUsd: Math.round(total * shares[i]!),
            requests: Math.max(1, Math.round(summary.requests * shares[i]!)),
          })),
        },
      },
    ],
  };
}

/** The spend popup with several models: the main session's and the sub-agents'. */
export const MultiModelSpend: Story = {
  render: () =>
    page(
      withSpendByModel({ ...defaultTaskDetailsFixture(), models: { multiModelSpend: true } }, [
        'claude-haiku-4-5',
        'claude-sonnet-4-6',
      ]),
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
  // Answer the open question; the hub refuses it, so the row says "Not sent"
  // with Retry beside it and the form keeps the answer (FB-6, FB-15).
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.type(
      await canvas.findByTestId('feedback-response-textarea'),
      '30 seconds, then revoke the family',
    );
    await userEvent.click(canvas.getByTestId('feedback-response-submit'));
    await canvas.findByTestId('feedback-request-row-error-fb-rotation-window');
    await canvas.findByTestId('feedback-request-retry-fb-rotation-window');
  },
};

/**
 * Answered questions in the feed (feedback.md FB-20): each leaves one row at
 * the moment of its answer, authored by whoever answered it — "You" for the
 * viewer's own answers, the other operator's name in the operator colour for
 * theirs — with the question, the answer and the time; a form's answer is
 * "Form answered" with its summary and a control that shows the JSON.
 */
export const FeedbackAnsweredInFeed: Story = {
  render: () => {
    const base = defaultTaskDetailsFixture();
    const events = (base.session as { recent_events?: unknown[] }).recent_events ?? [];
    return page({
      ...base,
      viewer: ANSWERED_FEEDBACK_VIEWER,
      feedback: [...(base.feedback ?? []), ...answeredFeedbackRequests(base.session.id, events)],
    });
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const rows = await waitFor(() => {
      const found = canvasElement.querySelectorAll<HTMLElement>('[data-answered-question]');
      expect(found).toHaveLength(3);
      return found;
    });
    const byId = (id: string) =>
      [...rows].find(row => row.getAttribute('data-answered-question') === id)!;
    await expect(byId('fb-answered-token-store').getAttribute('data-author')).toBe('self');
    const theirs = byId('fb-answered-rotation');
    await expect(theirs.getAttribute('data-author')).toBe('operator');
    await expect(theirs.textContent).toContain(ANSWERED_FEEDBACK_OPERATOR);
    await expect(theirs.textContent).toContain('Approved');
    const form = byId('fb-answered-limits');
    await expect(form.textContent).toContain('Form answered');
    await userEvent.click(within(form).getByRole('button', { name: 'Show JSON' }));
    await within(form).findByText(/"maxFamilySize": 12/);
  },
};

/** The pie's popup when the clipboard refuses: the copy button says "Copy failed". */
export const PiePopupClipboardRefuses: Story = {
  render: () =>
    page({ ...defaultTaskDetailsFixture(), clipboardRefuses: true }, { progressOpen: true }),
  // The branch's Copy, refused: the button says so.
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = within(canvasElement.ownerDocument.body);
    const copy = await body.findByTestId('task-progress-branch-copy');
    await userEvent.click(copy);
    await waitFor(() => expect(copy.getAttribute('data-state')).toBe('failed'));
  },
};

/**
 * The agent keeps working: the stand-in streams a thinking event every 0.8 s.
 * The feed follows while it is at the bottom; scroll up (wheel, keys, touch,
 * the scrollbar) and it stays where you are; scroll back to the very bottom
 * and it follows again. The play scrolls up and waits for new events: Jump to
 * latest, the small round button in the feed's bottom-right corner, with the
 * count of events since (FEED-51); a click on it follows again.
 */
export const StreamingFeed: Story = {
  render: () => page({ ...defaultTaskDetailsFixture(), streamMs: 800 }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const scroller = await canvas.findByTestId('activity-timeline-scroll-container');
    await waitFor(() => expect(scroller.scrollHeight).toBeGreaterThan(0));
    scroller.dispatchEvent(new WheelEvent('wheel', { deltaY: -400, bubbles: true }));
    scroller.scrollBy({ top: -400 });
    const jump = await canvas.findByTestId('jump-to-latest-button');
    await canvas.findByTestId('unseen-event-count', undefined, { timeout: 5000 });
    await expect(jump.getAttribute('aria-label')).toMatch(/^Jump to latest \(\d+ new\)$/);
  },
};

/**
 * Hovers a feed's branch insertion point (`at`: its index, negative from the
 * end) and clicks its Fork here: the Instructions Card moves to the point.
 */
const forkAt = async (canvasElement: HTMLElement, at: number) => {
  const canvas = within(canvasElement);
  const points = await waitFor(
    () => {
      const found = canvasElement.querySelectorAll<HTMLElement>(
        '[data-testid="branch-insertion-point"]',
      );
      expect(found.length).toBeGreaterThan(4);
      return [...found];
    },
    { timeout: 10_000 },
  );
  const point = points.at(at)!;
  point.scrollIntoView({ block: 'center' });
  await userEvent.hover(point);
  await userEvent.click(await within(point).findByTestId('branch-insertion-button'));
  const slot = await canvas.findByTestId('fork-composer-slot');
  await waitFor(() =>
    expect(slot.querySelector('[data-testid="instructions-card"]')).not.toBeNull(),
  );
  return { canvas, slot };
};

/**
 * Scrolls the feed away from the fork point (to its far end) until the card
 * sticks to `edge`: the top edge when the point is above (scrolled to the
 * bottom), the bottom edge when it is below (scrolled to the top).
 */
const stickTo = async (canvasElement: HTMLElement, edge: 'top' | 'bottom') => {
  const scroller = within(canvasElement).getByTestId('activity-timeline-scroll-container');
  scroller.dispatchEvent(
    new WheelEvent('wheel', { deltaY: edge === 'bottom' ? -400 : 400, bubbles: true }),
  );
  scroller.scrollTop = edge === 'bottom' ? 0 : scroller.scrollHeight;
  await waitFor(() =>
    expect(within(canvasElement).getByTestId('fork-composer-slot').getAttribute('data-edge')).toBe(
      edge,
    ),
  );
};

/**
 * A pending fork, inline (TDP-AREQ7; the operator, 2026-11-25: "clicking fork
 * here was supposed to move the insturction card to the position where the
 * fork starts"): after Fork here the Instructions Card itself stands in the
 * feed at the fork point, the rows past it dimmed, the bottom slot empty.
 * Inline the place says it: no label, only the × at the card's top right.
 * Sending starts the fork; the × or Esc cancels.
 */
export const CardForkMode: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const { canvas, slot } = await forkAt(canvasElement, -4);
    slot.scrollIntoView({ block: 'center' });
    await waitFor(() => expect(slot.getAttribute('data-edge')).toBe('inline'));
    await expect(canvas.queryByTestId('fork-indicator')).toBeNull();
    await expect(canvas.getByTestId('fork-inline-dismiss')).toHaveAccessibleName('Cancel the fork');
  },
};

/**
 * The same fork scrolled past (the fork point above the viewport): the card
 * sticks to the feed's top edge, and its header strip reads "Fork
 * Instructions · from HH:MM ↑" (a click scrolls back to the point) with its ×.
 */
export const CardForkStuckTop: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const { canvas } = await forkAt(canvasElement, 1);
    await stickTo(canvasElement, 'top');
    await expect(canvas.getByTestId('fork-direction')).toHaveTextContent('↑');
  },
};

/**
 * The fork point below the viewport: the card sticks to the feed's bottom
 * edge, its strip pointing down ("↓").
 */
export const CardForkStuckBottom: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const { canvas } = await forkAt(canvasElement, -2);
    await stickTo(canvasElement, 'bottom');
    await expect(canvas.getByTestId('fork-direction')).toHaveTextContent('↓');
  },
};

/**
 * The stuck fork cancelled with its strip's ×: the card is back at the
 * bottom with its normal placeholder and send, nothing dimmed.
 */
export const CardForkDismissed: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const { canvas } = await forkAt(canvasElement, 1);
    await stickTo(canvasElement, 'top');
    await userEvent.click(
      within(canvas.getByTestId('fork-indicator')).getByRole('button', {
        name: 'Cancel the fork',
      }),
    );
    await waitFor(() => expect(canvas.queryByTestId('fork-composer-slot')).toBeNull());
    await expect(canvasElement.querySelectorAll('[data-dimmed]')).toHaveLength(0);
    await expect(
      canvas
        .getByTestId('instructions-card-host')
        .querySelector('[data-testid="instructions-card"]'),
    ).not.toBeNull();
  },
};

/**
 * The Terminal view of a live session, watched only: the instructions card
 * collapses to its bottom row (the view switch, the Watch only switch, the
 * spend and the context indicators; the operator, 2026-11-19). With Watch only
 * on, the strip above the terminal says that typing is not sent and the
 * cursor is hidden (VIEW-6, VIEW-8); turn the switch off to type.
 */
export const TerminalView: RecordedStory = {
  ...scenarioPicker(DEFAULT_RECORDING),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={DEFAULT_RECORDING}>
      {recording => page(defaultTaskDetailsFixture({ centerView: 'terminal' }, recording))}
    </RecordedScenario>
  ),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const watchOnly = await canvas.findByTestId('terminal-watch-only-toggle');
    if (watchOnly.getAttribute('aria-checked') !== 'true') await userEvent.click(watchOnly);
    await expect(await canvas.findByTestId('terminal-readonly-reason')).toBeVisible();
  },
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
export const OneAgent: Story = { render: () => page(agentsTaskDetailsFixture(1)) };

/** Two live agents: the implementation agent and the Manager with its chevron. */
export const TwoAgents: Story = { render: () => page(agentsTaskDetailsFixture(2)) };

/** Three live agents: the avatars overlap slightly. */
export const ThreeAgents: Story = { render: () => page(agentsTaskDetailsFixture(3)) };

/** Six live agents: three leaf avatars, then "+2" (a click shows the rest), and the Manager. */
export const SixAgents: Story = { render: () => page(agentsTaskDetailsFixture(6)) };

/** The same page at phone width: the header's two rows and the single-column layout. */
export const Narrow: Story = {
  render: () => page(manyAgentsFixture()),
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  globals: { viewport: { value: 'mobile1' } },
};

/** A custom Storybook viewport `w<width>` (the canvas's size in the manager). */
const viewportAt = (width: number) => ({
  parameters: {
    viewport: {
      options: {
        [`w${width}`]: { name: `${width} px`, styles: { width: `${width}px`, height: '900px' } },
      },
    },
  },
  globals: { viewport: { value: `w${width}` } },
});

/**
 * A play function that shows a sidebar with its top-bar toggle, unless it is
 * already shown (a capture at a desktop width keeps the page as it is).
 */
const showSidebar =
  (side: 'left' | 'right') =>
  async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const toggle = await canvas.findByTestId(`task-details-${side}-sidebar-toggle`);
    if (toggle.getAttribute('aria-pressed') !== 'true') await userEvent.click(toggle);
    const panel = side === 'left' ? 'task-details-task-list-panel' : 'task-details-files-panel';
    await waitFor(() => expect(canvas.getByTestId(panel)).toBeVisible());
  };

/**
 * 700 px (WUI-SH-12: below 808 px one sidebar at a time): the page opens
 * alone, and the right toggle shows the changes beside the centre; opening the
 * left sidebar then would hide them.
 */
export const MediumOneSidebar: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  ...viewportAt(700),
  play: showSidebar('right'),
};

/**
 * 480 px (WUI-SH-12: below 584 px no sidebar fits beside the centre): the
 * right toggle opens the changes as a full-screen overlay with its own close
 * button; Escape closes it.
 */
export const NarrowChangesOverlay: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  ...viewportAt(480),
  play: showSidebar('right'),
};

// -----------------------------------------------------------------------------
// The breadcrumb's workspace item: its issue and AREQ counters (TOP-60..TOP-63)
// -----------------------------------------------------------------------------

/** The counts on their way: two skeletons of the counters' size (WSIX-AREQ2). */
export const WorkspaceCountersLoading: Story = {
  render: () =>
    page(
      defaultTaskDetailsFixture({
        workspaceSwitcher: createFakeWorkspaceSwitcher({ loadIndexSummary: pendingIndexSummary }),
      }),
    ),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const crumb = await within(canvasElement).findByTestId('workspace-crumb-counters');
    expect(within(crumb).getByTestId('workspace-counters-loading')).toBeVisible();
  },
};

/** A workspace with nothing live and nothing outstanding: `0` and `0`, shown. */
export const WorkspaceCountersZero: Story = {
  render: () =>
    page(
      defaultTaskDetailsFixture({
        workspaceSwitcher: createFakeWorkspaceSwitcher({
          loadIndexSummary: async () => EMPTY_INDEX_SUMMARY,
        }),
      }),
    ),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const crumb = await within(canvasElement).findByTestId('workspace-crumb-counters');
    await waitFor(() =>
      expect(within(crumb).getByTestId('workspace-counter-issues')).toHaveTextContent('0'),
    );
    expect(within(crumb).getByTestId('workspace-counter-areqs')).toHaveTextContent('0');
  },
};

/** The server does not host the checkout (409): no counters, the name and its ▾ only. */
export const WorkspaceCountersUnavailable: Story = {
  render: () =>
    page(
      defaultTaskDetailsFixture({
        workspaceSwitcher: createFakeWorkspaceSwitcher({
          loadIndexSummary: () => Promise.reject(new Error('409: not hosted')),
        }),
      }),
    ),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const crumb = await within(canvasElement).findByTestId('workspace-crumb-counters');
    await waitFor(() => expect(crumb.getAttribute('data-state')).toBe('unavailable'));
    expect(within(crumb).queryByRole('link')).toBeNull();
  },
};

const LONG_TITLE =
  'Migrate the OAuth2 token store from the legacy session table to the encrypted ' +
  'key-value backend, keeping refresh tokens valid across the rollout and documenting the fallback';

/** A long task title and a long workspace name: the name and then the title truncate. */
function longNamesFixture(): TaskDetailsFixture {
  const base = defaultTaskDetailsFixture();
  return {
    ...base,
    session: { ...base.session, prompt: LONG_TITLE },
    workspaceSwitcher: createFakeWorkspaceSwitcher({
      workspaces: [...STORY_WORKSPACES, LONG_NAME_WORKSPACE],
      current: LONG_NAME_WORKSPACE,
      // The long-named workspace shows this repository's counts.
      loadIndexSummary: () => standInIndexSummary('ws-agent-harbor'),
    }),
  };
}

export const LongNames: Story = { render: () => page(longNamesFixture()) };

/**
 * The same at 900 px: only the workspace's initials beside its counters, so
 * the title keeps its 120 px (TOP-37, TOP-61).
 */
export const LongNames900: Story = {
  render: () => page(longNamesFixture()),
  parameters: {
    viewport: {
      options: { w900: { name: '900 px', styles: { width: '900px', height: '1000px' } } },
    },
  },
  globals: { viewport: { value: 'w900' } },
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
  // `yarn test:storybook --includeTags header-alignment` runs this check alone.
  tags: ['header-alignment'],
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await expectFilterBoxesAligned(canvasElement);
  },
};

/** The widths the header alignment is checked at: both sidebars beside the centre at each. */
const HEADER_ALIGNMENT_WIDTHS = [1600, 1280, 1000, 900];

/**
 * The header invariant (RSB-1, LSB-52, LSB-53): the left sidebar's filter box
 * and the right sidebar's start at the same y, within 0.5 px, at every width
 * where both sidebars sit beside the centre. The page is narrowed by its
 * root's width (the shell follows it), so one run checks every width; the
 * Storybook test runner runs it (`yarn test:storybook`; alone with
 * `--includeTags header-alignment`).
 */
async function expectFilterBoxesAligned(canvasElement: HTMLElement): Promise<void> {
  const leftFilter = () =>
    canvasElement.querySelector<HTMLElement>(
      '[data-testid="left-sidebar"] [data-testid="history-search"]',
    );
  const rightFilter = () =>
    canvasElement.querySelector<HTMLElement>('[data-testid="changes-filter"]');
  await waitFor(() => {
    expect(leftFilter()).not.toBeNull();
    expect(rightFilter()).not.toBeNull();
  });
  const frame = () => new Promise(resolve => requestAnimationFrame(() => resolve(undefined)));
  const width = canvasElement.style.width;
  try {
    for (const w of HEADER_ALIGNMENT_WIDTHS) {
      canvasElement.style.width = `${w}px`;
      // The shell's resize observer re-fits the columns before the next paint.
      await frame();
      await frame();
      const left = leftFilter()!.getBoundingClientRect().top;
      const right = rightFilter()!.getBoundingClientRect().top;
      expect(
        Math.abs(left - right),
        `filter boxes at ${w} px: left ${left}, right ${right}`,
      ).toBeLessThanOrEqual(0.5);
    }
  } finally {
    canvasElement.style.width = width;
  }
}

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

// Popups open (the design review's `popups` group, specs/Design-System/WebUI/README.md):
// each story opens one popup the way the operator does, by clicking (or
// hovering) its real trigger in a play function, and waits until it shows.
// The stand-in services drive the popup's content; the page is unchanged.

/** A play function: activate the trigger with test id `trigger`, then wait for the popup. */
function openPopup(
  trigger: string,
  popup: (screen: ReturnType<typeof within>) => Promise<HTMLElement>,
  how: 'click' | 'hover' | 'focus' = 'click',
) {
  return async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    // Popups may portal out of the story root, so look for them in the whole document.
    const screen = within(canvasElement.ownerDocument.body);
    const target = (await canvas.findAllByTestId(trigger))[0]!;
    // A tick of the strip opens its popup on focus (keyboard) or under the real pointer.
    if (how === 'focus') target.focus();
    else if (how === 'hover') await userEvent.hover(target);
    else await userEvent.click(target);
    await expect(await popup(screen)).toBeVisible();
  };
}

/** The Share popup (share-button): what and how to share, the link, the Download section. */
export const ShareMenuOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('share-button', s => s.findByTestId('share-menu')),
};

/** The Open in IDE editor chooser (the chevron beside Open in IDE). */
export const OpenInIdeMenuOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('open-ide-editor-toggle', s => s.findByTestId('open-ide-editor-menu')),
};

/** The priority light's menu: urgent, high, normal, low. */
export const PriorityMenuOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('priority-light', s => s.findByTestId('priority-light-menu')),
};

/** The workspace switcher at the head of the crumbs, open. */
export const WorkspaceSwitcherOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('workspace-switcher-trigger', s =>
    s.findByRole('dialog', { name: 'Select workspace' }),
  ),
};

/** The hamburger menu: every navigation destination. */
export const HamburgerMenuOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('nav-hamburger-menu', s => s.findByTestId('nav-hamburger-menu-panel')),
};

/** The session crumb's dropdown: the task's sessions as a graph. */
export const SessionNavigatorOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('breadcrumb-dropdown-session-detail', s => s.findByTestId('session-navigator')),
};

/** The status bar's bell: the inbox list of what waits for the operator. */
export const InboxListOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('input-required-trigger', s => s.findByTestId('inbox-list')),
};

/**
 * The context chip's popup: the context window's breakdown. The chip shows
 * from ~1440 px, so the page opens the popup (as MultiModelSpend does) rather
 * than a play function clicking a chip a narrow test viewport hides.
 */
export const ContextPopup: Story = {
  render: () => page(defaultTaskDetailsFixture(), { usagePopup: 'context' }),
};

/** The spend chip's popup with one model, the session's (MultiModelSpend shows several). */
export const CostPopupOpen: Story = {
  render: () => page(withSpendByModel(defaultTaskDetailsFixture(), []), { usagePopup: 'cost' }),
};

/** The changes filter's `?` completion: the filter language's keys. */
export const ChangesFilterHelpOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.type(await canvas.findByTestId('changes-filter-input'), '?');
    await expect(
      await within(canvasElement.ownerDocument.body).findByTestId('history-completion-popup'),
    ).toBeVisible();
  },
};

/** The changes filter's options panel: grouping, status and branch filters. */
export const ChangesFilterOptionsOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('changes-filter-advanced-toggle', s => s.findByTestId('changes-filter-panel')),
};

/** The left sidebar's History advanced search panel. */
export const HistorySearchOptionsOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('history-advanced-toggle', s => s.findByTestId('history-advanced-panel')),
};

/** The feed row's ⋯ menu. */
export const RowMenuOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  // The feed's row menu opens from a row's context menu (the menu key or a
  // right click); raised from the keyboard it opens at the row's top right.
  // The last row on screen that has actions takes it (the feed sits at its
  // bottom: the first rows are scrolled out, and a menu at their top right
  // would open above the viewport).
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const doc = canvasElement.ownerDocument;
    const view = doc.defaultView!;
    await waitFor(() => expect(canvasElement.querySelector('[data-feed-row]')).not.toBeNull());
    await waitFor(() => {
      const onScreen = [...canvasElement.querySelectorAll('[data-feed-row]')].filter(row => {
        const rect = row.getBoundingClientRect();
        return rect.height > 0 && rect.top >= 0 && rect.top + 24 < view.innerHeight - 160;
      });
      for (const row of onScreen.reverse()) {
        if (doc.querySelector('[data-af-menu]')) break;
        row.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }));
      }
      expect(doc.querySelector('[data-af-menu]')).not.toBeNull();
    });
  },
};

/** The Advanced Launch dialog, from the composer's ≡ button. */
export const AdvancedLaunchOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup('options-button', s => s.findByTestId('launch-options-apply')),
};

/** The timeline strip's popup over a commit marker (focused). */
export const TimelineMarkerPopupOpen: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: openPopup(
    'activity-strip-marker-m-commit-1',
    s => s.findByTestId('activity-strip-popup'),
    'focus',
  ),
};

/** The lightbox: a feedback request's mockup in full screen (FeedbackMockups, then Full screen). */
export const FeedbackLightboxOpen: Story = {
  render: () => page(richFeedbackFixture(), { openFeedbackId: 'fb-signin-mockup' }),
  play: openPopup('feedback-attachment-fullscreen', s => s.findByTestId('feedback-fullscreen')),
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

/** LLM over the recorded Codex run: its 19 exchanges, the newest selected. */
export const RecordedCodexRawLlm: RecordedStory = {
  ...scenarioPicker(CODEX_ALL_EVENTS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={CODEX_ALL_EVENTS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'raw-llm'))}
    </RecordedScenario>
  ),
};

/** LLM over the recorded Claude Code run. */
export const RecordedClaudeCodeRawLlm: RecordedStory = {
  ...scenarioPicker(CLAUDE_CODE_ALL_EVENTS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={CLAUDE_CODE_ALL_EVENTS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'raw-llm'))}
    </RecordedScenario>
  ),
};

/** LLM over the feed-coverage run. */
export const RecordedFeedCoverageRawLlm: RecordedStory = {
  ...scenarioPicker(WEBUI_FEED_COVERAGE),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={WEBUI_FEED_COVERAGE}>
      {recording => page(recordedTaskDetailsFixture(recording, 'raw-llm'))}
    </RecordedScenario>
  ),
};

/** LLM over the feed-runs run. */
export const RecordedFeedRunsRawLlm: RecordedStory = {
  ...scenarioPicker(WEBUI_FEED_RUNS),
  render: (args: ScenarioArgs) => (
    <RecordedScenario scenario={args.scenario} initial={WEBUI_FEED_RUNS}>
      {recording => page(recordedTaskDetailsFixture(recording, 'raw-llm'))}
    </RecordedScenario>
  ),
};

/**
 * How long the account stories wait for a popup or control to appear. The popup's limits are
 * read over the stand-in services, and the default 1s of `findBy*` is too short under test load.
 */
const SLOW = { timeout: 10_000 };

/**
 * A task whose session has an account (its `llm_usage` record names it): the account
 * services answer the runway chip, the popup and Switch Account (WPAR-AREQ3, WPAR-AREQ4).
 * Both sidebars are collapsed (as CenterOnly does): the instructions card is then wide enough
 * for its centre group, which the card shows only at 540px and wider (`@min-[540px]:flex`).
 */
const accountPage = (account: StandInAccountFixture = defaultStandInAccount()) =>
  page(withStandInAccount(defaultTaskDetailsFixture(), account), {
    taskListVisible: false,
    filesVisible: false,
  });

/** Waits for the runway chip, then opens the account popup from it. */
async function openAccountPopup() {
  // The runway chip joins the row when the account's limits arrive, and the row then re-renders:
  // a click on the chip as it was may land on a detached button. So click until the popup shows,
  // clicking only while it is closed (a second click would close it again).
  await waitFor(async () => {
    if (!screen.queryByTestId('account-popup')) {
      await userEvent.click(await screen.findByTestId('status-chip-runway', {}, SLOW));
    }
    if (!screen.queryByTestId('account-popup')) throw new Error('the account popup is not open');
  }, SLOW);
  await expect(await screen.findByTestId('account-popup', {}, SLOW)).toBeVisible();
}

/** Opens the account popup's picker and chooses the option `id` (`account:<name>` or `strategy:<name>`). */
async function openPickerAndChoose(id: string) {
  await openAccountPopup();
  await userEvent.click(await screen.findByTestId('account-switch-button', {}, SLOW));
  const option = await waitFor(() => {
    const found = document.querySelector(
      `[data-testid="account-picker-option"][data-option-id="${id}"]`,
    );
    if (!found) throw new Error(`no picker option ${id}`);
    return found as HTMLElement;
  }, SLOW);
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
    await expect(await screen.findByTestId('status-chip-runway', {}, SLOW)).toBeVisible();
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
    await expect(await screen.findByTestId('account-picker-confirm', {}, SLOW)).toBeVisible();
    await expect(
      await screen.findByTestId('account-picker-confirm-item', {}, SLOW),
    ).toHaveTextContent('backup');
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
    const button = await screen.findByTestId('account-switch-button', {}, SLOW);
    await expect(button).toHaveAttribute('aria-disabled', 'true');
    await expect(await screen.findByTestId('account-switch-reason', {}, SLOW)).toHaveTextContent(
      'pinned',
    );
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
    await userEvent.click(await screen.findByTestId('account-picker-confirm-accept', {}, SLOW));
    await expect(await screen.findByTestId('account-switch-notes', {}, SLOW)).toHaveTextContent(
      'Not switched',
    );
  },
};

/**
 * The spending popup open over a session with an account (SVSB-AREQ17, WPAR-AREQ1): right
 * below Show real cost, the account in use with its plan and its 5-hour and weekly limits with
 * their resets; a click on the account opens the account popup in the spending popup's place.
 */
export const SpendPopupAccount: Story = {
  tags: ['account'],
  render: () =>
    page(
      withStandInAccount(
        withSpendByModel(defaultTaskDetailsFixture(), []),
        defaultStandInAccount(),
      ),
      {
        taskListVisible: false,
        filesVisible: false,
        usagePopup: 'cost',
      },
    ),
  play: async () => {
    await expect(await screen.findByTestId('cost-popup', {}, SLOW)).toBeVisible();
    const name = await screen.findByTestId('cost-popup-account-name', {}, SLOW);
    await expect(name).toHaveTextContent('work-api · max_20x');
    await waitFor(
      () =>
        expect(screen.getByTestId('cost-popup-limits').textContent).toMatch(
          /^5h 62%, resets 2h\d+m\u00a0· week 31%, resets 3d4h$/,
        ),
      SLOW,
    );
    await userEvent.click(name);
    await expect(await screen.findByTestId('account-popup', {}, SLOW)).toBeVisible();
    await expect(screen.queryByTestId('cost-popup')).toBeNull();
  },
};

// ---------------------------------------------------------------------------
// A call ringing over the page (specs/WebUI-PRD.md § Incoming Calls,
// WCALL-AREQ1): the shell's ring toast over the task page, from the calls
// stand-in (stand-ins/calls.ts; no network, no microphone).
// ---------------------------------------------------------------------------

/** The task page with a call ringing over it. */
const ringingPage = (calls: StandInCallsOptions) =>
  page(defaultTaskDetailsFixture(), {}, { calls: createStandInCalls(calls).services });

/** An urgent call: its reason and Why now first, then the situation; Answer, Decline, Later, Text me instead. */
export const RingUrgentCall: Story = {
  tags: ['calls'],
  render: () => ringingPage({ rings: [STORY_URGENT_RING] }),
  play: async () => {
    const toast = await screen.findByTestId('call-ring-toast', {}, SLOW);
    await expect(toast).toHaveTextContent('Why now');
    await expect(within(toast).getByRole('button', { name: /^Text me instead/ })).toBeVisible();
  },
};

/** A call request from the Manager: who asks and the first question; no Text me. */
export const RingCallRequest: Story = {
  tags: ['calls'],
  render: () => ringingPage({ rings: [STORY_CALL_REQUEST_RING] }),
  play: async () => {
    const toast = await screen.findByTestId('call-ring-toast', {}, SLOW);
    await expect(toast).toHaveTextContent('the Manager');
    await expect(within(toast).queryByRole('button', { name: /^Text me instead/ })).toBeNull();
  },
};

/** Answered on another surface first: the toast says where, then leaves. */
export const RingAnsweredElsewhere: Story = {
  tags: ['calls'],
  render: () =>
    ringingPage({
      rings: [STORY_URGENT_RING],
      then: [
        {
          event: 'ring_ended',
          ringId: STORY_URGENT_RING.ringId,
          outcome: 'answered',
          by: { id: 'phone-1', label: 'Phone' },
        },
      ],
    }),
  play: async () => {
    await expect(await screen.findByTestId('incoming-notice', {}, SLOW)).toHaveTextContent('Phone');
  },
};

/** Nobody answered within the ring's time: "Missed call". */
export const RingMissed: Story = {
  tags: ['calls'],
  render: () =>
    ringingPage({
      rings: [STORY_URGENT_RING],
      then: [{ event: 'ring_ended', ringId: STORY_URGENT_RING.ringId, outcome: 'unanswered' }],
    }),
  play: async () => {
    await expect(await screen.findByTestId('incoming-notice', {}, SLOW)).toHaveTextContent(
      /missed/i,
    );
  },
};

/** The microphone refused on Answer: the ring keeps ringing and offers Text me instead. */
export const RingMicrophoneBlocked: Story = {
  tags: ['calls'],
  render: () => ringingPage({ rings: [STORY_URGENT_RING], microphone: 'denied' }),
  play: async () => {
    const toast = await screen.findByTestId('call-ring-toast', {}, SLOW);
    await userEvent.click(within(toast).getByRole('button', { name: /^Answer/ }));
    await expect(await screen.findByTestId('incoming-notice', {}, SLOW)).toBeVisible();
    await expect(within(toast).getByRole('button', { name: /^Text me instead/ })).toBeVisible();
  },
};

/**
 * Answered here: the call panel takes the right sidebar's place, and collapses
 * into the call bar, giving the sidebar back (WCALL-AREQ4).
 */
export const RingAnsweredCallPanel: Story = {
  tags: ['calls'],
  render: () =>
    page(
      defaultTaskDetailsFixture(),
      {},
      {
        calls: createStandInCalls({ rings: [STORY_URGENT_RING] }).services,
        answeredCalls: { call: createStandInCall().services },
      },
    ),
  play: async () => {
    const toast = await screen.findByTestId('call-ring-toast', {}, SLOW);
    await userEvent.click(within(toast).getByRole('button', { name: /^Answer/ }));
    const panel = await screen.findByTestId('active-call-panel', {}, SLOW);
    await expect(panel).toBeVisible();
    await expect(screen.getByTestId('task-details-files-panel')).toContainElement(panel);
    await expect(screen.getByTestId('task-details-review-sidebar')).not.toBeVisible();
    await userEvent.click(screen.getByTestId('call-collapse'));
    await expect(await screen.findByTestId('call-bar', {}, SLOW)).toBeVisible();
    await expect(screen.getByTestId('task-details-review-sidebar')).toBeVisible();
  },
};

/**
 * A live call on a 360 px phone with the on-screen keyboard up
 * (specs/WebUI-PRD.md WUI-PHONE-AREQ1, WCALL-AREQ4): the rest of the bottom
 * band steps aside and the call bar stays, with its microphone state and
 * Hang up in reach. The keyboard is simulated (phone-frame.tsx).
 */
export const PhoneKeyboardLiveCall: Story = {
  ...RingAnsweredCallPanel,
  ...phoneStory('phone360'),
  beforeEach: withKeyboardUp,
  // Not RingAnsweredCallPanel's play: below the narrow breakpoint the panel
  // is the call page's full-size layout, not the right sidebar's place
  // (WCALL-AREQ7), so only the answer and the collapse are shared.
  play: async () => {
    const toast = await screen.findByTestId('call-ring-toast', {}, SLOW);
    await userEvent.click(within(toast).getByRole('button', { name: /^Answer/ }));
    await expect(await screen.findByTestId('active-call-panel', {}, SLOW)).toBeVisible();
    await userEvent.click(screen.getByTestId('call-collapse'));
    await expect(await screen.findByTestId('call-bar', {}, SLOW)).toBeVisible();
    await expect(
      within(screen.getByTestId('call-bar')).getByRole('button', { name: /Hang up/ }),
    ).toBeVisible();
    await expect(screen.getByTestId('app-footer')).not.toBeVisible();
  },
};

/**
 * The task page on an iPhone 13, installed (specs/WebUI-PRD.md
 * WUI-PHONE-AREQ1): the sidebars collapse to their toggles, and the top and
 * bottom bands pad by the notch and the home indicator.
 */
export const DefaultIPhone: RecordedStory = { ...Default, ...phoneStory('iphone13') };

/** The same on a Pixel 7. */
export const DefaultPixel: RecordedStory = { ...Default, ...phoneStory('pixel7') };
