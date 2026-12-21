/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page (specs/WebUI-PRD.md § Home: the Conversation Page) over the
 * home fixture: the very View and ViewModel the `/home` and `/c/:id` routes
 * render (WTA-AREQ3/4), with navigation kept inside the story. One story per
 * state the operator reviews: a new and an open conversation, loading,
 * empty, a server error, a missing conversation, the mock banner, the
 * deployment note, a real workspace's number of active branches, and the changes
 * sidebar's placeholder. Every story injects the changes stand-in
 * (`stand-ins/changes.ts`), a fake inbox (the top bar's ‹ Prev, bell and Next ›) and a fake
 * workspace switcher, as the /home demo shows them.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { HomePageView } from '../../pages/home/HomePageView';
import { HomeQuestionsUnavailable, type Initiative } from '../../pages/home/types';
import { createFixtureLaunch } from '../../stand-ins/home-launch';
import { AnswerNotAcceptedError } from '@agent-harbor/rest-client';
import { createMockChangesApi } from '../../stand-ins/changes';
import { createFixtureHomeApi } from '../../stand-ins/home';
import {
  createStandInHomeFleetServices,
  LARGE_MONOREPO_FOOTPRINT,
  STANDARD_WORKSPACE_FOOTPRINT,
} from '../../stand-ins/home-fleet';
import { page } from './home-page';
import { phoneStory } from '../phone-frame';

const meta = {
  title: 'Pages/Home',
  component: HomePageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof HomePageView>;

export default meta;
type Story = StoryObj<typeof meta>;

const never = <T,>() => new Promise<T>(() => {});
const failing = (status: number) => () =>
  Promise.reject(new Error(`GET /api/v1/manager/conversations: ${status}`));

/** `n` lone-plan initiatives, as a workspace whose plans name no `:initiative:` has. */
function manyInitiatives(n: number): Initiative[] {
  return Array.from({ length: n }, (_, i) => {
    const id = `agent-harbor:milestones/plan-${i}.milestones.org`;
    const total = 5 + (i % 15);
    return {
      id,
      title: `Plan ${i + 1}`,
      state: 'running',
      undeliveredAreqs: i % 4,
      campaigns: [
        {
          id,
          title: `Plan ${i + 1}`,
          repo: 'agent-harbor',
          planPath: `milestones/plan-${i}.milestones.org`,
          branch: `plan-${i}`,
          state: 'running',
          milestonesCompleted: i % total,
          milestonesTotal: total,
          currentMilestone: null,
          manager: null,
          sessionIds: [],
        },
      ],
    };
  });
}

/** The app's start page: a new conversation (WHOME-AREQ1). */
export const NewConversation: Story = { render: () => page() };

/**
 * The new conversation's Advanced Launch dialog, opened from the composer's
 * ≡ button (the design review's `popups` group).
 */
export const AdvancedLaunchOpen: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await userEvent.click(await within(canvasElement).findByTestId('options-button'));
    await expect(
      await within(canvasElement.ownerDocument.body).findByTestId('launch-options-apply'),
    ).toBeVisible();
  },
};

/** Types into the composer, as the operator does, with the caret at the end. */
async function typeInComposer(canvasElement: HTMLElement, text: string) {
  const input = (await within(canvasElement).findByTestId(
    'instructions-input',
  )) as HTMLTextAreaElement;
  await userEvent.click(input);
  await userEvent.type(input, text);
  return input;
}

/**
 * The new conversation's composer completing a file (WAC-AREQ2, new-task
 * mode, HOME-49): `@` lists the repository's files.
 */
export const AutocompleteOpen: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await typeInComposer(canvasElement, 'Review @autoc');
    await expect(await within(canvasElement).findByTestId('autocomplete-list')).toBeVisible();
  },
};

/** `/` on the new-conversation page: the repository's workflows (a new task's). */
export const AutocompleteWorkflows: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await typeInComposer(canvasElement, '/');
    await expect(await within(canvasElement).findByTestId('autocomplete-list')).toBeVisible();
  },
};

/**
 * Rapid fire (WHOME-AREQ10, HOME-48): three messages sent with Ctrl+Enter,
 * the page kept, each listed with a link to its conversation; the third
 * fails and offers Retry.
 */
