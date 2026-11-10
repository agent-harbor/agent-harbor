/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { $, $$, browser } from '@wdio/globals';

// Both resource-axis states are terminal, so a waiter leaves on them rather
// than timing out. Mirrors `SessionStatus::is_terminal`.
const TERMINAL_STATUSES = new Set([
  'completed',
  'failed',
  'cancelled',
  'stopped',
  'interrupted',
  'finished',
  'reclaimed',
]);

function isSessionReloadError(error: unknown): boolean {
  const message = error instanceof Error ? error.message : String(error);
  return (
    message.includes('Connection closed. Code: 1006') ||
    message.includes('invalid session id') ||
    message.includes('target frame detached') ||
    message.includes('browser has closed the connection') ||
    message.includes('not connected to DevTools') ||
    message.includes('Remote command timeout exceeded') ||
    message.includes('ECONNREFUSED') ||
    message === 'Timeout'
  );
}

async function reloadStaleSession(): Promise<void> {
  let lastError: unknown;
  for (const delayMs of [500, 1500, 2500]) {
    await browser.pause(delayMs);
    try {
      await browser.reloadSession();
      return;
    } catch (error) {
      if (!isSessionReloadError(error)) {
        throw error;
      }
      lastError = error;
    }
  }
  throw lastError instanceof Error ? lastError : new Error(String(lastError));
}

export interface TimelineCardSnapshot {
  id: string;
  type: string;
  sessionId: string;
  text: string;
  agentHarborFsUri: string;
}

export interface SidebarSnapshot {
  mode: string;
  error: string;
  lastAgentHarborFsPreviewUri: string;
  lastAgentHarborFsPreviewStatus: string;
  lastAgentHarborFsPreviewError: string;
  taskIds: string[];
  selectedTaskId: string;
  selectedSessionId: string;
  focusedTitle: string;
  focusedStatus: string;
  timelineCards: TimelineCardSnapshot[];
  modifiedFiles: string[];
  timelineEventCount: number;
  sseEventCount: number;
  scrollTop: number;
  pendingFeedbackTaskIds: string[];
  feedbackQuestion: string;
  feedbackId: string;
  replyState: string;
  replyValue: string;
  replyRows: number;
  canSubmitReply: boolean;
  quickActionIds: string[];
}

export interface NewTaskFormSnapshot {
  prompt: string;
  workspacePath: string;
  branch: string;
  agentType: string;
  model: string;
  canSubmit: boolean;
}

async function switchToFrameContaining(selector: string, depth = 0): Promise<boolean> {
  if (await $(selector).isExisting()) {
    return true;
  }
  if (depth >= 5) {
    return false;
  }

  const frames = await browser.execute(() => {
    const found: HTMLIFrameElement[] = [];
    const visit = (root: Document | ShadowRoot) => {
      for (const frame of Array.from(root.querySelectorAll('iframe'))) {
        found.push(frame);
      }
      for (const element of Array.from(root.querySelectorAll('*'))) {
        const shadowRoot = element.shadowRoot;
        if (shadowRoot !== null) {
          visit(shadowRoot);
        }
      }
    };
    visit(document);
    return found;
  });
  for (const frame of frames) {
    await browser.switchToFrame(frame);
    if (await switchToFrameContaining(selector, depth + 1)) {
      return true;
    }
    await browser.switchToParentFrame();
  }
  return false;
}

export class AgentHarborSidebar {
  static async open(): Promise<AgentHarborSidebar> {
    const sidebar = new AgentHarborSidebar();
    const openInCurrentWindow = async () => {
      await browser.switchToFrame(null);
      await browser.executeWorkbench(async vscode => {
        try {
          await vscode.commands.executeCommand('workbench.view.extension.agentHarbor');
          await vscode.commands.executeCommand('agentHarbor.sidebar.focus');
        } catch (error) {
          return { error: error instanceof Error ? error.message : String(error) };
        }
        return null;
      });
      await sidebar.waitForRoot(5_000);
    };

    try {
      await openInCurrentWindow();
      return sidebar;
    } catch (firstError) {
      if (isSessionReloadError(firstError)) {
        await reloadStaleSession();
      }
      let handles: string[];
      try {
        handles = await browser.getWindowHandles();
      } catch (handleError) {
        if (!isSessionReloadError(handleError)) {
          throw handleError;
        }
        await reloadStaleSession();
        handles = await browser.getWindowHandles();
      }
      for (const handle of handles) {
        try {
          await browser.switchToWindow(handle);
          await openInCurrentWindow();
          return sidebar;
        } catch {
          // Try every VS Code window because protocol workspace reloads can shift focus.
        }
      }
      throw firstError;
    }
  }

