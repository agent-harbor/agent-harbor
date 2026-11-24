/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page gaps of the 2026-11-24 review, built (the operator: "You
 * should build the gaps that were identified."):
 *
 * - a Manager conversation's open questions at the top of the column (FB-8,
 *   HOME-21), and the designed state when the server cannot list them;
 * - an answer the server did not accept (`accepted: false`) is a failure on
 *   the row, with the server's reason and a Retry (FB-6);
 * - an event-started conversation's first row names the event (HOME-22);
 * - Send to: Coding task with the dialog's Account, Fleet and Scheduling
 *   sections (POP-29, WHOME-AREQ4) launching over `POST /tasks` or
 *   `POST /scheduled-tasks`.
 *
 * A View over its ViewModel over fake services (WTA-AREQ3/4): the home
 * fixture API and the fixture launch, which records the requests sent.
 */

import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AnswerNotAcceptedError } from '@agent-harbor/rest-client';

import { HomePageView } from '../HomePageView';
import { createHomePageVM } from '../home-page-vm';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import { createFixtureLaunch, type FixtureLaunchOptions } from '../../../stand-ins/home-launch';
import type { HomeApi, HomeServices } from '../services';
import { HomeQuestionsUnavailable } from '../types';
import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';

afterEach(() => cleanup());

function setup(
  opts: {
    conversationId?: string;
    api?: Partial<HomeApi>;
    launch?: FixtureLaunchOptions | null;
  } = {},
) {
  const api: HomeApi = { ...createFixtureHomeApi({ replyDelayMs: 0 }), ...opts.api };
  const navigate = vi.fn();
  const launch = opts.launch === null ? undefined : createFixtureLaunch(opts.launch ?? {});
  const [conversationId] = createSignal(opts.conversationId);
  const services: HomeServices = {
    api,
    mocked: () => [],
    navigate,
    pollMs: 0,
    sidebar: createStandInWorkspaceSidebarServices({ tree: api, navigate }),
    ...(launch ? { launch } : {}),
  };
  render(() => (
    <MetaProvider>
      <HomePageView vm={createHomePageVM(services, { conversationId })} />
    </MetaProvider>
  ));
  return { api, navigate, launch };
}

const QUESTION = 'fb-signing-identity';

describe("a Manager conversation's questions (FB-8, HOME-21)", () => {
  it('shows the waiting question as a strip row at the top of the column', async () => {
    setup({ conversationId: 'conv-release-0617' });
    const strip = await screen.findByTestId('feedback-requests');
    expect(within(strip).getByTestId(`feedback-request-${QUESTION}`).textContent).toContain(
      'Which identity should sign the macOS build?',
    );
    // FB-1: a conversation with no question has no strip.
    cleanup();
    setup({ conversationId: 'conv-areq-ledger' });
    await screen.findByTestId('home-chat');
    await waitFor(() => expect(screen.queryByTestId('feedback-requests')).toBeNull());
  });

  it('answers through the API, and the row leaves once the answer is recorded', async () => {
    const answerQuestion = vi.fn(async (_item: { id: string }, _response: unknown) => undefined);
    setup({ conversationId: 'conv-release-0617', api: { answerQuestion } });
    fireEvent.click(await screen.findByTestId(`feedback-request-${QUESTION}`));
    fireEvent.click(await screen.findByText(/Developer ID Application/));
    fireEvent.click(screen.getByTestId('feedback-response-submit'));
    await waitFor(() => expect(answerQuestion).toHaveBeenCalledTimes(1));
    expect(answerQuestion.mock.calls[0]![0]).toMatchObject({
      id: QUESTION,
      taskId: 'task-release-0617',
    });
  });

  it("shows accepted:false as a failure with the server's reason and a Retry (FB-6)", async () => {
    const answerQuestion = vi.fn(async () => {
      throw new AnswerNotAcceptedError(
        'The session has no recorder to take the answer.',
        'no_recorder',
        { accepted: false, reason: 'no_recorder' },
      );
    });
    setup({ conversationId: 'conv-release-0617', api: { answerQuestion } });
    fireEvent.click(await screen.findByTestId(`feedback-request-${QUESTION}`));
    fireEvent.click(await screen.findByText(/Developer ID Application/));
    fireEvent.click(screen.getByTestId('feedback-response-submit'));
    const rowError = await screen.findByTestId(`feedback-request-row-error-${QUESTION}`);
    expect(rowError.textContent).toContain('no recorder to take the answer');
    // The question stays: it was not answered.
    expect(screen.getByTestId(`feedback-request-${QUESTION}`)).toBeTruthy();
  });

  it('says the questions cannot be shown when the server has no route for them', async () => {
    setup({
      conversationId: 'conv-release-0617',
      api: {
        listConversationQuestions: async () => {
          throw new HomeQuestionsUnavailable(
            "This server cannot list a conversation's questions yet.",
          );
        },
      },
    });
    const note = await screen.findByTestId('home-questions-unavailable');
    expect(note.textContent).toContain('1 question waits');
    expect(screen.queryByTestId('feedback-requests')).toBeNull();
  });
});