export const RapidFire: Story = {
  render: () => {
    let calls = 0;
    const base = createFixtureHomeApi();
    return page({
      api: {
        startConversation: req =>
          ++calls === 3
            ? Promise.reject(new Error('POST /api/v1/manager/conversations: 503'))
            : base.startConversation(req),
      },
    });
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    for (const text of [
      'Fix the flaky session-git test',
      'Draft the 0.9 release notes',
      'Audit the autocomplete spec',
    ]) {
      const input = await typeInComposer(canvasElement, text);
      await userEvent.type(input, '{Control>}{Enter}{/Control}');
    }
    await expect(await canvas.findByTestId('home-fired-error')).toBeVisible();
    await expect((await canvas.findAllByTestId('home-fired-link')).length).toBe(2);
  },
};

/**
 * Rapid fire fleet (WHOME-AREQ10, HOME-48): eight clean tasks sent in rapid
 * succession with Ctrl+Enter without leaving the page; every row starts
 * cleanly and links to its conversation.
 */
export const RapidFireFleet: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const prompts = [
      'Fix TLS cert reload race on SIGHUP',
      'Add Stripe partial refund integration test',
      'Benchmark copy-on-write sandbox clone latency',
      'Fix mobile sidebar safe-area overflow',
      'Audit webhook signature verification paths',
      'Tighten SQLite WAL checkpoint backoff',
      'Update OpenAPI schema for account limits',
      'Draft the 0.9 release notes',
    ];
    for (const text of prompts) {
      const input = await typeInComposer(canvasElement, text);
      await userEvent.type(input, '{Control>}{Enter}{/Control}');
    }
    await expect((await canvas.findAllByTestId('home-fired-link')).length).toBe(prompts.length);
    await expect(canvas.queryByTestId('home-fired-error')).toBeNull();
  },
};

const openDialog = async (canvasElement: HTMLElement) => {
  await userEvent.click(await within(canvasElement).findByTestId('options-button'));
  return within(canvasElement.ownerDocument.body);
};

/**
 * Send to: Coding task (WHOME-AREQ4, POP-29): the task's agent, repository and
 * branch, its Account row (the account picker, synthetic accounts), Fleet over
 * the connected servers, and Scheduling.
 */
export const AdvancedLaunchCodingTask: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = await openDialog(canvasElement);
    await userEvent.click(await body.findByTestId('launch-send-to-coding-task'));
    await expect(await body.findByTestId('launch-coding-task')).toBeVisible();
    await expect(await body.findByTestId('launch-account-section')).toBeVisible();
    await expect(await body.findByTestId('launch-fleet-section')).toBeVisible();
    await expect(await body.findByTestId('scheduling-section')).toBeVisible();
  },
};

/** A coding task scheduled hourly: the preview lists the next fires, Apply reads Schedule. */
export const AdvancedLaunchScheduling: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = await openDialog(canvasElement);
    await userEvent.click(await body.findByTestId('launch-send-to-coding-task'));
    await userEvent.click(await body.findByTestId('scheduling-enable-toggle'));
    await userEvent.type(await body.findByTestId('scheduling-cron-input'), '0 9 * * 1-5');
    await expect(await body.findByTestId('launch-options-apply')).toHaveTextContent('Schedule');
  },
};

/** The account picker opened from the coding task's Account row. */
export const AdvancedLaunchAccountPicker: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = await openDialog(canvasElement);
    await userEvent.click(await body.findByTestId('launch-send-to-coding-task'));
    await userEvent.click(await body.findByTestId('launch-account-row-0'));
    await expect(await body.findByRole('dialog', { name: /account/i })).toBeVisible();
  },
};

/** No server is connected and none of the catalog's agents is configured: the designed states. */
export const AdvancedLaunchNothingConfigured: Story = {
  render: () => page({ launch: createFixtureLaunch({ servers: [], agents: [] }) }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = await openDialog(canvasElement);
    await userEvent.click(await body.findByTestId('launch-send-to-coding-task'));
    await expect(await body.findByTestId('launch-coding-task-no-agents')).toBeVisible();
    await expect(await body.findByTestId('launch-fleet-none')).toBeVisible();
  },
};

/** A page with no launch services: the dialog says a coding task cannot start here. */
export const AdvancedLaunchCodingTaskUnavailable: Story = {
  render: () => page({ launch: null }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = await openDialog(canvasElement);
    await userEvent.click(await body.findByTestId('launch-send-to-coding-task'));
    await expect(await body.findByTestId('launch-coding-task-unavailable')).toBeVisible();
  },
};