  async inWebview<T>(fn: () => Promise<T>): Promise<T> {
    await browser.switchToFrame(null);
    const found = await switchToFrameContaining('[data-testid="agent-harbor-webview-root"]');
    if (!found) {
      throw new Error('Agent Harbor webview root was not found in nested iframes');
    }
    try {
      return await fn();
    } finally {
      await browser.switchToFrame(null);
    }
  }

  async waitForRoot(timeoutMs = 10_000): Promise<void> {
    await browser.waitUntil(
      async () => {
        try {
          return await this.inWebview(async () =>
            $('[data-testid="agent-harbor-webview-root"]').isExisting(),
          );
        } catch {
          return false;
        }
      },
      {
        timeout: timeoutMs,
        interval: 100,
        timeoutMsg: 'Agent Harbor webview did not mount',
      },
    );
  }

  async waitForTask(taskId: string, timeoutMs = 15_000): Promise<void> {
    await browser.waitUntil(async () => (await this.state()).taskIds.includes(taskId), {
      timeout: timeoutMs,
      interval: 200,
      timeoutMsg: `task ${taskId} did not render in Agent Harbor sidebar`,
    });
  }

  async waitForStatus(taskId: string, status: string, timeoutMs = 15_000): Promise<void> {
    await browser.waitUntil(
      async () =>
        this.inWebview(async () => {
          const rows = await $$('[data-testid="active-task-row"]');
          for (const row of rows) {
            if ((await row.getAttribute('data-task-id')) === taskId) {
              const currentStatus = await row.getAttribute('data-task-status');
              if (currentStatus === status) {
                return true;
              }
              if (TERMINAL_STATUSES.has(status)) {
                return false;
              }
              const historyAttr = await row.getAttribute('data-task-status-history');
              const statusHistory = (historyAttr ?? '').split(/\s+/).filter(Boolean);
              return statusHistory.includes(status);
            }
          }
          return false;
        }),
      {
        timeout: timeoutMs,
        interval: 200,
        timeoutMsg: `task ${taskId} did not reach ${status}`,
      },
    );
  }

  async waitForTimelineText(text: string, timeoutMs = 15_000): Promise<void> {
    await browser.waitUntil(
      async () => (await this.state()).timelineCards.some(card => card.text.includes(text)),
      {
        timeout: timeoutMs,
        interval: 200,
        timeoutMsg: `timeline did not render text containing ${text}`,
      },
    );
  }

  async clickTimelineCardByAgentHarborFsUri(uri: string): Promise<void> {
    await this.inWebview(async () => {
      const clicked = await browser.execute(targetUri => {
        const cards = Array.from(document.querySelectorAll('[data-testid="activity-card"]'));
        const card = cards.find(
          element => element.getAttribute('data-agentharborfs-uri') === targetUri,
        );
        if (!(card instanceof HTMLElement)) {
          return false;
        }
        card.scrollIntoView({ block: 'center', inline: 'nearest' });
        card.click();
        return true;
      }, uri);
      if (!clicked) {
        throw new Error(`timeline card with agentharborfs URI not found: ${uri}`);
      }
    });
    await browser.waitUntil(async () => (await this.state()).lastAgentHarborFsPreviewUri === uri, {
      timeout: 5000,
      interval: 100,
      timeoutMsg: `timeline card click did not request agentharborfs URI: ${uri}`,
    });
  }