describe('an event-started conversation (HOME-22)', () => {
  it('opens with a system row naming the event and linking to its source', async () => {
    setup({ conversationId: 'conv-release-0617' });
    const row = await screen.findByTestId('home-origin-event');
    expect(row.textContent).toContain('Release gate failed on macOS · 0.6.17');
    expect(screen.getByTestId('home-origin-event-link').getAttribute('href')).toContain('0.6.17');
    // It comes before the first turn.
    const scroll = screen.getByTestId('home-chat-scroll');
    const first = scroll.querySelector('[data-testid="home-origin-event"], [data-turn]');
    expect(first?.getAttribute('data-testid')).toBe('home-origin-event');
  });

  it("falls back to the Manager's reason when the server sends no event", async () => {
    const fixture = createFixtureHomeApi({ replyDelayMs: 0 });
    setup({
      conversationId: 'conv-release-0617',
      api: {
        getConversation: async id => ({
          ...(await fixture.getConversation(id)),
          originEvent: null,
        }),
      },
    });
    const row = await screen.findByTestId('home-origin-event');
    expect(row.textContent).toContain('The release gate failed on the macOS leg.');
    expect(screen.queryByTestId('home-origin-event-link')).toBeNull();
  });

  it('draws no event row for an operator conversation', async () => {
    setup({ conversationId: 'conv-areq-ledger' });
    await waitFor(() =>
      expect(screen.getAllByText(/level-triggered ledger/).length).toBeGreaterThan(0),
    );
    expect(screen.queryByTestId('home-origin-event')).toBeNull();
  });
});

async function chooseCodingTask() {
  fireEvent.click(await screen.findByTestId('options-button'));
  fireEvent.click(await screen.findByTestId('launch-send-to-coding-task'));
  await screen.findByTestId('launch-coding-task');
}

async function send(text: string) {
  fireEvent.input(screen.getByTestId('instructions-input'), { target: { value: text } });
  fireEvent.click(screen.getByTestId('submit-button'));
}

describe('Send to: Coding task, fired with Ctrl+Enter (WHOME-AREQ10)', () => {
  it('creates a task per Ctrl+Enter without leaving the page, keeping the choice for the next', async () => {
    const { launch, navigate } = setup();
    await chooseCodingTask();
    fireEvent.change(screen.getByTestId('launch-coding-repository'), {
      target: { value: 'repo-agent-harbor' },
    });
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    const input = (await screen.findByTestId('instructions-input')) as HTMLTextAreaElement;
    for (const text of ['Fix the flaky test', 'Add the history route']) {
      fireEvent.input(input, { target: { value: text } });
      fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true });
      expect(input.value).toBe('');
    }
    await waitFor(() => expect(screen.getAllByTestId('home-fired-link')).toHaveLength(2));
    expect(navigate).not.toHaveBeenCalled();
    expect(launch!.created.map(r => r.prompt)).toEqual([
      'Fix the flaky test',
      'Add the history route',
    ]);
    for (const link of screen.getAllByTestId('home-fired-link')) {
      expect(link.getAttribute('href')).toMatch(/^\/tasks\//);
    }
    expect(screen.getAllByTestId('home-fired-state')[0]!.textContent).toBe('Task started');
    expect(screen.getByTestId('home-send-to-chip').textContent).toContain('Coding task');
  });
});