/** A coding task chosen in the dialog: the chip above the input names it until cleared. */
export const CodingTaskChosen: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = await openDialog(canvasElement);
    await userEvent.click(await body.findByTestId('launch-send-to-coding-task'));
    await userEvent.selectOptions(
      await body.findByTestId('launch-coding-repository'),
      'repo-agent-harbor',
    );
    await userEvent.selectOptions(await body.findByTestId('launch-fleet-server'), 'hub');
    await userEvent.click(await body.findByTestId('launch-options-apply'));
    await expect(await within(canvasElement).findByTestId('home-send-to-chip')).toHaveTextContent(
      'Coding task',
    );
  },
};

/** A Manager conversation with turns from two forks (TDP-AREQ17). */
export const Conversation: Story = { render: () => page({ conversationId: 'conv-areq-ledger' }) };

/** The status bar's bell pressed on the Manager conversation: the inbox list over the page. */
export const ConversationInboxOpen: Story = {
  render: () => page({ conversationId: 'conv-areq-ledger' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await userEvent.click(await within(canvasElement).findByTestId('input-required-trigger'));
    await expect(
      await within(canvasElement.ownerDocument.body).findByTestId('inbox-list'),
    ).toBeVisible();
  },
};

/**
 * A conversation the Manager started on an event (HOME-22): the event row with
 * a link to its source, then the Manager's turn, and its waiting question at
 * the top of the column (FB-8, HOME-21).
 */
export const ConversationStartedByAnEvent: Story = {
  render: () => page({ conversationId: 'conv-release-0617' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await expect(await canvas.findByTestId('home-origin-event')).toHaveTextContent(
      'Release gate failed on macOS',
    );
    await expect(await canvas.findByTestId('feedback-requests')).toBeVisible();
  },
};

/** The event conversation's question opened: its form drops down over the chat. */
export const ConversationQuestionOpen: Story = {
  render: () => page({ conversationId: 'conv-release-0617' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('feedback-request-fb-signing-identity'));
    await expect(
      await canvas.findByTestId('feedback-request-form-fb-signing-identity'),
    ).toBeVisible();
  },
};

/**
 * The server took the answer but did not deliver it (`accepted: false`): the
 * row says "Not sent" with the server's reason and a Retry (FB-6).
 */
export const ConversationAnswerNotAccepted: Story = {
  render: () =>
    page({
      conversationId: 'conv-release-0617',
      api: {
        answerQuestion: async () => {
          throw new AnswerNotAcceptedError(
            'The session has no recorder to take the answer.',
            'no_recorder',
            { accepted: false, reason: 'no_recorder' },
          );
        },
      },
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('feedback-request-fb-signing-identity'));
    await userEvent.click(await canvas.findByText(/Developer ID Application/));
    await userEvent.click(await canvas.findByTestId('feedback-response-submit'));
    await expect(await canvas.findAllByText(/no recorder to take the answer/)).not.toHaveLength(0);
  },
};

/** A server without the conversation questions route: the strip's place says so. */
export const ConversationQuestionsUnavailable: Story = {
  render: () =>
    page({
      conversationId: 'conv-release-0617',
      api: {
        listConversationQuestions: async () => {
          throw new HomeQuestionsUnavailable(
            "This server cannot list a conversation's questions yet.",
          );
        },
      },
    }),
};

/** Nothing read yet: every read is still pending. */
export const Loading: Story = {
  render: () =>
    page({
      api: {
        listConversations: never,
        listInitiatives: never,
        listSessions: never,
        getConversation: never,
      },
    }),
};

/** A new workspace: no conversations, branches or sessions. */
export const Empty: Story = {
  render: () =>
    page({
      api: {
        listConversations: async () => [],
        listInitiatives: async () => [],
        listSessions: async () => [],
      },
      history: [],
      changes: createMockChangesApi({ fixture: { areqs: [], branches: [], needsYou: [] } }),
    }),
};

/** The server refuses the conversation list: the error shows, nothing is made up. */
export const ServerError: Story = {
  render: () => page({ api: { listConversations: failing(500) } }),
};

/** A link to a conversation that does not exist (any more). */
export const ConversationNotFound: Story = { render: () => page({ conversationId: 'conv-gone' }) };

/** A deployment's note, as the demo on ux-ledger's demo daemon shows it. */
export const DeploymentNote: Story = {
  render: () =>
    page({
      notice:
        'Demo ledger: Approve, Reword and Reject write only local records; nothing is pushed.',
    }),
};

/**
 * A real workspace's number of plans (286 on the demo daemon), each on its own
 * branch: 12 active branches show, then "Show all".
 */
export const ManyBranches: Story = {
  render: () => page({ api: { listInitiatives: async () => manyInitiatives(286) } }),
};

/** ux-changes' changes sidebar in the right column, over its own mock (WHOME-AREQ6). */
export const WithChangesSidebar: Story = {
  render: () => page({ conversationId: 'conv-areq-ledger' }),
};

/**
 * The left sidebar maximized, as a double click on its top-bar toggle leaves it:
 * a double click (or Shift+Enter) on the toggle restores it, a click hides it.
 */
export const LeftSidebarMaximized: Story = {
  render: () => page({ conversationId: 'conv-areq-ledger', expanded: 'left' }),
};

/** The changes sidebar maximized, from its toggle's double click. */
export const ChangesSidebarMaximized: Story = {
  render: () => page({ conversationId: 'conv-areq-ledger', expanded: 'right' }),
};

/** No changes sidebar supplied: the right column's placeholder. */
export const NoChangesSidebar: Story = {
  render: () => page({ conversationId: 'conv-areq-ledger', changes: null }),
};

/**
 * Rapid fire of coding tasks (WHOME-AREQ10): Send to Coding task chosen in
 * the dialog, then two tasks fired with Ctrl+Enter; each row links to its
 * task's page, and the dialog's choices stay for the next one.
 */
export const RapidFireCodingTasks: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = await openDialog(canvasElement);
    await userEvent.click(await body.findByTestId('launch-send-to-coding-task'));
    await userEvent.selectOptions(
      await body.findByTestId('launch-coding-repository'),
      'repo-agent-harbor',
    );
    await userEvent.click(await body.findByTestId('launch-options-apply'));
    for (const text of ['Fix the flaky session-git test', 'Add the prompt-history route']) {
      const input = await typeInComposer(canvasElement, text);
      await userEvent.type(input, '{Control>}{Enter}{/Control}');
    }
    await expect((await within(canvasElement).findAllByTestId('home-fired-link')).length).toBe(2);
    await expect(within(canvasElement).getByTestId('home-send-to-chip')).toHaveTextContent(
      'Coding task',
    );
  },
};