  async waitForFeedback(
    feedbackId: string,
    questionIncludes: string,
    timeoutMs = 15_000,
  ): Promise<void> {
    await browser.waitUntil(
      async () => {
        const state = await this.state();
        return (
          state.feedbackId === feedbackId &&
          state.feedbackQuestion.includes(questionIncludes) &&
          state.replyState === 'ready'
        );
      },
      {
        timeout: timeoutMs,
        interval: 200,
        timeoutMsg: `feedback request ${feedbackId} did not render in the reply input`,
      },
    );
  }

  async clickTask(taskId: string): Promise<void> {
    await this.inWebview(async () => {
      const clicked = await browser.execute(selectedTaskId => {
        const row = Array.from(document.querySelectorAll('[data-testid="active-task-row"]')).find(
          element => element.getAttribute('data-task-id') === selectedTaskId,
        );
        if (!(row instanceof HTMLElement)) {
          return false;
        }
        row.scrollIntoView({ block: 'center', inline: 'nearest' });
        row.click();
        return true;
      }, taskId);
      if (!clicked) {
        throw new Error(`task row not found: ${taskId}`);
      }
    });
  }

  async clickNewTask(): Promise<void> {
    await this.inWebview(async () => {
      await $('[data-testid="sidebar-new-task"]').click();
      await $('[data-testid="new-task-panel"]').waitForDisplayed({ timeout: 5000 });
    });
  }

  async waitForNewTaskDefaults(timeoutMs = 10_000): Promise<NewTaskFormSnapshot> {
    await browser.waitUntil(
      async () => {
        const snapshot = await this.newTaskForm();
        return Boolean(snapshot.workspacePath && snapshot.agentType && snapshot.model);
      },
      {
        timeout: timeoutMs,
        interval: 100,
        timeoutMsg: 'new task form defaults did not populate',
      },
    );
    return this.newTaskForm();
  }

  async fillNewTaskPrompt(prompt: string): Promise<void> {
    await this.inWebview(async () => {
      const promptInput = await $('[data-testid="new-task-prompt"]');
      await promptInput.setValue(prompt);
    });
  }

  async submitNewTask(): Promise<void> {
    await this.inWebview(async () => {
      await $('[data-testid="new-task-submit"]').click();
    });
  }

  async submitReply(text: string): Promise<void> {
    await this.inWebview(async () => {
      const input = await $('[data-testid="reply-input"]');
      await input.setValue(text);
      await $('[data-testid="reply-submit"]').click();
    });
  }

  async enableMultiLineReply(): Promise<void> {
    await this.inWebview(async () => {
      const toggle = await $('[data-testid="reply-mode-toggle"]');
      if ((await toggle.getAttribute('aria-pressed')) !== 'true') {
        await toggle.click();
      }
    });
  }

  async submitQuickApprove(comment: string): Promise<void> {
    await this.inWebview(async () => {
      const input = await $('[data-testid="reply-input"]');
      await input.setValue(comment);
      await $('[data-testid="reply-quick-approve"]').click();
    });
  }

  async submitVoiceReply(): Promise<void> {
    await this.inWebview(async () => {
      await $('[data-testid="reply-voice"]').click();
    });
  }

  async newTaskForm(): Promise<NewTaskFormSnapshot> {
    return this.inWebview(async () =>
      browser.execute(() => {
        const input = (selector: string) => {
          const element = document.querySelector(selector);
          return element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement
            ? element.value
            : '';
        };
        const submit = document.querySelector('[data-testid="new-task-submit"]');
        return {
          prompt: input('[data-testid="new-task-prompt"]'),
          workspacePath: input('[data-testid="new-task-workspace"]'),
          branch: input('[data-testid="new-task-branch"]'),
          agentType: input('[data-testid="new-task-agent"]'),
          model: input('[data-testid="new-task-model"]'),
          canSubmit: submit instanceof HTMLButtonElement ? !submit.disabled : false,
        };
      }),
    );
  }