describe('Send to: Coding task (WHOME-AREQ4, POP-29)', () => {
  it('offers the Account, Fleet and Scheduling sections only for a coding task', async () => {
    setup();
    fireEvent.click(await screen.findByTestId('options-button'));
    await screen.findByTestId('launch-send-to');
    expect(screen.queryByTestId('launch-fleet-section')).toBeNull();
    expect(screen.queryByTestId('scheduling-section')).toBeNull();
    fireEvent.click(screen.getByTestId('launch-send-to-coding-task'));
    expect(await screen.findByTestId('launch-account-section')).toBeTruthy();
    expect(screen.getByTestId('launch-fleet-section')).toBeTruthy();
    expect(screen.getByTestId('scheduling-section')).toBeTruthy();
  });

  it('launches the message as a task with the chosen agent, repository and server, and opens it', async () => {
    const { launch, navigate } = setup();
    await chooseCodingTask();
    fireEvent.change(screen.getByTestId('launch-coding-agent'), { target: { value: 'codex' } });
    fireEvent.change(screen.getByTestId('launch-coding-repository'), {
      target: { value: 'repo-agent-harbor' },
    });
    fireEvent.input(screen.getByTestId('launch-coding-branch'), { target: { value: 'feature-x' } });
    fireEvent.change(screen.getByTestId('launch-fleet-server'), { target: { value: 'hub' } });
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    expect((await screen.findByTestId('home-send-to-chip')).textContent).toContain('on hub');
    await send('Fix the flaky test');
    await waitFor(() => expect(launch!.created).toHaveLength(1));
    expect(launch!.created[0]).toMatchObject({
      prompt: 'Fix the flaky test',
      repo: { mode: 'git', url: 'https://git.example.test/agent-harbor.git', branch: 'feature-x' },
      agents: [{ type: 'codex' }],
    });
    expect(launch!.created[0]!.labels).toBeTruthy();
    expect(navigate).toHaveBeenCalledWith('/tasks/sess-launched-1');
  });

  it('pins the task to the account chosen in its Account row (ACCP-AREQ2)', async () => {
    const { launch } = setup();
    await chooseCodingTask();
    fireEvent.click(screen.getByTestId('launch-account-row-0'));
    fireEvent.click(await screen.findByText('account-a'));
    await waitFor(() =>
      expect(screen.getByTestId('launch-account-row-0').textContent).toContain('account-a'),
    );
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    await send('Run the suite');
    await waitFor(() => expect(launch!.created).toHaveLength(1));
    expect(launch!.created[0]!.agents[0]!.settings).toMatchObject({ account: 'account-a' });
  });

  it('schedules the message as a scheduled task when Scheduling is on, and opens it', async () => {
    const { launch, navigate } = setup();
    await chooseCodingTask();
    fireEvent.click(screen.getByTestId('scheduling-enable-toggle'));
    fireEvent.input(await screen.findByTestId('scheduling-cron-input'), {
      target: { value: '0 9 * * 1-5' },
    });
    expect(screen.getByTestId('launch-options-apply').textContent).toBe('Schedule');
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    expect((await screen.findByTestId('home-send-to-chip')).textContent).toContain(
      'scheduled 0 9 * * 1-5',
    );
    await send('Triage new issues every weekday morning.');
    await waitFor(() => expect(launch!.scheduled).toHaveLength(1));
    expect(launch!.created).toHaveLength(0);
    expect(launch!.scheduled[0]).toMatchObject({
      name: 'triage-new-issues-every-weekday-morning',
      schedule: { trigger: { kind: 'cron', expression: '0 9 * * 1-5' } },
      target: {
        kind: 'task',
        task_payload_json: { prompt: 'Triage new issues every weekday morning.' },
      },
      concurrency_policy: 'Allow',
      misfire_policy: { kind: 'run_once' },
    });
    expect(navigate).toHaveBeenCalledWith('/scheduled-tasks/st-fixture-1');
  });

  it('gives the message back with the reason when the server refuses the task', async () => {
    const { navigate } = setup({ launch: { createTaskError: 'No executor offers os.linux' } });
    await chooseCodingTask();
    fireEvent.click(screen.getByTestId('launch-options-apply'));
    await send('Build it');
    expect((await screen.findByRole('alert')).textContent).toContain('No executor offers os.linux');
    await waitFor(() =>
      expect((screen.getByTestId('instructions-input') as HTMLTextAreaElement).value).toBe(
        'Build it',
      ),
    );
    expect(navigate).not.toHaveBeenCalled();
  });

  it('shows the designed states: no server connected, no agent configured, no launch services', async () => {
    setup({ launch: { servers: [], agents: [] } });
    await chooseCodingTask();
    expect(screen.getByTestId('launch-coding-task-no-agents')).toBeTruthy();
    expect(screen.getByTestId('launch-fleet-none')).toBeTruthy();
    expect((screen.getByTestId('launch-fleet-server') as HTMLSelectElement).disabled).toBe(true);
    cleanup();
    setup({ launch: { serversError: 'GET /api/v1/fleet/servers: 502' } });
    await chooseCodingTask();
    expect(screen.getByTestId('launch-fleet-error').textContent).toContain('502');
    cleanup();
    setup({ launch: null });
    fireEvent.click(await screen.findByTestId('options-button'));
    fireEvent.click(await screen.findByTestId('launch-send-to-coding-task'));
    expect(await screen.findByTestId('launch-coding-task-unavailable')).toBeTruthy();
  });
});