/** The new-conversation page on an iPhone 13, its safe areas shown (WUI-PHONE-AREQ1). */
export const NewConversationIPhone: Story = { render: () => page(), ...phoneStory('iphone13') };

/** The same on a Pixel 7. */
export const NewConversationPixel: Story = { render: () => page(), ...phoneStory('pixel7') };

/**
 * Large monorepo cloud-fit state (HOME-50): upstream provider sandboxes
 * (Claude Code Web 30 GiB disk, Codex Cloud 32 GiB disk, Cursor Cloud 15.6 GiB RAM)
 * show "Doesn't fit", while Agent Harbor Cloud (16 vCPU / 64 GiB / 250 GiB CoW NVMe)
 * and Your Fleet show "Fits" and are one-click selectable.
 */
export const CapacityDashboardLargeMonorepo: Story = {
  render: () =>
    page({
      fleet: createStandInHomeFleetServices({ workspaceFootprint: LARGE_MONOREPO_FOOTPRINT }),
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('execution-target-agent-harbor-cloud'));
    await expect(await canvas.findByTestId('composer-execution-target')).toHaveTextContent(
      'Agent Harbor Cloud',
    );
  },
};

/**
 * Standard repository cloud-fit state where upstream clouds fit comfortably.
 */
export const CapacityDashboardStandardRepo: Story = {
  render: () =>
    page({
      fleet: createStandInHomeFleetServices({ workspaceFootprint: STANDARD_WORKSPACE_FOOTPRINT }),
    }),
};

/**
 * Launched background tasks with live SSE activity and hovered CoW storage +
 * CPU/RAM weight-shape tooltip (HOME-52, HOME-53).
 */
export const LaunchedTasksWithWeightShapeTooltip: Story = {
  render: () =>
    page({
      fleet: createStandInHomeFleetServices({ workspaceFootprint: LARGE_MONOREPO_FOOTPRINT }),
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    for (const text of [
      'Benchmark CoW workspace snapshot clone latency',
      'Fix TLS cert reload race on SIGHUP',
      'Add incremental build cache telemetry',
    ]) {
      const input = await typeInComposer(canvasElement, text);
      await userEvent.type(input, '{Control>}{Enter}{/Control}');
    }
    const rows = await canvas.findAllByTestId('home-fired-row');
    await userEvent.hover(rows[0]!);
    await expect(
      await within(canvasElement.ownerDocument.body).findByTestId('task-resource-tooltip'),
    ).toBeVisible();
  },
};