  async scrollTimeline(top: number): Promise<void> {
    await this.inWebview(async () => {
      await browser.execute(scrollTop => {
        const timeline = document.querySelector('[data-testid="activity-timeline"]');
        if (!(timeline instanceof HTMLElement)) {
          throw new Error('activity timeline not found');
        }
        timeline.scrollTop = scrollTop;
        timeline.dispatchEvent(new Event('scroll', { bubbles: true }));
      }, top);
    });
  }

  async state(): Promise<SidebarSnapshot> {
    return this.inWebview(async () =>
      browser.execute(() => {
        const text = (selector: string) =>
          document.querySelector(selector)?.textContent?.trim() ?? '';
        const attr = (selector: string, name: string) =>
          document.querySelector(selector)?.getAttribute(name) ?? '';
        const rows = Array.from(document.querySelectorAll('[data-testid="active-task-row"]'));
        const cards = Array.from(document.querySelectorAll('[data-testid="activity-card"]'));
        const files = Array.from(document.querySelectorAll('[data-testid="modified-file-row"]'));
        const timeline = document.querySelector('[data-testid="activity-timeline"]');
        const root = document.querySelector('[data-testid="agent-harbor-webview-root"]');
        const replyInput = document.querySelector('[data-testid="reply-input"]');
        const replySubmit = document.querySelector('[data-testid="reply-submit"]');
        const quickActions = Array.from(document.querySelectorAll('[data-testid^="reply-quick-"]'));
        return {
          mode: root?.getAttribute('data-sidebar-mode') ?? '',
          error: root?.getAttribute('data-agent-harbor-error') ?? '',
          lastAgentHarborFsPreviewUri:
            root?.getAttribute('data-agentharborfs-last-preview-uri') ?? '',
          lastAgentHarborFsPreviewStatus:
            root?.getAttribute('data-agentharborfs-last-preview-status') ?? '',
          lastAgentHarborFsPreviewError:
            root?.getAttribute('data-agentharborfs-last-preview-error') ?? '',
          taskIds: rows.map(row => row.getAttribute('data-task-id') ?? ''),
          pendingFeedbackTaskIds: rows
            .filter(row => row.getAttribute('data-feedback-state') === 'pending')
            .map(row => row.getAttribute('data-task-id') ?? ''),
          selectedTaskId: attr('[data-testid="focused-task-header"]', 'data-task-id'),
          selectedSessionId: text('[data-testid="selected-session-id"]'),
          focusedTitle: text('[data-testid="focused-task-title"]'),
          focusedStatus: attr('[data-testid="focused-task-status"]', 'data-task-status'),
          timelineCards: cards.map(card => ({
            id: card.getAttribute('data-card-id') ?? '',
            type: card.getAttribute('data-card-type') ?? '',
            sessionId: card.getAttribute('data-session-id') ?? '',
            agentHarborFsUri: card.getAttribute('data-agentharborfs-uri') ?? '',
            text: card.textContent?.replace(/\s+/g, ' ').trim() ?? '',
          })),
          modifiedFiles: files.map(file => file.getAttribute('data-file-path') ?? ''),
          timelineEventCount: Number(text('[data-testid="timeline-event-count"]')) || 0,
          sseEventCount: Number(text('[data-testid="sse-event-count"]')) || 0,
          scrollTop: timeline instanceof HTMLElement ? timeline.scrollTop : 0,
          feedbackQuestion: text('[data-testid="feedback-question"]'),
          feedbackId: text('[data-testid="feedback-id"]'),
          replyState: attr('[data-testid="reply-input-panel"]', 'data-reply-state'),
          replyValue:
            replyInput instanceof HTMLInputElement || replyInput instanceof HTMLTextAreaElement
              ? replyInput.value
              : '',
          replyRows: replyInput instanceof HTMLTextAreaElement ? replyInput.rows : 0,
          canSubmitReply: replySubmit instanceof HTMLButtonElement ? !replySubmit.disabled : false,
          quickActionIds: quickActions
            .map(action => action.getAttribute('data-testid') ?? '')
            .filter(Boolean),
        };
      }),
    );
  }
}
